#![allow(clippy::unwrap_used)]

mod common;

use std::time::Instant;

use common::fake::Answer;
use common::stage::{HOUR, MINUTE, Player, Stage, stage};
use film_core::watching::progress::{Beat, PlayerState};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// The same numbers at each run.
fn shuffle<T>(list: &mut [T]) {
    let mut seed: u64 = 42;
    for n in (1..list.len()).rev() {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        list.swap(n, (seed >> 33) as usize % (n + 1));
    }
}

#[tokio::test]
async fn a_thousand_messages_twice_and_in_disorder_give_the_same_result() {
    let stage = stage().await;
    let beat = |n: u32, position_ms: u64, state| Beat {
        n,
        at_ms: u64::from(n) * 5000,
        position_ms,
        duration_ms: 2 * HOUR,
        state,
        speed: 1.0,
        touched: false,
    };
    // Two hours, with pauses, a jump forward and a jump backward.
    let mut beats = Vec::new();
    let mut position = 0;
    for n in 1..=1000 {
        let state = match n {
            200..=230 => PlayerState::Paused,
            1000 => PlayerState::Stopped,
            _ => PlayerState::Playing,
        };
        match n {
            400 => position += 20 * MINUTE,
            700 => position -= 10 * MINUTE,
            201..=231 => {}
            _ => position += 5000,
        }
        beats.push(beat(n, position, state));
    }
    let core = &stage.backend.core;
    let in_order = stage.play("series", "tt9:1:1").await.session;
    let in_disorder = stage.play("series", "tt9:1:2").await.session;
    let mut expected = None;
    for beat in &beats {
        expected = Some(core.progress(&in_order, beat).await.unwrap());
    }
    let mut mixed: Vec<_> = beats.iter().chain(&beats).chain(&beats[300..500]).collect();
    shuffle(&mut mixed);
    for beat in mixed {
        core.progress(&in_disorder, beat).await.unwrap();
    }
    let again = core.progress(&in_disorder, &beats[10]).await.unwrap();
    assert_eq!(Some(again.clone()), expected);
    assert_eq!(again.position_ms, position);
    assert!(!again.finished);

    let state = stage.state("series", "tt9").await;
    let videos = state["videos"].as_array().unwrap();
    assert_eq!(videos.len(), 2);
    assert_eq!(videos[0]["resume_ms"], videos[1]["resume_ms"]);
}

#[tokio::test]
async fn watched_means_really_watched() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 2 * MINUTE).await;
    let jumped = player.watch(HOUR / 100 * 95, HOUR).await;
    assert_eq!(jumped["finished"], false, "jumped to the end");
    assert_eq!(jumped["watched_ms"], 5 * MINUTE);
    assert_eq!(
        stage.continued().await,
        Vec::<String>::new(),
        "in the credits"
    );
    player.stop().await;

    // The rest the next evening, from another playback.
    let mut player = stage.play("movie", "tt1").await;
    let half = player.watch(2 * MINUTE, 40 * MINUTE).await;
    assert_eq!(half["finished"], false);
    assert_eq!(half["watched_ms"], 43 * MINUTE);
    player.stop().await;
    let mut player = stage.play("movie", "tt1").await;
    let done = player.watch(35 * MINUTE, 55 * MINUTE).await;
    assert_eq!(done["finished"], true);
    // Going back to see a scene again takes nothing away.
    let back = player.watch(10 * MINUTE, 11 * MINUTE).await;
    assert_eq!(back["position_ms"], 11 * MINUTE);
    assert_eq!(back["finished"], true);
    assert!(back["watched_ms"].as_u64() >= done["watched_ms"].as_u64());
    player.stop().await;
    let state = stage.state("movie", "tt1").await;
    assert_eq!(state["videos"][0]["watched"], true);
    assert_eq!(state["videos"][0]["times"], 1);
    assert_eq!(state["action"]["kind"], "again");
    assert_eq!(stage.continued().await, Vec::<String>::new());

    // Watching it again starts from nothing.
    let mut player = stage.play("movie", "tt1").await;
    let again = player.watch(0, 10 * MINUTE).await;
    assert_eq!(again["finished"], false);
    assert_eq!(again["watched_ms"], 10 * MINUTE);
    assert_eq!(stage.continued().await, ["resume tt1 595"]);
}

