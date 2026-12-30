//! Defects found by an independent review of the first two steps. Each one had its scenario first.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::fake::{Answer, FakeAddon, manifest};
use common::torbox::{FakeTorbox, KEY};
use common::video::{File, VideoServer, bytes};
use common::{Backend, messages};
use film_core::error::Code;
use film_core::services::debrid::Torrent;
use film_core::services::debrid::select::Want;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const MB: u64 = 1024 * 1024;

fn source(name: &str, url: &str) -> Value {
    json!({"name": name, "url": url, "behaviorHints": {"filename": name}})
}

async fn play(backend: &Backend, body: Value) -> (StatusCode, Value) {
    backend.call(Method::POST, "/v1/play", body).await
}

fn movie() -> Value {
    json!({"type": "movie", "video_id": "tt1"})
}

async fn with_torbox() -> (Backend, FakeTorbox) {
    let torbox = FakeTorbox::start().await;
    let address = torbox.url.clone();
    let backend = Backend::start_with(|core| {
        core.tuning.torbox = address.clone();
        core.tuning.min_video = 1000;
    })
    .await;
    let key = json!({ "key": KEY });
    backend.call(Method::PUT, "/v1/accounts/torbox", key).await;
    (backend, torbox)
}

fn torrent(letter: &str) -> Torrent {
    Torrent {
        hash: letter.repeat(40),
        trackers: vec![],
    }
}

/// An addon for anime: its ids say nothing about seasons.
async fn anime(streams: Value) -> FakeAddon {
    let mut description = manifest("anime");
    description["idPrefixes"] = json!(["kitsu"]);
    let addon = FakeAddon::start(description).await;
    let path = "/stream/series/kitsu%3A9%3A4.json";
    addon.set(path, Answer::Json(json!({ "streams": streams })));
    addon
}

#[tokio::test]
async fn an_anime_episode_is_known_even_without_its_page() {
    let videos = VideoServer::start().await;
    let right = videos.set("/right.mkv", File::Video { size: 5000 });
    let wrong = videos.set("/wrong.mkv", File::Video { size: 5000 });
    let streams = json!([
        source("Anime.S01E09.2160p.mkv", &wrong),
        source("Anime.S01E04.720p.mkv", &right)
    ]);
    let request = json!({"type": "series", "video_id": "kitsu:9:4"});
    for page in [Answer::Status(404), Answer::Never] {
        let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
        let addon = anime(streams.clone()).await;
        addon.set("/meta/series/kitsu%3A9.json", page);
        backend.add(&addon.link).await;
        let start = Instant::now();
        let (status, playback) = play(&backend, request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{playback}");
        assert_eq!(playback["source"]["release"]["episodes"], json!([4]));
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "{:?}",
            start.elapsed()
        );
    }
}

#[tokio::test]
async fn an_anime_pack_never_gives_a_file_by_guess() {
    let (backend, torbox) = with_torbox().await;
    let want = Want {
        episode: Some(4),
        file_idx: Some(1),
        ..Want::default()
    };
    torbox.cache(
        &"a".repeat(40),
        &[
            ("[G] Anime - 04 [1080p].mkv", 10),
            ("[G] Anime - 09 [1080p].mkv", 99),
        ],
    );
    let unlocked = backend.core.unlock(&torrent("a"), &want).await.unwrap();
    assert_eq!(unlocked.filename, "[G] Anime - 04 [1080p].mkv");
    torbox.cache(&"b".repeat(40), &[("one.mkv", 10), ("two.mkv", 99)]);
    let error = backend.core.unlock(&torrent("b"), &want).await.unwrap_err();
    assert_eq!(error.code, Code::FileNotFound);
}

#[tokio::test]
async fn an_absurd_retry_after_does_not_hang_the_search() {
    let backend = Backend::start().await;
    let addon = FakeAddon::start(manifest("one")).await;
    addon.set(
        "/stream/movie/tt1.json",
        Answer::Limited("18446744073709551615"),
    );
    backend.add(&addon.link).await;
    let received = tokio::time::timeout(
        Duration::from_secs(5),
        messages(backend.request_get("/v1/streams/movie/tt1")),
    );
    let received = received.await.unwrap();
    assert_eq!(received[1].1["code"], "upstream_rate_limited");
    assert_eq!(received[2].1["type"], "done");
}

