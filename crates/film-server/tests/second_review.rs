//! Defects found by the independent review of steps 2 to 5. Each test failed before its correction.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::stage::{HOUR, MINUTE, Player, Stage, date, stage, stage_with};
use common::tmdb::{FakeTmdb, KEY};
use common::video::File;
use futures::poll;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

fn hour() -> i64 {
    HOUR as i64
}

#[tokio::test]
async fn a_reader_that_hangs_up_does_not_hide_a_change_from_the_next_one() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt1 595"]);
    player.watch(10 * MINUTE, 40 * MINUTE).await;
    {
        let mut reading = Box::pin(stage.backend.core.continue_watching(None));
        assert!(poll!(&mut reading).is_pending());
    }
    assert_eq!(stage.continued().await, ["resume tt1 2395"]);
}

#[tokio::test]
async fn an_app_that_closes_right_after_its_last_message_is_heard() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    let path = format!("/v1/sessions/{}/progress", player.session);
    for n in 0..40 {
        let position = (11 + n) * MINUTE / 2 + 5 * MINUTE;
        let beat = json!({"n": 100 + n, "at_ms": HOUR + position, "position_ms": position,
            "duration_ms": HOUR, "state": "playing"});
        let request = stage.backend.request(Method::POST, &path).json(&beat);
        // The connection is cut a moment after the message left.
        let _ = tokio::time::timeout(Duration::from_millis(3), request.send()).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let state = stage.state("movie", "tt1").await;
    let kept = state["videos"][0]["resume_ms"].as_u64().unwrap();
    assert!(kept > 28 * MINUTE, "{} minutes", kept / MINUTE);
}

fn with_catalogs(id: &str, broken: bool) -> Value {
    let mut description = manifest(id);
    description["catalogs"] = json!([{"type": "movie", "id": "top", "name": "Top"}]);
    if broken {
        let broken = json!({"type": "movie", "id": "broken", "name": "Broken"});
        description["catalogs"].as_array_mut().unwrap().push(broken);
    }
    description
}

fn movie(n: usize) -> Value {
    let genre = ["Crime", "Comedy"][n % 2];
    json!({"id": format!("tt{n}"), "type": "movie", "name": format!("Movie {n}"),
        "poster": "https://img.example/p.jpg",
        "links": [{"name": genre, "category": "Genres", "url": "stremio:///discover"}]})
}

#[tokio::test]
async fn a_catalog_that_never_works_does_not_make_the_home_page_reload_for_ever() {
    let addon = FakeAddon::start(with_catalogs("one", true)).await;
    let movies: Vec<_> = (100..160).map(movie).collect();
    addon.set(
        "/catalog/movie/top.json",
        Answer::Json(json!({ "metas": movies })),
    );
    addon.set("/catalog/movie/broken.json", Answer::Status(404));
    for n in 100..160 {
        let page = json!({"meta": movie(n)});
        addon.set(&format!("/meta/movie/tt{n}.json"), Answer::Json(page));
    }
    let backend = Backend::start().await;
    backend.add(&addon.link).await;
    for n in 100..104 {
        let path = format!("/v1/watched/movie/tt{n}");
        backend.call(Method::PUT, &path, json!({})).await;
        backend.get("/v1/home").await;
    }
    // An interface that reloads each time it is told to.
    let mut events = backend.core.events.subscribe();
    let mut reloads = 0;
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        let wait = tokio::time::timeout(Duration::from_millis(500), events.recv());
        if let Ok(Ok(event)) = wait.await
            && serde_json::to_value(event).unwrap()["path"] == "/v1/home"
        {
            reloads += 1;
            backend.get("/v1/home").await;
        }
    }
    assert!(reloads < 5, "{reloads} reloads");
}

