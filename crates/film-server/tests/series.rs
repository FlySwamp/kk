#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::fake::Answer;
use common::messages;
use common::skips::FakeSkips;
use common::stage::{HOUR, MINUTE, Player, Stage, date, stage, stage_with};
use common::video::File;
use film_core::playback::play::PlayRequest;
use film_core::services::skip::Chapter;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn wait_until(mut done: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed().as_secs() < 10, "it never happened");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn session(player: &Player<'_>, what: &str) -> Value {
    let path = format!("/v1/sessions/{}/{what}", player.session);
    player.backend.get(&path).await
}

fn span(start: u64, end: u64) -> Value {
    json!({"start_ms": start, "end_ms": end})
}

/// `tt9:1:1` has a recap, an intro, and credits two minutes before its end.
async fn stage_with_segments() -> (Stage, FakeSkips) {
    let fake = FakeSkips::start().await;
    fake.set(
        "/segments?imdb_id=tt9&season=1&episode=1",
        Answer::Json(
            json!({"recap": span(0, 30_000), "intro": span(60_000, 120_000),
            "outro": span(HOUR - 2 * MINUTE, HOUR)}),
        ),
    );
    let url = fake.url.clone();
    let stage = stage_with(move |core| {
        core.tuning.introdb = url.clone();
        core.tuning.anime_ids = url.clone();
    });
    (stage.await, fake)
}

#[tokio::test]
async fn parts_to_skip_follow_the_settings_and_the_viewer() {
    let (stage, _fake) = stage_with_segments().await;
    let mut player = stage.play("series", "tt9:1:1").await;
    let modes = async |player: &Player<'_>| -> Vec<String> {
        let list = session(player, "segments").await;
        let items = list.as_array().unwrap().iter();
        items
            .map(|s| {
                let word = |name: &str| s[name].as_str().unwrap().to_owned();
                format!("{} {}", word("kind"), word("skip"))
            })
            .collect()
    };
    assert_eq!(
        modes(&player).await,
        ["recap button", "intro button", "credits button"]
    );
    let change = json!({"playback.skip_intro": "automatic", "playback.skip_recap": "off"});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    assert_eq!(
        modes(&player).await,
        ["recap off", "intro automatic", "credits button"]
    );
    // The intro was skipped, and the viewer comes back to it on purpose.
    player.watch(0, MINUTE).await;
    player.watch(2 * MINUTE, 3 * MINUTE).await;
    player.watch(MINUTE, MINUTE + 1000).await;
    assert_eq!(modes(&player).await[1], "intro button");
}

#[tokio::test]
async fn the_chapters_of_the_file_win_over_the_services() {
    let (stage, _fake) = stage_with_segments().await;
    let mut player = stage.play("series", "tt9:1:1").await;
    let chapter = |start_ms, title: &str| Chapter {
        start_ms,
        title: title.to_owned(),
    };
    let chapters = [
        chapter(0, "Episode"),
        chapter(90_000, "Opening"),
        chapter(150_000, "Episode"),
        chapter(HOUR - 3 * MINUTE, "Credits"),
    ];
    let core = &stage.backend.core;
    core.set_chapters(&player.session, &chapters, HOUR);
    let list = session(&player, "segments").await;
    let list = list.as_array().unwrap().iter();
    let starts: Vec<_> = list
        .map(|part| part["start_ms"].as_u64().unwrap())
        .collect();
    assert_eq!(starts, [0, 90_000, HOUR - 3 * MINUTE], "the recap stays");
    player.watch(0, 10 * MINUTE).await;
    let next = session(&player, "next").await;
    assert_eq!(next["show_at_ms"], HOUR - 3 * MINUTE);
}

#[tokio::test]
async fn the_credits_decide_when_an_episode_is_over_and_when_the_next_one_is_offered() {
    let (stage, _fake) = stage_with_segments().await;
    let mut player = stage.play("series", "tt9:1:1").await;
    let next = session(&player, "next").await;
    assert_eq!(next["episode"]["video_id"], "tt9:1:2");
    assert_eq!(next["show_at_ms"], Value::Null, "no duration yet");
    let known = async || {
        let sql = "SELECT count(*) FROM viewings WHERE credits_ms IS NOT NULL";
        let count: i64 = sqlx::query_scalar(sql)
            .fetch_one(stage.backend.core.db.reader())
            .await
            .unwrap();
        count == 1
    };
    wait_until(known).await;
    // 93 % would be enough without the credits, which start at 96 %.
    let progress = player.watch(0, 56 * MINUTE).await;
    assert_eq!(progress["finished"], false);
    let next = session(&player, "next").await;
    assert_eq!(next["show_at_ms"], HOUR - 2 * MINUTE);
    assert_eq!(next["countdown_ms"], 10_000);
    let progress = player.watch(56 * MINUTE, 58 * MINUTE).await;
    assert_eq!(progress["finished"], true);

    let change = json!({"playback.next_episode": false});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let next = session(&player, "next").await;
    assert_eq!(next["countdown_ms"], Value::Null);
    assert_eq!(next["ask_still_watching"], false);
}