#[tokio::test]
async fn a_torrent_too_large_for_the_plan_does_not_block_the_others() {
    let (backend, torbox) = with_torbox().await;
    torbox.cache(&"a".repeat(40), &[("Movie.mkv", 5000)]);
    torbox.fail("createtorrent", 400, "DOWNLOAD_TOO_LARGE");
    let error = backend
        .core
        .unlock(&torrent("b"), &Want::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::SourceRefused);
    torbox.repair();
    backend
        .core
        .unlock(&torrent("a"), &Want::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_torrent_whose_link_is_dead_leaves_the_account() {
    let videos = VideoServer::start().await;
    let (backend, torbox) = with_torbox().await;
    torbox.cache(&"a".repeat(40), &[("Movie.mkv", 5000)]);
    torbox.link("Movie.mkv", &videos.set("/dead.mkv", File::Status(404)));
    let addon = FakeAddon::start(manifest("one")).await;
    let streams = json!({"streams": [{"infoHash": "a".repeat(40)}]});
    addon.set("/stream/movie/tt1.json", Answer::Json(streams));
    backend.add(&addon.link).await;
    let (_, error) = play(&backend, movie()).await;
    assert_eq!(error["code"], "all_sources_failed", "{error}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(torbox.account().is_empty());
}

#[tokio::test]
async fn a_new_link_does_not_serve_the_answers_of_the_old_one() {
    let named = |name: &str| json!({"meta": {"id": "tt1", "type": "movie", "name": name}});
    let old = FakeAddon::start(manifest("old")).await;
    let new = FakeAddon::start(manifest("new")).await;
    old.set("/meta/movie/tt1.json", Answer::Json(named("Old")));
    new.set("/meta/movie/tt1.json", Answer::Json(named("New")));
    let backend = Backend::start().await;
    let (_, addon) = backend.add(&old.link).await;
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "Old");
    let path = format!("/v1/addons/{}", addon["id"].as_str().unwrap());
    backend
        .call(Method::PATCH, &path, json!({"link": new.link}))
        .await;
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "New");
}

#[tokio::test]
async fn a_slow_refresh_does_not_undo_a_new_link() {
    let old = FakeAddon::start(manifest("old")).await;
    let new = FakeAddon::start(manifest("new")).await;
    let backend = Backend::start().await;
    let (_, addon) = backend.add(&old.link).await;
    let path = format!("/v1/addons/{}", addon["id"].as_str().unwrap());
    old.set(
        "/manifest.json",
        Answer::Slow(Duration::from_millis(600), manifest("old")),
    );
    let refresh = format!("{path}/refresh");
    let change = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        backend
            .call(Method::PATCH, &path, json!({"link": new.link}))
            .await
    };
    futures::join!(backend.call(Method::POST, &refresh, Value::Null), change);
    assert_eq!(backend.get("/v1/addons").await[0]["name"], "Addon new");
}