#[tokio::test]
async fn the_home_page_does_not_wait_for_a_silent_tmdb() {
    let tmdb = FakeTmdb::start().await;
    let url = tmdb.url.clone();
    let stage = stage_with(move |core| core.tuning.tmdb = url.clone()).await;
    let key = json!({ "key": KEY });
    stage.send(Method::PUT, "/v1/accounts/tmdb", key).await;
    tmdb.mute();
    for n in 0..20 {
        let path = format!("/v1/feedback/movie/tt5{n:02}");
        let like = json!({"value": "like"});
        stage.send(Method::PUT, &path, like).await;
    }
    let start = Instant::now();
    stage.backend.get("/v1/home").await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn a_silent_addon_costs_a_list_one_wait_not_one_for_each_title() {
    let stage = stage().await;
    let silent = FakeAddon::start(manifest("silent")).await;
    stage.backend.add(&silent.link).await;
    for n in 0..25 {
        silent.set(&format!("/meta/movie/tt7{n:02}.json"), Answer::Never);
    }
    // Written as an import does, without asking for the pages.
    let mut tx = stage.backend.core.db.writer().begin().await.unwrap();
    for n in 0..25 {
        sqlx::query(
            "INSERT INTO viewings (id, type, title_id, video_id, episode, rank, started_at,
                updated_at, state, finished, by_hand)
             VALUES (?1, 'movie', ?1, ?1, 1, ?2, 1, 1, 'stopped', 1, 1)",
        )
        .bind(format!("tt7{n:02}"))
        .bind(100 + n)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    stage.backend.core.clear_memory();
    for path in ["/v1/continue", "/v1/history"] {
        let start = Instant::now();
        stage.backend.get(path).await;
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{path}: {:?}",
            start.elapsed()
        );
    }
}

#[tokio::test]
async fn another_screen_or_new_settings_are_not_given_the_old_source() {
    let stage = stage().await;
    let link = stage.videos.set("/v.mkv", File::Video { size: 9000 });
    let source =
        |name: &str| json!({"name": name, "url": link, "behaviorHints": {"filename": name}});
    let episode = |e: u32| {
        json!({"streams": [
            source(&format!("Show.S01E0{e}.ENGLISH.2160p.WEB-DL.mkv")),
            source(&format!("Show.S01E0{e}.ENGLISH.1080p.WEB-DL.mkv")),
            source(&format!("Show.S01E0{e}.FRENCH.1080p.WEB-DL.mkv")),
        ]})
    };
    for e in 1..=2 {
        let path = format!("/stream/series/tt9%3A1%3A{e}.json");
        stage.addon.set(&path, Answer::Json(episode(e)));
    }
    let play = async |video: &str, max: u32| {
        let body = json!({"type": "series", "video_id": video, "device": {"max_height": max}});
        let playback = stage.send(Method::POST, "/v1/play", body).await;
        let release = playback["source"]["release"].clone();
        let mut player = Player::of(&stage.backend, playback);
        player.watch(0, 2 * MINUTE).await;
        player.stop().await;
        (release["resolution"].clone(), release["languages"].clone())
    };
    assert_eq!(play("tt9:1:1", 2160).await.0, 2160);
    assert_eq!(
        play("tt9:1:1", 1080).await.0,
        1080,
        "the same one on a phone"
    );
    assert_eq!(
        play("tt9:1:1", 2160).await.0,
        2160,
        "what was chosen for a phone does not keep the television from its picture"
    );
    assert_eq!(play("tt9:1:2", 1080).await.0, 1080, "the next one");
    let change = json!({"playback.audio_languages": ["fr"]});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    assert_eq!(play("tt9:1:1", 2160).await.1, json!(["french"]));
}

#[tokio::test]
async fn two_clicks_at_once_mark_a_season_once() {
    let stage = stage().await;
    let which = json!({"season": 1});
    let path = "/v1/watched/series/tt9";
    futures::join!(
        stage.send(Method::PUT, path, which.clone()),
        stage.send(Method::PUT, path, which.clone()),
        stage.send(Method::PUT, path, which.clone()),
    );
    let state = stage.state("series", "tt9").await;
    let videos = state["videos"].as_array().unwrap();
    assert!(videos.iter().all(|v| v["times"] == 1), "{videos:?}");
    assert_eq!(stage.continued().await, ["next tt9:2:1"]);
}

#[tokio::test]
async fn a_player_on_pause_does_not_bring_back_what_was_removed() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    player.say(10 * MINUTE, "paused").await;
    let path = "/v1/continue/movie/tt1";
    stage.send(Method::DELETE, path, Value::Null).await;
    player.say(10 * MINUTE, "paused").await;
    assert_eq!(stage.continued().await, Vec::<String>::new());
    let path = "/v1/history/movie/tt1";
    stage.send(Method::DELETE, path, Value::Null).await;
    player.say(10 * MINUTE, "paused").await;
    let history = stage.backend.get("/v1/history").await;
    assert_eq!(history["items"], json!([]));
    player.watch(10 * MINUTE, 12 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt1 715"], "playing again");
}

