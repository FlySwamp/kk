#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::video::{File, VideoServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

fn direct(name: &str, url: &str) -> Value {
    json!({"name": "S", "url": url, "behaviorHints": {"filename": name, "videoSize": 5_000_000_000_u64}})
}

fn torrent(name: &str, hash: char, people: u32) -> Value {
    json!({"name": "T", "title": format!("{name}\n👤 {people} 💾 2.5 GB ⚙️ Site"),
        "infoHash": hash.to_string().repeat(40), "fileIdx": 1, "behaviorHints": {"filename": name}})
}

async fn backend() -> Backend {
    Backend::start_with(|core| core.tuning.min_video = 1000).await
}

fn shelf_ids(found: &Value) -> Vec<&str> {
    let shelves = found["shelves"].as_array().unwrap().iter();
    shelves.map(|s| s["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn sources_of_several_addons_are_tidied_up_and_one_of_them_plays() {
    let videos = VideoServer::start().await;
    let link = videos.set("/a.mkv", File::Video { size: 9000 });
    let (first, second) = (
        FakeAddon::start(manifest("one")).await,
        FakeAddon::start(manifest("two")).await,
    );
    let same = torrent("Movie.2024.2160p.HDR10.WEB-DL.x265-A.mkv", 'a', 12);
    let streams = json!([
        same,
        direct("Movie.2024.English.1080p.WEB-DL.x264-A.mkv", &link)
    ]);
    first.set(
        "/stream/movie/tt1.json",
        Answer::Json(json!({ "streams": streams })),
    );
    let streams = json!([
        torrent("Movie.2024.2160p.HDR10.WEB-DL.x265-A.mkv", 'a', 40),
        torrent("Movie.2024.HDCAM.x264-A.mkv", 'b', 900)
    ]);
    second.set(
        "/stream/movie/tt1.json",
        Answer::Json(json!({ "streams": streams })),
    );
    let backend = backend().await;
    backend.add(&first.link).await;
    backend.add(&second.link).await;

    let found = backend.get("/v1/sources/movie/tt1").await;
    assert_eq!(found["complete"], true);
    assert_eq!(shelf_ids(&found), ["2160_hdr", "1080"]);
    assert_eq!(
        (&found["hidden"], &found["duplicates"]),
        (&json!(1), &json!(1))
    );
    let top = &found["shelves"][0]["sources"][0];
    assert_eq!(top["addon_names"], json!(["Addon one", "Addon two"]));
    assert_eq!(top["seeders"], 40);
    assert_eq!(top["problem"], "debrid_missing");
    let playable = &found["shelves"][1]["sources"][0];
    assert_eq!(playable["recommended"], true);
    assert_eq!(playable["problem"], Value::Null);
    assert_eq!(playable["size_bytes"], 5_000_000_000_u64);
    assert_eq!(found["choices"][0]["language"], "en");
    assert_eq!(found["choices"][0]["smallest"], playable["id"]);

    let body = json!({"type": "movie", "video_id": "tt1", "source_id": playable["id"]});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["reasons"], json!(["asked_by_user"]));
}

#[tokio::test]
async fn a_slow_addon_does_not_hold_the_shelves_back() {
    let (quick, slow) = (
        FakeAddon::start(manifest("one")).await,
        FakeAddon::start(manifest("two")).await,
    );
    let streams = json!({"streams": [torrent("Movie.2024.1080p.WEB-DL.mkv", 'a', 3)]});
    quick.set("/stream/movie/tt1.json", Answer::Json(streams));
    slow.set("/stream/movie/tt1.json", Answer::Never);
    let backend = backend().await;
    backend.add(&quick.link).await;
    backend.add(&slow.link).await;
    let start = Instant::now();
    let found = backend.get("/v1/sources/movie/tt1").await;
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(found["complete"], false);
    assert_eq!(shelf_ids(&found), ["1080"]);
    let start = Instant::now();
    backend.get("/v1/sources/movie/tt1?wait_ms=0").await;
    assert!(start.elapsed() < Duration::from_millis(300));
}

/// Sport, comics, whatever comes next: what an addon invents is browsed, shown on the home page,
/// played and followed without a line of code here.
#[tokio::test]
async fn an_addon_of_a_kind_nobody_thought_of_works_by_itself() {
    let videos = VideoServer::start().await;
    let link = videos.set("/match.mkv", File::Video { size: 9000 });
    let mut description = manifest("sports");
    description["types"] = json!(["hologram"]);
    description["idPrefixes"] = json!(["match:"]);
    description["catalogs"] = json!([{"type": "hologram", "id": "today", "name": "Today"}]);
    let addon = FakeAddon::start(description).await;
    let item = json!({"id": "match:1", "type": "hologram", "name": "A against B"});
    addon.set(
        "/catalog/hologram/today.json",
        Answer::Json(json!({ "metas": [item] })),
    );
    addon.set(
        "/meta/hologram/match%3A1.json",
        Answer::Json(json!({ "meta": item })),
    );
    addon.set(
        "/stream/hologram/match%3A1.json",
        Answer::Json(json!({"streams": [direct("A.against.B.4320p.WEB-DL.mkv", &link)]})),
    );
    let backend = backend().await;
    let (status, added) = backend.add(&addon.link).await;
    assert_eq!(status, StatusCode::OK, "{added}");

    let home = backend.get("/v1/home").await;
    let rows = home["rows"].as_array().unwrap();
    let row = rows.iter().find(|r| r["kind"] == "catalog").unwrap();
    assert_eq!(row["name"], "Today");
    assert_eq!(row["items"][0]["title"]["type"], "hologram");
    let page = backend.get("/v1/meta/hologram/match:1").await;
    assert_eq!(page["name"], "A against B");
    let found = backend.get("/v1/sources/hologram/match:1").await;
    assert_eq!(shelf_ids(&found), ["4320"], "a quality of tomorrow");

    let body = json!({"type": "hologram", "video_id": "match:1"});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    let session = playback["session_id"].as_str().unwrap();
    let hour = 3_600_000;
    for (n, position) in [(1, 0), (2, 600_000)] {
        let beat = json!({"n": n, "at_ms": position, "position_ms": position,
            "duration_ms": hour, "state": "playing"});
        let path = format!("/v1/sessions/{session}/progress");
        let (status, _) = backend.call(Method::POST, &path, beat).await;
        assert_eq!(status, StatusCode::OK);
    }
    let list = backend.get("/v1/continue").await;
    assert_eq!(list[0]["title"]["name"], "A against B");
    let path = "/v1/library/hologram/match:1";
    backend.call(Method::PUT, path, Value::Null).await;
    let library = backend.get("/v1/library?type=hologram").await;
    assert_eq!(library["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_catalog_of_an_addon_appears_after_its_daily_refresh() {
    let addon = FakeAddon::start(manifest("one")).await;
    let backend = backend().await;
    backend.add(&addon.link).await;
    assert_eq!(backend.get("/v1/catalogs").await, json!([]));
    let mut description = manifest("one");
    description["catalogs"] = json!([{"type": "movie", "id": "fresh", "name": "Fresh"}]);
    addon.set("/manifest.json", Answer::Json(description));
    let item = json!({"id": "tt1", "type": "movie", "name": "M"});
    addon.set(
        "/catalog/movie/fresh.json",
        Answer::Json(json!({ "metas": [item] })),
    );
    // A day later.
    sqlx::query("UPDATE addons SET refreshed_at = 0")
        .execute(backend.core.db.writer())
        .await
        .unwrap();
    let backend = backend.restart().await;
    backend.core.refresh_old_addons().await.unwrap();
    let home = backend.get("/v1/home").await;
    let rows = home["rows"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["name"] == "Fresh"), "{home}");
}