#[tokio::test]
async fn the_late_refusal_of_an_old_key_does_not_block_the_new_one() {
    let (backend, torbox) = with_torbox().await;
    torbox.cache(&"a".repeat(40), &[("Movie.mkv", 5000)]);
    torbox.fail("createtorrent", 401, "BAD_TOKEN");
    torbox.slow_down(Duration::from_millis(500));
    let old = async { backend.core.unlock(&torrent("a"), &Want::default()).await };
    let change = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        torbox.slow_down(Duration::ZERO);
        let key = json!({ "key": KEY });
        backend.call(Method::PUT, "/v1/accounts/torbox", key).await
    };
    let (refused, (status, _)) = futures::join!(old, change);
    assert_eq!(refused.unwrap_err().code, Code::AccountKeyInvalid);
    assert_eq!(status, StatusCode::OK);
    torbox.repair();
    backend
        .core
        .unlock(&torrent("a"), &Want::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn two_keys_checked_together_get_their_own_answer() {
    let (backend, torbox) = with_torbox().await;
    torbox.slow_down(Duration::from_millis(300));
    let put = |key: &str| {
        let body = json!({ "key": key });
        backend.call(Method::PUT, "/v1/accounts/torbox", body)
    };
    let ((wrong, _), (right, _)) = futures::join!(put("wrong-key-0123456789ab"), put(KEY));
    assert_eq!(wrong, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(right, StatusCode::OK);
}

#[tokio::test]
async fn an_address_that_repeats_an_option_of_the_addon_is_relayed() {
    let videos = VideoServer::start().await;
    // The real host of the video server is private, hence always relayed: only the rule is tested.
    let url = |text: &str| url::Url::parse(text).unwrap();
    for (link, video, secret) in [
        (
            "https://a.example/providers=yts|torbox=SECRETKEY1/manifest.json",
            "https://cdn.example/SECRETKEY1/v.mkv",
            true,
        ),
        (
            "https://a.example/manifest.json?key=SECRETKEY1",
            "https://cdn.example/v.mkv?t=SECRETKEY1",
            true,
        ),
        (
            "https://a.example/%7B%22key%22%3A%22SECRETKEY1%22%7D/manifest.json",
            "https://cdn.example/SECRETKEY1/v.mkv",
            true,
        ),
        (
            "https://a.example/providers=yts/manifest.json",
            "https://cdn.example/other/v.mkv",
            false,
        ),
    ] {
        assert_eq!(
            film_core::playback::play::repeats_a_secret(&url(link), &url(video)),
            secret,
            "{link}"
        );
    }
    drop(videos);
}

/// Opens one source through the relay.
async fn relayed(streams: Value) -> (Backend, String) {
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    let addon = FakeAddon::start(manifest("one")).await;
    addon.set(
        "/stream/movie/tt1.json",
        Answer::Json(json!({ "streams": streams })),
    );
    backend.add(&addon.link).await;
    let (status, playback) = play(&backend, movie()).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    let url = playback["url"].as_str().unwrap().to_owned();
    (backend, url)
}

#[tokio::test]
async fn a_playlist_is_recognized_by_its_content() {
    let videos = VideoServer::start().await;
    let main = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.php\n";
    let low = "#EXTM3U\n#EXTINF:4,\nseg1.ts\n";
    let url = videos.set("/main.php", File::Page("text/plain", main));
    videos.set("/low.php", File::Page("text/plain", low));
    videos.set("/seg1.ts", File::Video { size: MB });
    let (backend, mut address) = relayed(json!([{ "url": url }])).await;
    for _ in 0..2 {
        let text = backend
            .bare(Method::GET, &address)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        address = text.lines().last().unwrap().to_owned();
        assert!(address.starts_with("/v1/media/"), "{text}");
    }
    let segment = backend.bare(Method::GET, &address).send().await.unwrap();
    assert!(segment.bytes().await.unwrap() == bytes(0, MB));
}

#[tokio::test]
async fn a_playlist_with_too_many_lines_is_refused() {
    let videos = VideoServer::start().await;
    let text: &'static str =
        Box::leak(("#EXTM3U\n".to_owned() + &"a\n".repeat(2_000_000)).into_boxed_str());
    let url = videos.set("/main.m3u8", File::Page("application/x-mpegurl", text));
    let (backend, address) = relayed(json!([{ "url": url }])).await;
    let response = backend.bare(Method::GET, &address).send().await.unwrap();
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "upstream_too_large");
}

#[tokio::test]
async fn a_rate_limit_in_the_middle_of_a_movie_is_waited_for() {
    let videos = VideoServer::start().await;
    let url = videos.set("/a.mkv", File::Video { size: 5 * MB });
    let (backend, address) = relayed(json!([{ "url": url }])).await;
    let before = videos.asked("/a.mkv").len();
    videos.set(
        "/a.mkv",
        File::Limited {
            size: 5 * MB,
            times: 2,
            retry_after: "1",
        },
    );
    let start = Instant::now();
    let response = backend.bare(Method::GET, &address).send().await.unwrap();
    assert!(response.bytes().await.unwrap() == bytes(0, 5 * MB));
    assert!(
        start.elapsed() >= Duration::from_secs(2),
        "the server asked for 1 second, twice"
    );
    assert_eq!(videos.asked("/a.mkv").len() - before, 3);
}

#[tokio::test]
async fn a_chosen_source_that_is_dead_says_so_at_once() {
    let videos = VideoServer::start().await;
    let dead = videos.set("/dead.mkv", File::Status(404));
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    let addon = FakeAddon::start(manifest("one")).await;
    let streams = json!({"streams": [source("a.mkv", &dead), {"infoHash": "a".repeat(40)}]});
    addon.set("/stream/movie/tt1.json", Answer::Json(streams));
    let mute = FakeAddon::start(manifest("mute")).await;
    mute.set("/stream/movie/tt1.json", Answer::Never);
    backend.add(&addon.link).await;
    backend.add(&mute.link).await;
    let hunt = backend.core.hunt("movie", "tt1").await.unwrap();
    let found = hunt.answer(0).await.unwrap().result.unwrap();
    for (n, code) in [(0, "all_sources_failed"), (1, "debrid_missing")] {
        let mut request = movie();
        request["source_id"] = json!(found[n].source.id);
        let start = Instant::now();
        let (_, error) = play(&backend, request).await;
        assert_eq!(error["code"], code, "{error}");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
    }
}