#[tokio::test]
async fn a_video_starts_again_where_it_was_left() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    assert_eq!(player.playback["resume"], Value::Null);
    player.watch(0, 20 * MINUTE).await;
    let first = player.session.clone();
    player.stop().await;

    // At once: not the answer kept for a double click, whose playback is over.
    let player = stage.play("movie", "tt1").await;
    assert_ne!(player.session, first);
    let resume = json!({"position_ms": 20 * MINUTE - 5000, "ask": false});
    assert_eq!(player.playback["resume"], resume);
    player.stop().await;
    for (setting, expected) in [("ask", json!(true)), ("never", Value::Null)] {
        let change = json!({"playback.resume": setting});
        stage.send(Method::PATCH, "/v1/settings", change).await;
        let player = stage.play("movie", "tt1").await;
        assert_eq!(player.playback["resume"]["ask"], expected);
        player.stop().await;
    }

    let gone = json!({"n": 1, "at_ms": 0, "position_ms": 0, "state": "playing"});
    let path = "/v1/sessions/unknown/progress";
    let (status, error) = stage.backend.call(Method::POST, path, gone.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["code"], "session_gone");
    for (name, value) in [
        ("n", json!(0)),
        ("position_ms", json!(1u64 << 50)),
        ("speed", json!(-1)),
    ] {
        let mut wrong = gone.clone();
        wrong[name] = value;
        let path = format!("/v1/sessions/{first}/progress");
        let (status, _) = stage.backend.call(Method::POST, &path, wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
}

#[tokio::test]
async fn a_series_goes_on_and_appears_once() {
    let stage = stage().await;
    let state = stage.state("series", "tt9").await;
    assert_eq!(state["action"]["kind"], "start");
    assert_eq!(state["action"]["video_id"], "tt9:1:1");

    stage.finish("series", "tt9:1:1").await;
    assert_eq!(stage.continued().await, ["next tt9:1:2"]);
    let mut player = stage.play("series", "tt9:1:2").await;
    player.watch(0, 10 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt9:1:2 595"]);
    let list = stage.backend.get("/v1/continue").await;
    assert_eq!(list[0]["playing"], true);
    assert_eq!(list[0]["title"]["name"], "A series");
    assert_eq!(list[0]["action"]["name"], "Episode 1.2");
    player.stop().await;
    let list = stage.backend.get("/v1/continue").await;
    assert_eq!(list[0]["playing"], false);

    // A whole season at once, and the next one follows.
    let season = json!({"season": 1});
    let state = stage
        .send(Method::PUT, "/v1/watched/series/tt9", season)
        .await;
    assert_eq!(state["action"]["video_id"], "tt9:2:1");
    assert_eq!(stage.continued().await, ["next tt9:2:1"]);
    // The last episode out: nothing to continue, whatever the next season promises.
    stage
        .send(Method::PUT, "/v1/watched/series/tt9", json!({}))
        .await;
    assert_eq!(stage.continued().await, Vec::<String>::new());
    let state = stage.state("series", "tt9").await;
    assert_eq!(state["action"]["kind"], "again");
    let videos = state["videos"].as_array().unwrap();
    assert_eq!(videos.len(), 6, "neither the special nor the one not out");
    assert!(videos.iter().all(|v| v["times"] == 1), "{videos:?}");

    // Watching it again goes on from there.
    stage.finish("series", "tt9:1:1").await;
    assert_eq!(stage.continued().await, ["next tt9:1:2"]);
    let path = "/v1/watched/series/tt9?season=2";
    let state = stage.send(Method::DELETE, path, Value::Null).await;
    assert_eq!(state["videos"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_season_marked_by_mistake_is_as_it_was_before() {
    let stage = stage().await;
    stage.finish("series", "tt9:1:1").await;
    let mut player = stage.play("series", "tt9:1:2").await;
    player.watch(0, 10 * MINUTE).await;
    player.stop().await;
    let before = stage.state("series", "tt9").await;
    let season = json!({"season": 1});
    stage
        .send(Method::PUT, "/v1/watched/series/tt9", season)
        .await;
    assert_ne!(
        stage.state("series", "tt9").await["videos"],
        before["videos"]
    );
    let path = "/v1/watched/series/tt9?season=1";
    let after = stage.send(Method::DELETE, path, Value::Null).await;
    assert_eq!(after["videos"], before["videos"]);
    assert_eq!(stage.continued().await, ["resume tt9:1:2 595"]);
    // Nothing is marked any more: now it forgets them.
    let after = stage.send(Method::DELETE, path, Value::Null).await;
    assert_eq!(after["videos"], json!([]));
}

#[tokio::test]
async fn leaving_continue_the_history_or_the_suggestions() {
    let stage = stage().await;
    stage.finish("series", "tt9:1:1").await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt1 595", "next tt9:1:2"]);

    stage
        .send(Method::DELETE, "/v1/continue/series/tt9", Value::Null)
        .await;
    assert_eq!(stage.continued().await, ["resume tt1 595"]);
    stage.finish("series", "tt9:1:2").await;
    assert_eq!(stage.continued().await, ["next tt9:1:3", "resume tt1 595"]);

    // The player still shows the movie: its playback starts again from nothing.
    stage
        .send(Method::DELETE, "/v1/history/movie/tt1", Value::Null)
        .await;
    assert_eq!(stage.continued().await, ["next tt9:1:3"]);
    let progress = player.watch(10 * MINUTE, 12 * MINUTE).await;
    assert_eq!(progress["watched_ms"], 2 * MINUTE);
    assert_eq!(stage.continued().await, ["resume tt1 715", "next tt9:1:3"]);
    player.stop().await;

    let opinion = json!({"value": "not_for_me"});
    stage
        .send(Method::PUT, "/v1/feedback/series/tt9", opinion)
        .await;
    assert_eq!(stage.continued().await, ["resume tt1 715"]);
    assert_eq!(stage.state("series", "tt9").await["feedback"], "not_for_me");
    stage
        .send(Method::DELETE, "/v1/feedback/series/tt9", Value::Null)
        .await;
    assert_eq!(stage.continued().await.len(), 2);

    stage.send(Method::DELETE, "/v1/history", Value::Null).await;
    assert_eq!(stage.continued().await, Vec::<String>::new());
    let history = stage.backend.get("/v1/history").await;
    assert_eq!(history, json!({"items": [], "next_cursor": null}));
}

#[tokio::test]
async fn the_history_is_read_page_by_page_in_the_order_of_what_was_done() {
    let stage = stage().await;
    for video in ["tt9:1:1", "tt9:1:2", "tt9:1:3"] {
        let which = json!({"video_id": video});
        stage
            .send(Method::PUT, "/v1/watched/series/tt9", which)
            .await;
    }
    // The clock of the computer was a year ahead for a while.
    sqlx::query("UPDATE viewings SET updated_at = updated_at + 31536000000 WHERE video_id = ?")
        .bind("tt9:1:1")
        .execute(stage.backend.core.db.writer())
        .await
        .unwrap();
    let page = stage.backend.get("/v1/history?limit=2").await;
    let ids = |page: &Value| -> Vec<String> {
        let items = page["items"].as_array().unwrap().iter();
        items
            .map(|i| i["video_id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&page), ["tt9:1:3", "tt9:1:2"]);
    assert_eq!(page["items"][0]["by_hand"], true);
    // Something new in the meantime does not shift the next page.
    stage.finish("movie", "tt1").await;
    let cursor = page["next_cursor"].as_str().unwrap();
    let rest = stage
        .backend
        .get(&format!("/v1/history?limit=2&cursor={cursor}"))
        .await;
    assert_eq!(ids(&rest), ["tt9:1:1"]);
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(stage.continued().await, ["next tt9:2:1"]);
}

#[tokio::test]
async fn two_devices_at_once_the_last_news_wins() {
    let stage = stage().await;
    let mut living_room = stage.play("movie", "tt1").await;
    living_room.watch(0, 10 * MINUTE).await;
    // More than five seconds later, or it would be a double click.
    let body = json!({"type": "movie", "video_id": "tt1", "device": {"max_height": 1080}});
    let phone = stage.send(Method::POST, "/v1/play", body).await;
    let mut phone = Player::of(&stage.backend, phone);
    phone.watch(30 * MINUTE, 31 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt1 1855"]);
    living_room.watch(10 * MINUTE, 11 * MINUTE).await;
    assert_eq!(stage.continued().await, ["resume tt1 655"]);
}

#[tokio::test]
async fn my_list_is_kept_and_shown_without_internet() {
    let stage = stage().await;
    for title in ["series/tt9", "movie/tt1", "series/tt9"] {
        let path = format!("/v1/library/{title}");
        stage.send(Method::PUT, &path, Value::Null).await;
    }
    stage.finish("movie", "tt1").await;
    let path = "/v1/library/movie/tt404";
    let (status, _) = stage.backend.call(Method::GET, path, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    stage
        .send(Method::GET, "/v1/library/movie/tt1", Value::Null)
        .await;
    let Stage { backend, addon, .. } = stage;
    // Titles are saved behind the answers.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let backend = backend.restart().await;
    addon.set("/meta/movie/tt1.json", Answer::Status(500));
    addon.set("/meta/series/tt9.json", Answer::Status(500));
    backend.core.clear_cache().await.unwrap();
    let list = backend.get("/v1/library").await;
    let names: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let name = item["title"]["name"].as_str().unwrap();
            (name, item["watched"] == true, item["started"] == true)
        })
        .collect();
    assert_eq!(
        names,
        [("A movie", true, false), ("A series", false, false)]
    );
    let movies = backend.get("/v1/library?type=movie").await;
    assert_eq!(movies["items"].as_array().unwrap().len(), 1);
    backend
        .call(Method::DELETE, "/v1/library/movie/tt1", Value::Null)
        .await;
    assert_eq!(
        backend.get("/v1/library").await["items"][0]["title"]["id"],
        "tt9"
    );
}

#[tokio::test]
async fn a_lesser_picture_of_last_time_still_plays_when_no_addon_answers() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    player.stop().await;
    let backend = stage
        .backend
        .restart_with(|core| core.tuning.min_video = 1000)
        .await;
    stage.addon.set("/stream/movie/tt1.json", Answer::Never);
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["source"]["release"]["resolution"], 1080);
}

#[tokio::test]
async fn the_source_of_last_time_plays_at_once() {
    let stage = stage().await;
    // Else a better picture than this one would be looked for first.
    let change = json!({"playback.pick_first": "language"});
    stage.send(Method::PATCH, "/v1/settings", change).await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 10 * MINUTE).await;
    player.stop().await;
    let Stage {
        backend,
        addon,
        videos: _videos,
        ..
    } = stage;
    let backend = backend
        .restart_with(|core| core.tuning.min_video = 1000)
        .await;
    // The addon does not answer today.
    addon.set("/stream/movie/tt1.json", Answer::Never);
    let start = Instant::now();
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["reasons"], json!(["same_as_last_time"]));
    assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
    let session = playback["session_id"].as_str().unwrap();
    let path = format!("/v1/sessions/{session}/stop");
    backend.call(Method::POST, &path, json!({})).await;

    // Its addon is gone: its sources too.
    let addons = backend.get("/v1/addons").await;
    let path = format!("/v1/addons/{}", addons[0]["id"].as_str().unwrap());
    let off = json!({"enabled": false});
    backend.call(Method::PATCH, &path, off).await;
    let (status, _) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sound_and_subtitles_are_kept_for_the_whole_series() {
    let stage = stage().await;
    let player = stage.play("series", "tt9:1:1").await;
    assert_eq!(player.playback["tracks"]["subtitles"], "fr", "the settings");
    assert_eq!(player.playback["voices"], json!(["en"]), "the settings");
    let tracks = json!({"audio": "fr", "subtitles": "off", "audio_delay_ms": null,
        "subtitles_delay_ms": -500});
    let path = format!("/v1/sessions/{}/tracks", player.session);
    stage.send(Method::PUT, &path, tracks.clone()).await;
    player.stop().await;
    let next = stage.play("series", "tt9:1:2").await;
    assert_eq!(next.playback["tracks"], tracks);
    assert_eq!(next.playback["voices"], json!(["fr", "en"]));
    let movie = stage.play("movie", "tt1").await;
    assert_eq!(movie.playback["tracks"]["audio"], Value::Null);
    movie.stop().await;
    for mode in ["off", "foreign_parts"] {
        let change = json!({"subtitles.show": mode});
        stage.send(Method::PATCH, "/v1/settings", change).await;
        let movie = stage.play("movie", "tt1").await;
        assert_eq!(movie.playback["tracks"]["subtitles"], mode);
        movie.stop().await;
    }
}

#[tokio::test]
async fn old_messages_are_cleaned_and_their_result_stays() {
    let stage = stage().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 50 * MINUTE).await;
    let unused = stage.play("series", "tt9:1:1").await.session;
    let core = &stage.backend.core;
    core.clean_viewings(film_core::now_ms() + 48 * HOUR as i64)
        .await
        .unwrap();
    let count = |sql: &'static str| {
        let query = sqlx::query_scalar::<_, i64>(sql);
        async move { query.fetch_one(core.db.reader()).await.unwrap() }
    };
    assert_eq!(count("SELECT count(*) FROM beats").await, 0);
    assert_eq!(count("SELECT count(*) FROM viewings").await, 1, "{unused}");
    // The computer woke up two days later, on the same movie.
    let progress = player.watch(50 * MINUTE, 56 * MINUTE).await;
    assert_eq!(progress["watched_ms"], 56 * MINUTE);
    assert_eq!(progress["finished"], true);
    // An old message lost on the way changes nothing.
    player.n = 5;
    let late = player.say(0, "playing").await;
    assert_eq!(late["position_ms"], 56 * MINUTE);
}
