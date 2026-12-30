//! Section 7 of the backlog, line by line. Most lines have their test next to what they protect:
//!
//! | Failure | Test |
//! |---|---|
//! | No Internet | here, and `home::the_home_page_shows_without_internet` |
//! | Slow, silent or wrong addon | `sources::each_answer_arrives_as_soon_as_it_is_there`, `home::a_broken_row_is_left_out_and_a_slow_one_comes_later` |
//! | One malformed source in a list | here |
//! | Wrong debrid key, subscription over | `debrid::every_refusal_has_a_clear_code`, `debrid::a_dead_key_is_not_tried_again_and_again` |
//! | Too many requests | `review::a_rate_limit_in_the_middle_of_a_movie_is_waited_for`, `network::client` |
//! | Debrid link expired while watching | `relay::a_link_that_dies_in_the_middle_is_replaced` |
//! | Wrong file in a pack | `review::an_anime_pack_never_gives_a_file_by_guess`, `services::debrid::select` |
//! | Process killed, power cut | `storage::db::killing_the_process_loses_nothing` |
//! | Disk full | here, and `storage::db::a_full_disk_is_a_clear_error_and_changes_nothing` |
//! | Damaged database | `storage::db::a_damaged_database_is_reported_then_recovered_and_kept` |
//! | Clock of the computer changed | `watching::the_history_is_read_page_by_page_in_the_order_of_what_was_done` |
//! | Two devices at once | `watching::two_devices_at_once_the_last_news_wins` |
//! | Two programs on the same data | here |
//! | Port already used | `access::a_busy_port_is_explained` |
#![allow(clippy::unwrap_used)]

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::stage::{MINUTE, stage};
use common::video::{File, VideoServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn without_internet_what_was_seen_is_still_there() {
    let stage = stage().await;
    let mut player = stage.play("series", "tt9:1:1").await;
    player.watch(0, 20 * MINUTE).await;
    player.stop().await;
    stage
        .send(Method::PUT, "/v1/library/movie/tt1", Value::Null)
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let backend = stage.backend.restart().await;
    stage.addon.go_down();
    let state = backend.get("/v1/state/series/tt9").await;
    assert_eq!(state["action"]["name"], "Episode 1.1");
    assert_eq!(
        backend.get("/v1/continue").await[0]["title"]["name"],
        "A series"
    );
    assert_eq!(
        backend.get("/v1/history").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        backend.get("/v1/library").await["items"][0]["title"]["name"],
        "A movie"
    );
    let change = json!({"playback.hdr": false});
    let (status, _) = backend.call(Method::PATCH, "/v1/settings", change).await;
    assert_eq!(status, StatusCode::OK);
    let path = "/v1/watched/series/tt9";
    let (status, _) = backend.call(Method::PUT, path, json!({"season": 1})).await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (status, error) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["attempts"][0]["code"], "upstream_error");
}

#[tokio::test]
async fn one_malformed_source_does_not_hide_the_others() {
    let videos = VideoServer::start().await;
    let link = videos.set("/a.mkv", File::Video { size: 5000 });
    let addon = FakeAddon::start(manifest("one")).await;
    let streams = json!({"streams": [
        {"url": 12, "name": "wrong type"},
        {"url": "not an address"},
        "not even an object",
        {"infoHash": "too short"},
        null,
        {"url": link, "name": "Movie 1080p", "behaviorHints": {"filename": 7}},
        {"url": link, "name": "Movie 1080p", "description": "Fine"},
    ]});
    addon.set("/stream/movie/tt1.json", Answer::Json(streams));
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    backend.add(&addon.link).await;
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
}

#[tokio::test]
async fn a_full_disk_does_not_stop_a_movie() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    // SQLite reports this limit exactly like a disk without space.
    let limit = async |pages: &str| {
        let sql = format!("PRAGMA max_page_count = {pages}");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(stage.backend.core.db.writer())
            .await
            .unwrap();
    };
    limit("1").await;
    let value = json!("x".repeat(60_000));
    let path = "/v1/client-state/pc/big";
    let (status, error) = stage.backend.call(Method::PUT, path, value).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(error["code"], "storage_full");
    // The movie plays, even if it cannot be followed.
    for n in 0..40 {
        let body =
            json!({"type": "series", "video_id": "tt9:1:1", "device": {"max_height": 700 + n}});
        let (status, playback) = stage.backend.call(Method::POST, "/v1/play", body).await;
        assert_eq!(status, StatusCode::OK, "{playback}");
    }
    assert_eq!(
        stage.backend.get("/v1/continue").await[0]["action"]["video_id"],
        "tt1"
    );
    limit("1000000").await;
    let progress = player.watch(10 * MINUTE, 12 * MINUTE).await;
    assert_eq!(progress["watched_ms"], 12 * MINUTE);
}

#[tokio::test]
async fn a_playback_that_could_not_be_followed_ends_all_the_same() {
    let stage = stage().await;
    let last = json!({"n": 1, "at_ms": 0, "position_ms": 0, "state": "playing"});
    for body in [json!({}), json!({ "last": last })] {
        let player = stage.play("movie", "tt1").await;
        // As when the disk was full at the start.
        sqlx::query("DELETE FROM viewings")
            .execute(stage.backend.core.db.writer())
            .await
            .unwrap();
        let path = format!("/v1/sessions/{}/stop", player.session);
        let (_, error) = stage.backend.call(Method::POST, &path, body).await;
        assert_eq!(error["code"], "session_gone");
        let path = format!("/v1/sessions/{}/torrent", player.session);
        let (_, error) = stage.backend.call(Method::GET, &path, Value::Null).await;
        assert_eq!(
            error["code"], "session_gone",
            "nothing runs for it any more"
        );
    }
}

#[test]
fn a_running_backend_is_never_changed_behind_its_back() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), [9; 32]).unwrap();
    let command = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_film-server"));
        command.env("FILM_DATA_DIR", dir.path()).args(args);
        command.stdin(Stdio::null());
        command
    };
    let mut server = command(&["--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .map(common::Running)
        .unwrap();
    let mut line = String::new();
    let output = server.0.stdout.take().unwrap();
    BufReader::new(output).read_line(&mut line).unwrap();
    assert!(line.contains("listening"), "{line}");
    for args in [&["add-addons"][..], &["--listen", "127.0.0.1:0"]] {
        let refused = command(args).output().unwrap();
        let reason = String::from_utf8(refused.stderr).unwrap();
        assert!(
            !refused.status.success() && reason.contains("already running"),
            "{reason}"
        );
    }
    assert!(
        command(&["token"]).status().unwrap().success(),
        "it only reads"
    );
    drop(server);
    assert!(command(&["add-addons"]).status().unwrap().success());
}