#[tokio::test]
async fn the_next_episode_starts_at_once() {
    let stage = stage().await;
    let mut player = stage.play("series", "tt9:1:3").await;
    player.watch(0, 40 * MINUTE).await;
    let second_season = "/stream/series/tt9%3A2%3A1.json";
    assert_eq!(stage.addon.asked(second_season), 0, "not too early");
    player.watch(40 * MINUTE, 51 * MINUTE).await;
    wait_until(async || session(&player, "next").await["ready"] == true).await;
    let next = session(&player, "next").await;
    assert_eq!(next["episode"]["video_id"], "tt9:2:1", "the next season");
    player.stop().await;

    // The addon is silent from now on, and the link found has expired: a new one is asked.
    stage.addon.set(second_season, Answer::Never);
    let start = Instant::now();
    let body = json!({"type": "series", "video_id": "tt9:2:1", "autoplay": true});
    let playback = stage.send(Method::POST, "/v1/play", body).await;
    assert_eq!(playback["reasons"], json!(["prepared"]));
    assert!(start.elapsed().as_millis() < 1500, "{:?}", start.elapsed());
}

#[tokio::test]
async fn looking_at_the_page_of_an_episode_gets_it_ready() {
    let stage = stage().await;
    let request = PlayRequest {
        title_id: Some("tt9".to_owned()),
        ..PlayRequest::new("series", "tt9:1:1")
    };
    let core = &stage.backend.core;
    // Asked twice at the same time, as an impatient mouse does: one search.
    let (first, second) = tokio::join!(core.get_ready(&request), core.get_ready(&request));
    first.and(second).unwrap();
    let streams = "/stream/series/tt9%3A1%3A1.json";
    assert_eq!(stage.addon.asked(streams), 1);

    stage.addon.set(streams, Answer::Never);
    let start = Instant::now();
    let body = json!({"type": "series", "video_id": "tt9:1:1", "title_id": "tt9"});
    let playback = stage.send(Method::POST, "/v1/play", body).await;
    assert_eq!(playback["reasons"], json!(["prepared"]));
    assert!(start.elapsed().as_millis() < 500, "{:?}", start.elapsed());
}

#[tokio::test]
async fn what_was_prepared_is_not_used_against_new_settings() {
    let stage = stage().await;
    let link = stage.videos.set("/v.mkv", File::Video { size: 9000 });
    let source =
        |name: &str| json!({"name": name, "url": link, "behaviorHints": {"filename": name}});
    let both =
        json!({"streams": [source("Show.S01E01.2160p.mkv"), source("Show.S01E01.1080p.mkv")]});
    stage
        .addon
        .set("/stream/series/tt9%3A1%3A1.json", Answer::Json(both));
    let request = PlayRequest::new("series", "tt9:1:1");
    stage.backend.core.get_ready(&request).await.unwrap();
    let change = json!({"playback.max_height": 1080});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let body = json!({"type": "series", "video_id": "tt9:1:1"});
    let playback = stage.send(Method::POST, "/v1/play", body).await;
    assert_eq!(playback["source"]["release"]["resolution"], 1080);
}

#[tokio::test]
async fn preparing_can_be_turned_off_and_a_dead_link_does_not_stop_the_next_episode() {
    let stage = stage().await;
    let change = json!({"playback.prepare_next": false});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let mut player = stage.play("series", "tt9:1:1").await;
    player.watch(0, 55 * MINUTE).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(session(&player, "next").await["ready"], false);
    player.stop().await;
    let change = json!({"playback.prepare_next": true});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let mut player = stage.play("series", "tt9:1:1").await;
    player.watch(0, 55 * MINUTE).await;
    wait_until(async || session(&player, "next").await["ready"] == true).await;
    player.stop().await;

    // What was prepared is gone: the other sources are compared as usual.
    stage.kill_video();
    let other = stage.other_video();
    stage.addon.set(
        "/stream/series/tt9%3A1%3A2.json",
        Answer::Json(json!({"streams": [{"name": "other", "url": other,
            "behaviorHints": {"filename": "Show.S01E02.720p.mkv"}}]})),
    );
    stage.forget_links().await;
    let body = json!({"type": "series", "video_id": "tt9:1:2"});
    let playback = stage.send(Method::POST, "/v1/play", body).await;
    assert_eq!(playback["source"]["name"], "other");
}

#[tokio::test]
async fn after_several_episodes_without_a_touch_somebody_is_asked() {
    let stage = stage().await;
    let change = json!({"playback.still_watching_after": 3});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let start = async |video: &str, autoplay: bool| {
        let body = json!({"type": "series", "video_id": video, "autoplay": autoplay});
        let playback = stage.send(Method::POST, "/v1/play", body).await;
        let mut player = Player::of(&stage.backend, playback);
        player.watch(0, 2 * MINUTE).await;
        player
    };
    let asked = async |player: &Player<'_>| {
        let next = session(player, "next").await;
        let ask = next["ask_still_watching"] == true;
        assert_eq!(next["countdown_ms"].is_null(), ask);
        ask
    };
    assert!(!asked(&start("tt9:1:1", false).await).await);
    assert!(!asked(&start("tt9:1:2", true).await).await);
    let mut third = start("tt9:1:3", true).await;
    assert!(asked(&third).await);
    third.touch().await;
    assert!(!asked(&third).await, "somebody is there");
    assert!(!asked(&start("tt9:2:1", true).await).await);
    assert!(asked(&start("tt9:2:2", true).await).await);
    assert!(!asked(&start("tt9:1:1", false).await).await);
}

