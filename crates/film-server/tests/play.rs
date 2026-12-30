#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::torbox::{FakeTorbox, KEY};
use common::video::{File, VideoServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const MOVIE: &str = "/stream/movie/tt1.json";
/// The protocol escapes the colons of `tt1:2:5`.
const EPISODE: &str = "/stream/series/tt1%3A2%3A5.json";

async fn backend_with(streams: Value) -> (Backend, FakeAddon) {
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    let addon = FakeAddon::start(manifest("one")).await;
    addon.set(MOVIE, Answer::Json(json!({ "streams": streams })));
    backend.add(&addon.link).await;
    (backend, addon)
}

async fn play(backend: &Backend, more: Value) -> (StatusCode, Value) {
    let mut body = json!({"type": "movie", "video_id": "tt1"});
    for (name, value) in more.as_object().unwrap() {
        body[name] = value.clone();
    }
    backend.call(Method::POST, "/v1/play", body).await
}

fn source(name: &str, url: &str) -> Value {
    json!({"name": name, "url": url, "behaviorHints": {"filename": name}})
}

fn codes(attempts: &Value) -> Vec<&str> {
    let attempts = attempts.as_array().unwrap();
    attempts
        .iter()
        .map(|a| a["code"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn the_best_source_plays_and_says_why() {
    let videos = VideoServer::start().await;
    let small = videos.set("/small.mkv", File::Video { size: 5000 });
    let large = videos.set("/large.mkv", File::Video { size: 9000 });
    let (backend, _addon) = backend_with(json!([
        source("Movie.2024.720p.WEB-DL.x264.mkv", &small),
        source("Movie.2024.2160p.WEB-DL.x265.mkv", &large),
    ]))
    .await;
    let (status, playback) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 2160);
    assert_eq!(playback["reasons"], json!(["best_resolution"]));
    assert_eq!(playback["size_bytes"], 9000);
    assert_eq!(playback["format"], "file");
    assert_eq!(playback["failed"], json!([]));

    let screen = json!({"device": {"max_height": 1080, "video": ["h264"]}});
    let (_, playback) = play(&backend, screen).await;
    assert_eq!(playback["source"]["release"]["resolution"], 720);
}

#[tokio::test]
async fn when_the_two_best_are_dead_the_third_plays() {
    let videos = VideoServer::start().await;
    let gone = videos.set("/gone.mkv", File::Status(404));
    let page = videos.set("/page.mkv", File::Page("text/html", "<html>expired</html>"));
    let good = videos.set("/good.mkv", File::Video { size: 5000 });
    let (backend, _addon) = backend_with(json!([
        source("Movie.2024.720p.WEB-DL.mkv", &good),
        source("Movie.2024.1080p.WEB-DL.mkv", &page),
        source("Movie.2024.2160p.WEB-DL.mkv", &gone),
    ]))
    .await;
    let (status, playback) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 720);
    assert_eq!(codes(&playback["failed"]), ["link_dead", "link_dead"]);
}

#[tokio::test]
async fn when_everything_fails_each_reason_is_listed() {
    let videos = VideoServer::start().await;
    let gone = videos.set("/gone.mkv", File::Status(410));
    let clip = videos.set("/clip.mkv", File::Video { size: 500 });
    let down = videos.set("/down.mkv", File::Status(503));
    let fourth = videos.set("/fourth.mkv", File::Video { size: 5000 });
    let (backend, _addon) = backend_with(json!([
        source("Movie.2024.2160p.mkv", &gone),
        source("Movie.2024.1080p.mkv", &clip),
        source("Movie.2024.720p.mkv", &down),
        source("Movie.2024.480p.mkv", &fourth),
        {"infoHash": "a".repeat(40), "name": "torrent"},
        {"ytId": "abc"},
    ]))
    .await;
    let change = json!({"playback.tries": 3});
    backend.call(Method::PATCH, "/v1/settings", change).await;
    let (status, error) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["code"], "all_sources_failed");
    assert_eq!(
        codes(&error["attempts"]),
        [
            "link_dead",
            "link_dead",
            "upstream_error",
            "debrid_missing",
            "source_unsupported"
        ]
    );
    assert!(
        videos.asked("/fourth.mkv").is_empty(),
        "three tries at most"
    );

    // The player asks for the next one.
    let ids: Vec<_> = error["attempts"].as_array().unwrap()[..3]
        .iter()
        .map(|a| &a["source_id"])
        .collect();
    let (status, playback) = play(&backend, json!({ "exclude": ids })).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 480);
}

