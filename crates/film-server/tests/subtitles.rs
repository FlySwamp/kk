#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::video::{File, VideoServer};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};

const FILENAME: &str = "Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
/// What the addon is asked: the size and the name of the video being played.
const ASKED: &str =
    "/subtitles/movie/tt1/videoSize=5000&filename=Movie.2024.1080p.WEB-DL.x264-GRP.mkv.json";
/// "Ça va, garçon ?" in Windows-1252.
const OLD_FRENCH: &[u8] = b"1\r\n00:00:01,000 --> 00:00:02,000\r\n\xC7a va, gar\xE7on ?\r\n";

struct Setup {
    backend: Backend,
    videos: VideoServer,
    addon: FakeAddon,
    session: String,
}

/// A movie being played, from a source that may bring its own subtitles.
async fn play(source_subtitles: impl Fn(&VideoServer) -> Value) -> Setup {
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    let videos = VideoServer::start().await;
    let addon = FakeAddon::start(manifest("one")).await;
    let url = videos.set("/movie.mkv", File::Video { size: 5000 });
    let stream = json!({"url": url, "behaviorHints": {"filename": FILENAME},
        "subtitles": source_subtitles(&videos)});
    addon.set(
        "/stream/movie/tt1.json",
        Answer::Json(json!({ "streams": [stream] })),
    );
    backend.add(&addon.link).await;
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    let session = playback["session_id"].as_str().unwrap().to_owned();
    Setup {
        backend,
        videos,
        addon,
        session,
    }
}

fn offered(lang: &str, url: String) -> Value {
    json!({"id": url, "lang": lang, "url": url})
}

async fn list(setup: &Setup) -> Value {
    let path = format!("/v1/sessions/{}/subtitles", setup.session);
    setup.backend.get(&path).await
}

fn column(list: &Value, name: &str) -> Vec<Value> {
    let items = items(list);
    items.iter().map(|item| item[name].clone()).collect()
}

/// Without the access token: players only know the address.
async fn get(setup: &Setup, url: &str) -> Response {
    setup.backend.bare(Method::GET, url).send().await.unwrap()
}

async fn change(setup: &Setup, settings: Value) {
    let (status, body) = setup
        .backend
        .call(Method::PATCH, "/v1/settings", settings)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// All of them, language after language.
fn items(found: &Value) -> Vec<Value> {
    let languages = found["languages"].as_array().unwrap().iter();
    languages
        .flat_map(|language| language["items"].as_array().unwrap().clone())
        .collect()
}

#[tokio::test]
async fn they_are_listed_in_the_order_of_the_settings() {
    let setup = play(|videos| {
        let url = videos.set("/own.srt", File::Page("text/plain", ""));
        json!([offered("eng", url)])
    })
    .await;
    let file = |path: &str| setup.addon.url(path);
    let subtitles = json!([
        offered("ger", file("/de.srt")),
        offered("eng", file("/Movie.2024.720p.HDTV-OTHER.en.srt")),
        offered("eng", file("/Movie.2024.1080p.WEB-DL-GRP.en.srt")),
        offered("fre", file("/fr.sdh.srt")),
        offered("fre", file("/fr.srt")),
        offered("fre", file("/fr.srt")),
    ]);
    setup
        .addon
        .set(ASKED, Answer::Json(json!({ "subtitles": subtitles })));

    let found = list(&setup).await;
    assert_eq!(setup.addon.asked(ASKED), 1, "{found}");
    assert_eq!(found["problems"], json!([]));
    assert_eq!(column(&found, "language"), ["fr", "fr", "en", "en", "en"]);
    assert_eq!(
        column(&found, "name"),
        [
            "fr.srt",
            "fr.sdh.srt",
            "Movie.2024.1080p.WEB-DL-GRP.en.srt",
            "own.srt",
            "Movie.2024.720p.HDTV-OTHER.en.srt",
        ]
    );
    assert_eq!(
        column(&found, "matches_file"),
        [false, false, true, false, false]
    );
    assert_eq!(
        column(&found, "sound_descriptions"),
        [false, true, false, false, false]
    );
    assert_eq!(column(&found, "addon_name")[3], Value::Null);
    assert_eq!(column(&found, "addon_name")[0], "Addon one");
    assert!(!found.to_string().contains(&setup.addon.key), "{found}");
    assert_eq!(column(&list(&setup).await, "id"), column(&found, "id"));

    change(
        &setup,
        json!({"subtitles.languages": ["de"], "subtitles.only_my_languages": true}),
    )
    .await;
    assert_eq!(column(&list(&setup).await, "language"), ["de"]);
    // Nothing in this language: everything is better than nothing.
    change(&setup, json!({"subtitles.languages": ["ja"]})).await;
    assert_eq!(items(&list(&setup).await).len(), 6);
    change(
        &setup,
        json!({"subtitles.languages": ["de", "fr"], "subtitles.only_my_languages": false}),
    )
    .await;
    assert_eq!(
        column(&list(&setup).await, "language")[..3],
        ["de", "fr", "fr"]
    );
}

#[tokio::test]
async fn the_address_needs_no_token_and_gives_readable_accents() {
    let setup = play(|videos| {
        let url = videos.set("/fr.srt", File::Bytes(OLD_FRENCH));
        json!([offered("fre", url)])
    })
    .await;
    let found = list(&setup).await;
    let url = items(&found)[0]["url"].as_str().unwrap().to_owned();

    let file = get(&setup, &url).await;
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(file.headers()["content-type"], "text/vtt; charset=utf-8");
    assert_eq!(
        file.text().await.unwrap(),
        "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nÇa va, garçon ?\n"
    );
    let original = get(&setup, &format!("{url}&original=true")).await;
    assert_eq!(
        original.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    assert!(original.text().await.unwrap().contains("00:00:01,000"));
    assert_eq!(setup.videos.asked("/fr.srt").len(), 2);

    // A changed pass, and a pass used for something else.
    let (start, last) = url.split_at(url.len() - 1);
    let tampered = format!("{start}{}", if last == "0" { "1" } else { "0" });
    assert_eq!(
        get(&setup, &tampered).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let video = url.replace("/subtitles?", "?");
    assert_eq!(get(&setup, &video).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_silent_addon_does_not_hold_the_others_back() {
    let setup = play(|videos| {
        let url = videos.set("/own.srt", File::Bytes(OLD_FRENCH));
        json!([offered("fre", url)])
    })
    .await;
    let silent = FakeAddon::start(manifest("two")).await;
    silent.set(ASKED, Answer::Never);
    setup.backend.add(&silent.link).await;
    setup
        .addon
        .set(ASKED, Answer::Json(json!({ "subtitles": [] })));

    let start = Instant::now();
    let found = list(&setup).await;
    assert!(start.elapsed() < Duration::from_secs(8));
    assert_eq!(column(&found, "name"), ["own.srt"]);
    assert_eq!(found["problems"][0]["code"], "upstream_timeout", "{found}");
}

#[tokio::test]
async fn a_playback_that_is_over_has_no_subtitles() {
    let backend = Backend::start().await;
    let path = "/v1/sessions/nothing/subtitles";
    let (status, error) = backend.call(Method::GET, path, Value::Null).await;
    assert_eq!(
        (status, &error["code"]),
        (StatusCode::NOT_FOUND, &json!("session_gone"))
    );
}