#[tokio::test]
async fn nothing_comes_after_the_last_episode_or_a_movie() {
    let stage = stage().await;
    for (kind, video) in [
        ("movie", "tt1"),
        ("series", "tt9:2:3"),
        ("series", "tt9:0:1"),
    ] {
        let player = stage.play(kind, video).await;
        assert_eq!(
            session(&player, "next").await["episode"],
            Value::Null,
            "{video}"
        );
    }
    let (status, error) = stage
        .backend
        .call(Method::GET, "/v1/sessions/nobody/next", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["code"], "session_gone");
}

/// The series with two more episodes, out `days` from now.
fn with_new_episodes(days: [i64; 2]) -> Answer {
    let old =
        json!({"id": "tt9:1:1", "season": 1, "episode": 1, "title": "Old", "released": date(-90)});
    let new = days.iter().enumerate().map(|(n, days)| {
        json!({"id": format!("tt9:4:{}", n + 1), "season": 4, "episode": n + 1, "title": "New",
            "released": date(*days)})
    });
    let videos: Vec<_> = std::iter::once(old).chain(new).collect();
    Answer::Json(
        json!({"meta": {"id": "tt9", "type": "series", "name": "A series",
        "videos": videos}}),
    )
}

#[tokio::test]
async fn a_new_episode_is_announced_once_even_after_a_restart() {
    let stage = stage().await;
    stage
        .send(Method::PUT, "/v1/library/series/tt9", Value::Null)
        .await;
    let now = film_core::now_ms();
    // The user added the series a week ago.
    sqlx::query("UPDATE decisions SET listed_at = ?")
        .bind(now - 7 * 24 * HOUR as i64)
        .execute(stage.backend.core.db.writer())
        .await
        .unwrap();
    stage
        .addon
        .set("/meta/series/tt9.json", with_new_episodes([-2, -1]));
    let Stage { backend, .. } = &stage;
    backend.core.clear_cache().await.unwrap();
    let announced = async |backend: &common::Backend, now: i64| -> Vec<Value> {
        let mut events = backend.core.events.subscribe();
        backend.core.announce_releases(now).await.unwrap();
        let mut found = Vec::new();
        while let Ok(event) = events.try_recv() {
            let event = serde_json::to_value(event).unwrap();
            if event["type"] == "new_episodes" {
                found.push(event);
            }
        }
        found
    };
    let day = 24 * HOUR as i64;
    let expected = json!({"type": "new_episodes", "title_type": "series", "title_id": "tt9",
        "video_id": "tt9:4:1", "count": 2});
    assert_eq!(announced(backend, now).await, [expected]);
    assert!(announced(backend, now + 3 * day).await.is_empty());
    let Stage { backend, addon, .. } = stage;
    let backend = backend.restart().await;
    assert!(announced(&backend, now).await.is_empty());
    let _ = addon;
}

#[tokio::test]
async fn the_calendar_shows_the_followed_series() {
    let stage = stage().await;
    assert_eq!(stage.backend.get("/v1/calendar").await, json!([]));
    stage
        .send(Method::PUT, "/v1/library/series/tt9", Value::Null)
        .await;
    let calendar = stage.backend.get("/v1/calendar").await;
    let items = calendar.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["episode"]["video_id"], "tt9:3:1");
    assert_eq!(items[0]["title"]["name"], "A series");
    let opinion = json!({"value": "not_for_me"});
    stage
        .send(Method::PUT, "/v1/feedback/series/tt9", opinion)
        .await;
    assert_eq!(stage.backend.get("/v1/calendar").await, json!([]));
    let (status, _) = stage
        .backend
        .call(Method::GET, "/v1/calendar?from=5&to=1", Value::Null)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn interfaces_hear_what_changes() {
    let stage = stage().await;
    let listening = tokio::spawn(messages(stage.backend.request_get("/v1/events")));
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.finish("movie", "tt1").await;
    stage
        .send(Method::PUT, "/v1/library/movie/tt1", Value::Null)
        .await;
    let Stage { backend, .. } = stage;
    let _again = backend.restart().await;
    let heard: Vec<String> = listening
        .await
        .unwrap()
        .iter()
        .map(|(_, event)| event["type"].as_str().unwrap().to_owned())
        .collect();
    let count = |kind: &str| heard.iter().filter(|k| *k == kind).count();
    assert_eq!(count("library_changed"), 1, "{heard:?}");
    // Started, finished, left: not at each message.
    assert_eq!(count("watching_changed"), 3, "{heard:?}");
}