#[tokio::test]
async fn nothing_to_play_is_explained() {
    let (backend, addon) = backend_with(json!([])).await;
    let (status, error) = play(&backend, json!({})).await;
    assert_eq!(
        (status, &error["code"]),
        (StatusCode::NOT_FOUND, &json!("no_sources"))
    );

    addon.set(EPISODE, Answer::Status(403));
    let episode = json!({"type": "series", "video_id": "tt1:2:5"});
    let (_, error) = play(&backend, episode).await;
    assert_eq!(error["code"], "no_sources");
    assert_eq!(codes(&error["attempts"]), ["upstream_error"]);

    let torrents = json!([{"infoHash": "a".repeat(40)}, {"infoHash": "b".repeat(40)}]);
    let (backend, _addon) = backend_with(torrents).await;
    let (status, error) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["code"], "debrid_missing");
}

#[tokio::test]
async fn a_slow_or_mute_source_leaves_time_for_the_next() {
    let videos = VideoServer::start().await;
    let mute = videos.set("/mute.mkv", File::Mute);
    let good = videos.set("/good.mkv", File::Video { size: 5000 });
    let (backend, _addon) = backend_with(json!([
        source("Movie.2024.2160p.mkv", &mute),
        source("Movie.2024.1080p.mkv", &good),
    ]))
    .await;
    let start = Instant::now();
    let (status, playback) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(codes(&playback["failed"]), ["upstream_timeout"]);
    assert!(
        start.elapsed() < Duration::from_secs(7),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn a_mute_addon_does_not_hold_the_play_button_back() {
    let videos = VideoServer::start().await;
    let good = videos.set("/good.mkv", File::Video { size: 5000 });
    let (backend, _addon) = backend_with(json!([source("Movie.2024.1080p.mkv", &good)])).await;
    let mute = FakeAddon::start(manifest("mute")).await;
    mute.set(MOVIE, Answer::Never);
    backend.add(&mute.link).await;
    let start = Instant::now();
    let (status, _) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );

    // The title page asked for the sources before: nothing left to wait for.
    let start = Instant::now();
    let (status, _) = play(&backend, json!({"device": {"max_height": 2160}})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn a_double_click_opens_one_session_and_a_chosen_source_is_respected() {
    let videos = VideoServer::start().await;
    let a = videos.set("/a.mkv", File::Video { size: 5000 });
    let b = videos.set("/b.mkv", File::Video { size: 6000 });
    let dead = videos.set("/dead.mkv", File::Status(404));
    let (backend, addon) = backend_with(json!([
        source("Movie.2024.2160p.mkv", &a),
        source("Movie.2024.720p.mkv", &b),
        source("Movie.2024.480p.mkv", &dead),
    ]))
    .await;
    let ((_, one), (_, two)) = futures::join!(play(&backend, json!({})), play(&backend, json!({})));
    assert_eq!(one["session_id"], two["session_id"]);
    assert_eq!(addon.asked(MOVIE), 1);
    assert_eq!(videos.asked("/a.mkv").len(), 1);

    let list = common::messages(backend.request_get("/v1/streams/movie/tt1")).await;
    let id = |n: usize| list[1].1["sources"][n]["id"].clone();
    let (_, chosen) = play(&backend, json!({"source_id": id(1)})).await;
    assert_eq!(chosen["source"]["release"]["resolution"], 720);
    assert_eq!(chosen["reasons"], json!(["asked_by_user"]));
    let (_, error) = play(&backend, json!({"source_id": id(2)})).await;
    assert_eq!(
        error["code"], "all_sources_failed",
        "no other source is played instead"
    );
    assert_eq!(codes(&error["attempts"]), ["link_dead"]);
}

#[tokio::test]
async fn opening_the_page_of_a_movie_already_looks_for_its_sources() {
    let videos = VideoServer::start().await;
    let good = videos.set("/good.mkv", File::Video { size: 5000 });
    let (backend, addon) = backend_with(json!([])).await;
    let list = json!({"streams": [source("Movie.2024.1080p.mkv", &good)]});
    addon.set(MOVIE, Answer::Slow(Duration::from_millis(800), list));
    let meta = json!({"meta": {"id": "tt1", "type": "movie", "name": "Movie"}});
    addon.set("/meta/movie/tt1.json", Answer::Json(meta));
    backend.get("/v1/meta/movie/tt1").await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let start = Instant::now();
    let (status, _) = play(&backend, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(addon.asked(MOVIE), 1);
}

#[tokio::test]
async fn opening_the_page_of_a_series_already_looks_for_its_episode() {
    let (backend, addon) = backend_with(json!([])).await;
    let video = |episode: u32, released: &str| {
        json!({"id": format!("tt9:1:{episode}"), "season": 1, "episode": episode,
               "title": "E", "released": released})
    };
    for (id, released) in [
        ("tt9", "2020-01-01T00:00:00Z"),
        ("tt8", "2999-01-01T00:00:00Z"),
    ] {
        let meta = json!({"meta": {"id": id, "type": "series", "name": "Show",
            "videos": [video(1, released)]}});
        addon.set(&format!("/meta/series/{id}.json"), Answer::Json(meta));
        backend.get(&format!("/v1/state/series/{id}")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = addon.asked("/stream/series/tt9%3A1%3A1.json");
        assert_eq!(asked, 1, "{id}: not for an episode that is not out");
    }
}

#[tokio::test]
async fn an_episode_is_never_mistaken_for_another() {
    let videos = VideoServer::start().await;
    let wrong = videos.set("/wrong.mkv", File::Video { size: 9000 });
    let right = videos.set("/right.mkv", File::Video { size: 5000 });
    let (backend, addon) = backend_with(json!([])).await;
    let streams = json!([
        source("Show.S02E06.2160p.mkv", &wrong),
        source("Show.S02E05.720p.mkv", &right),
    ]);
    addon.set(EPISODE, Answer::Json(json!({ "streams": streams })));
    let episode = json!({"type": "series", "video_id": "tt1:2:5"});
    let (_, playback) = play(&backend, episode).await;
    assert_eq!(playback["source"]["release"]["episodes"], json!([5]));
}

#[tokio::test]
async fn a_torrent_plays_through_debrid_and_a_refused_account_is_asked_once() {
    let videos = VideoServer::start().await;
    let torbox = FakeTorbox::start().await;
    let address = torbox.url.clone();
    let backend = Backend::start_with(|core| {
        core.tuning.torbox = address.clone();
        core.tuning.min_video = 1000;
    })
    .await;
    backend
        .call(Method::PUT, "/v1/accounts/torbox", json!({ "key": KEY }))
        .await;
    let (ready, absent) = ("a".repeat(40), "b".repeat(40));
    torbox.cache(
        &ready,
        &[
            ("Show.S02E05.1080p.mkv", 5000),
            ("Show.S02E06.1080p.mkv", 5000),
        ],
    );
    torbox.link(
        "Show.S02E05.1080p.mkv",
        &videos.set("/five.mkv", File::Video { size: 5000 }),
    );
    let addon = FakeAddon::start(manifest("one")).await;
    let direct = videos.set("/direct.mkv", File::Video { size: 5000 });
    let streams = json!([
        {"infoHash": absent, "title": "Show.S02.2160p.WEB-DL"},
        {"infoHash": ready, "title": "Show.S02.1080p.WEB-DL"},
        source("Show.S02E05.480p.mkv", &direct),
    ]);
    addon.set(EPISODE, Answer::Json(json!({ "streams": streams })));
    backend.add(&addon.link).await;

    let episode = json!({"type": "series", "video_id": "tt1:2:5"});
    let (status, playback) = play(&backend, episode.clone()).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 1080);
    assert_eq!(videos.asked("/five.mkv").len(), 1);

    // The key dies: one refusal, then what needs no account.
    torbox.fail("torrents", 401, "BAD_TOKEN");
    let mut other = episode;
    other["exclude"] = json!([playback["source"]["id"]]);
    other["device"] = json!({"max_height": 1080});
    let (status, playback) = play(&backend, other).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 480);
}