#[tokio::test]
async fn many_finished_movies_do_not_push_a_series_out_of_continue() {
    let stage = stage().await;
    stage.finish("series", "tt9:1:1").await;
    for n in 0..70 {
        let path = format!("/v1/watched/movie/tt6{n:02}");
        let which = json!({"video_id": format!("tt6{n:02}")});
        stage.send(Method::PUT, &path, which).await;
    }
    assert_eq!(stage.continued().await, ["next tt9:1:2"]);
}

/// A series known by another service than IMDb.
async fn foreign_series(stage: &Stage, id: &str, videos: Value) -> FakeAddon {
    let mut description = manifest("foreign");
    description["idPrefixes"] = json!([id]);
    let addon = FakeAddon::start(description).await;
    let page = json!({"meta": {"id": id, "type": "series", "name": "Other", "videos": videos}});
    let path = format!("/meta/series/{}.json", id.replace(':', "%3A"));
    addon.set(&path, Answer::Json(page));
    stage.backend.add(&addon.link).await;
    addon
}

#[tokio::test]
async fn an_id_that_holds_the_season_leads_to_the_right_episode() {
    let stage = stage().await;
    let videos = json!([
        {"id": "tmdb:7:1:1", "season": 1, "episode": 1, "title": "One", "released": date(-9)},
        {"id": "tmdb:7:1:2", "season": 1, "episode": 2, "title": "Two", "released": date(-8)},
    ]);
    let addon = foreign_series(&stage, "tmdb:7", videos).await;
    let link = stage.videos.set("/v.mkv", File::Video { size: 9000 });
    let source =
        |name: &str| json!({"name": name, "url": link, "behaviorHints": {"filename": name}});
    let streams =
        json!({"streams": [source("Seven.S03E01.2160p.mkv"), source("Seven.S01E01.720p.mkv")]});
    addon.set(
        "/stream/series/tmdb%3A7%3A1%3A1.json",
        Answer::Json(streams),
    );
    let mut player = stage.play("series", "tmdb:7:1:1").await;
    assert_eq!(player.playback["source"]["release"]["seasons"], json!([1]));
    player.watch(0, HOUR).await;
    player.stop().await;
    let state = stage.state("series", "tmdb:7").await;
    assert_eq!(state["action"]["video_id"], "tmdb:7:1:2", "{state}");
}

#[tokio::test]
async fn an_episode_finished_while_its_page_was_missing_still_counts() {
    let stage = stage().await;
    let videos: Vec<_> = (1..=4)
        .map(|e| json!({"id": format!("kitsu:7:{e}"), "season": 1, "episode": e, "title": "E", "released": date(-9)}))
        .collect();
    let addon = foreign_series(&stage, "kitsu:7", json!(videos)).await;
    let page = "/meta/series/kitsu%3A7.json";
    let link = stage.videos.set("/v.mkv", File::Video { size: 9000 });
    for e in 1..=4 {
        let path = format!("/stream/series/kitsu%3A7%3A{e}.json");
        let streams = json!({"streams": [{"name": "s", "url": link}]});
        addon.set(&path, Answer::Json(streams));
    }
    for e in 1..=2 {
        stage.finish("series", &format!("kitsu:7:{e}")).await;
    }
    addon.set(page, Answer::Status(500));
    stage.backend.core.clear_cache().await.unwrap();
    stage.finish("series", "kitsu:7:3").await;
    let again =
        json!({"meta": {"id": "kitsu:7", "type": "series", "name": "Other", "videos": videos}});
    addon.set(page, Answer::Json(again));
    stage.backend.core.clear_cache().await.unwrap();
    let state = stage.state("series", "kitsu:7").await;
    assert_eq!(state["action"]["video_id"], "kitsu:7:4", "{state}");
}

#[tokio::test]
async fn an_old_page_does_not_delay_the_news_of_an_episode() {
    let stage = stage().await;
    stage
        .send(Method::PUT, "/v1/library/series/tt9", Value::Null)
        .await;
    let core = &stage.backend.core;
    let now = film_core::now_ms();
    sqlx::query("UPDATE decisions SET listed_at = ?")
        .bind(now - 7 * 24 * hour())
        .execute(core.db.writer())
        .await
        .unwrap();
    // The page known is from last week, and the addon has a new one.
    core.announce_releases(now).await.unwrap();
    let videos = json!([
        {"id": "tt9:1:1", "season": 1, "episode": 1, "title": "Old", "released": date(-900)},
        {"id": "tt9:9:1", "season": 9, "episode": 1, "title": "New", "released": date(-1)},
    ]);
    let page =
        json!({"meta": {"id": "tt9", "type": "series", "name": "A series", "videos": videos}});
    stage.addon.set("/meta/series/tt9.json", Answer::Json(page));
    sqlx::query("UPDATE cache SET fresh_until = 0")
        .execute(core.db.cache())
        .await
        .unwrap();
    let backend = stage.backend.restart().await;
    let mut events = backend.core.events.subscribe();
    // At each hour, as the backend does by itself.
    for n in 0..3 {
        backend
            .core
            .announce_releases(now + n * hour())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut said = 0;
    while let Ok(event) = events.try_recv() {
        said += u32::from(serde_json::to_value(event).unwrap()["type"] == "new_episodes");
    }
    assert_eq!(said, 1);
}

#[tokio::test]
async fn the_last_message_that_arrives_after_leaving_still_counts() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    let stop = format!("/v1/sessions/{}/stop", player.session);
    stage.send(Method::POST, &stop, json!({})).await;
    let late = player.watch(10 * MINUTE, 20 * MINUTE).await;
    assert_eq!(late["position_ms"], 20 * MINUTE);
    let list = stage.backend.get("/v1/continue").await;
    assert_eq!(list[0]["action"]["position_ms"], 20 * MINUTE - 5000);
    assert_eq!(list[0]["playing"], false, "it was left");
}

#[tokio::test]
async fn copies_made_before_an_import_do_not_push_the_daily_backups_out() {
    let backend = Backend::start().await;
    let now = film_core::now_ms();
    let day = 24 * hour();
    for n in (0..7).rev() {
        backend.core.db.backup_if_due(now - n * day).await.unwrap();
    }
    for n in 0..9 {
        backend.core.db.backup_now(now + n).await.unwrap();
    }
    let folder = backend.dir.path().join("backups");
    let names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let count = |start: &str| names.iter().filter(|n| n.starts_with(start)).count();
    assert_eq!(count("film-"), 7, "{names:?}");
    assert_eq!(count("before-"), 3, "{names:?}");
}

#[tokio::test]
async fn a_long_history_is_cleared_in_one_go() {
    let stage = stage().await;
    let mut tx = stage.backend.core.db.writer().begin().await.unwrap();
    for n in 0..5000 {
        sqlx::query(
            "INSERT INTO viewings (id, type, title_id, video_id, rank, started_at, updated_at,
                state, finished) VALUES (?1, 'movie', ?1, ?1, ?2, 1, 1, 'stopped', 1)",
        )
        .bind(format!("old{n}"))
        .bind(n + 10)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO beats VALUES (?, 1, 0, 0, 0, 'playing', 1.0)")
            .bind(format!("old{n}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    let start = Instant::now();
    stage.send(Method::DELETE, "/v1/history", Value::Null).await;
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM beats")
        .fetch_one(stage.backend.core.db.reader())
        .await
        .unwrap();
    assert_eq!(left, 0);
    let progress = player.watch(10 * MINUTE, 12 * MINUTE).await;
    assert_eq!(
        progress["watched_ms"],
        2 * MINUTE,
        "the one playing goes on"
    );
}

#[tokio::test]
async fn an_unnumbered_series_is_followed_in_the_order_of_its_dates() {
    let stage = stage().await;
    let videos = json!([
        {"id": "show:b", "title": "Second", "released": date(-8)},
        {"id": "show:a", "title": "First", "released": date(-9)},
    ]);
    foreign_series(&stage, "show:x", videos).await;
    let which = json!({"video_id": "show:a"});
    let path = "/v1/watched/series/show:x";
    let state = stage.send(Method::PUT, path, which).await;
    assert_eq!(state["action"]["video_id"], "show:b", "{state}");
}

#[tokio::test]
async fn unauthorized_and_unknown_requests_are_still_answered_as_usual() {
    let backend = Backend::start().await;
    let response = backend.bare(Method::GET, "/v1/home").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let id = response.headers()["x-request-id"].clone();
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["request_id"], id.to_str().unwrap());
}
