#![allow(clippy::unwrap_used)]

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::stage::{HOUR, MINUTE, Stage, date, stage_with};
use common::stremio::{AUTH_KEY, EMAIL, FakeStremio, PASSWORD};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use stremio_watched_bitfield::{WatchedBitField, WatchedField};

/// The videos of `tt9` as Stremio orders them: the special first.
const EPISODES: [&str; 8] = [
    "tt9:0:1", "tt9:1:1", "tt9:1:2", "tt9:1:3", "tt9:2:1", "tt9:2:2", "tt9:2:3", "tt9:3:1",
];

async fn start() -> (Stage, FakeStremio) {
    let stremio = FakeStremio::start().await;
    let address = stremio.url.clone();
    let stage = stage_with(|core| core.tuning.stremio = address.clone()).await;
    (stage, stremio)
}

fn item(id: &str, kind: &str, days: i64, state: Value) -> Value {
    let mut full = json!({"lastWatched": date(days), "timeWatched": 0, "timeOffset": 0,
        "overallTimeWatched": 0, "timesWatched": 0, "flaggedWatched": 0, "duration": 0,
        "video_id": "", "watched": ""});
    for (name, value) in state.as_object().unwrap() {
        full[name] = value.clone();
    }
    json!({"_id": id, "type": kind, "name": id, "removed": false, "temp": false,
        "_ctime": date(days - 1), "_mtime": date(days), "state": full})
}

fn finished(id: &str, days: i64) -> Value {
    item(id, "movie", days, json!({"timesWatched": 1}))
}

fn left(id: &str, days: i64, minutes: u64) -> Value {
    let state = json!({"timeOffset": minutes * MINUTE, "duration": HOUR, "video_id": id});
    item(id, "movie", days, state)
}

fn bits(watched: &[&str]) -> String {
    let ids = EPISODES.map(str::to_owned).to_vec();
    let flags = EPISODES.map(|id| watched.contains(&id)).to_vec();
    WatchedField::from(WatchedBitField::construct_from_array(flags, ids)).to_string()
}

/// The series `tt9`, where `pointer` is the episode Stremio points at.
fn series(days: i64, watched: &[&str], pointer: &str, offset_ms: u64) -> Value {
    let state = json!({"watched": bits(watched), "video_id": pointer,
        "timeOffset": offset_ms, "duration": HOUR});
    item("tt9", "series", days, state)
}

async fn import(stage: &Stage) -> Value {
    let body = json!({"email": EMAIL, "password": PASSWORD});
    stage.send(Method::POST, "/v1/import/stremio", body).await
}

fn counts(done: &Value) -> [u64; 3] {
    ["watched", "in_progress", "listed"].map(|name| done[name].as_u64().unwrap())
}

/// The history and the decisions, as a backup holds them.
async fn history(backend: &Backend) -> Value {
    let (status, file) = backend.call(Method::POST, "/v1/backup", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let content = &file["content"];
    json!([
        content["viewings"],
        content["decisions"],
        content["last_rank"]
    ])
}

#[tokio::test]
async fn movies_come_with_what_was_watched_left_and_listed() {
    let (stage, stremio) = start().await;
    let mut removed = finished("tt4", -4);
    removed["removed"] = json!(true);
    let mut peeked = item("tt5", "movie", -5, json!({}));
    peeked["temp"] = json!(true);
    stremio.set_items(vec![
        finished("tt1", -3),
        left("tt2", -2, 20),
        item("tt3", "movie", -1, json!({"flaggedWatched": 1})),
        removed,
        peeked,
        item("tt6", "other", -1, json!({"timesWatched": 1})),
        // One malformed item does not stop the others.
        json!({"_id": "tt7", "type": "movie"}),
        json!("nonsense"),
    ]);
    let done = import(&stage).await;
    assert_eq!(counts(&done), [3, 1, 3], "{done}");
    assert_eq!(done["unknown_series"], 0);
    assert_eq!(stremio.logouts(), 1);

    assert_eq!(stage.continued().await, ["resume tt2 1195"]);
    let movie = stage.state("movie", "tt1").await;
    assert_eq!(movie["videos"][0]["watched"], true, "{movie}");
    assert_eq!(movie["action"]["kind"], "again");
    assert_eq!(movie["in_library"], true);
    let library = stage.backend.get("/v1/library").await;
    let listed: Vec<_> = library["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["title"]["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, ["tt3", "tt2", "tt1"], "last added first");
    let copies = std::fs::read_dir(stage.backend.dir.path().join("backups")).unwrap();
    assert!(copies.count() >= 1, "a safety copy");
}

#[tokio::test]
async fn a_series_goes_on_where_it_was() {
    let (stage, stremio) = start().await;
    stremio.set_items(vec![series(
        -2,
        &["tt9:1:1", "tt9:1:2"],
        "tt9:1:3",
        10 * MINUTE,
    )]);
    assert_eq!(counts(&import(&stage).await), [2, 1, 1]);
    assert_eq!(stage.continued().await, ["resume tt9:1:3 595"]);
    let state = stage.state("series", "tt9").await;
    let videos: Vec<_> = state["videos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["video_id"].as_str().unwrap(), v["watched"] == true))
        .collect();
    assert_eq!(
        videos,
        [("tt9:1:1", true), ("tt9:1:2", true), ("tt9:1:3", false)]
    );
    assert_eq!(state["videos"][2]["season"], 1);

    // Nothing left in the middle: Stremio writes 1 for "this one next", our rules find it.
    let (stage, stremio) = start().await;
    stremio.set_items(vec![series(-2, &["tt9:1:1", "tt9:1:2"], "tt9:1:3", 1)]);
    assert_eq!(counts(&import(&stage).await), [2, 0, 1]);
    assert_eq!(stage.continued().await, ["next tt9:1:3"]);
}

#[tokio::test]
async fn the_special_comes_before_the_first_season_in_what_stremio_keeps() {
    let (stage, stremio) = start().await;
    stremio.set_items(vec![series(-2, &["tt9:0:1", "tt9:2:1"], "tt9:2:2", 1)]);
    assert_eq!(counts(&import(&stage).await), [2, 0, 1]);
    let history = stage.backend.get("/v1/history").await;
    let videos: Vec<_> = history["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["video_id"].as_str().unwrap())
        .collect();
    assert_eq!(videos, ["tt9:2:1", "tt9:0:1"], "the last episode is latest");
    let times = |n: usize| history["items"][n]["at"].as_i64().unwrap();
    assert_eq!(times(0) - times(1), 1000);
    assert_eq!(stage.continued().await, ["next tt9:2:2"]);
}

#[tokio::test]
async fn importing_again_only_adds_what_is_new() {
    let (stage, stremio) = start().await;
    let items = vec![
        finished("tt1", -3),
        series(-2, &["tt9:1:1"], "tt9:1:2", 10 * MINUTE),
    ];
    stremio.set_items(items.clone());
    assert_eq!(counts(&import(&stage).await), [2, 1, 2]);
    let before = history(&stage.backend).await;
    assert_eq!(counts(&import(&stage).await), [0, 0, 0]);
    assert_eq!(history(&stage.backend).await, before);

    stremio.set_items(vec![
        items[0].clone(),
        series(-1, &["tt9:1:1"], "tt9:1:2", 20 * MINUTE),
    ]);
    assert_eq!(counts(&import(&stage).await), [0, 1, 0]);
    assert_eq!(stage.continued().await, ["resume tt9:1:2 1195"]);
}

#[tokio::test]
async fn what_was_done_here_keeps_its_order_and_is_merged_by_date() {
    let (stage, stremio) = start().await;
    let mut player = stage.play("series", "tt9:1:1").await;
    player.watch(0, 10 * MINUTE).await;
    player.stop().await;
    let writer = stage.backend.core.db.writer();
    let three_days = film_core::now_ms() - 3 * 24 * 60 * 60 * 1000;
    sqlx::query("UPDATE viewings SET updated_at = ?")
        .bind(three_days)
        .execute(writer)
        .await
        .unwrap();
    stremio.set_items(vec![left("tt2", -5, 20), left("tt3", -1, 30)]);
    import(&stage).await;
    assert_eq!(
        stage.continued().await,
        ["resume tt3 1795", "resume tt9:1:1 595", "resume tt2 1195"]
    );

    // Watched here after all the dates of Stremio: it stays first, however often one imports.
    let mut player = stage.play("series", "tt9:1:1").await;
    player.watch(10 * MINUTE, 12 * MINUTE).await;
    player.stop().await;
    stremio.set_items(vec![left("tt4", -2, 40)]);
    import(&stage).await;
    assert_eq!(stage.continued().await[0], "resume tt9:1:1 715");
    let history = stage.backend.get("/v1/history").await;
    let videos: Vec<_> = history["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["video_id"].as_str().unwrap())
        .collect();
    assert_eq!(videos, ["tt9:1:1", "tt3", "tt4", "tt9:1:1", "tt2"]);
}

#[tokio::test]
async fn what_the_user_refused_or_removed_here_does_not_come_back() {
    let (stage, stremio) = start().await;
    let refused = json!({"value": "not_for_me"});
    stage
        .send(Method::PUT, "/v1/feedback/movie/tt1", refused)
        .await;
    stage
        .send(Method::DELETE, "/v1/history/movie/tt2", Value::Null)
        .await;
    stremio.set_items(vec![left("tt1", -2, 20), left("tt2", -1, 20)]);
    assert_eq!(counts(&import(&stage).await)[2], 0);
    let state = stage.state("movie", "tt1").await;
    assert_eq!(state["feedback"], "not_for_me");
    assert_eq!(state["in_library"], false);
    assert_eq!(stage.state("movie", "tt2").await["in_library"], false);
    assert_eq!(stage.continued().await, Vec::<String>::new());
    let history = stage.backend.get("/v1/history").await;
    assert_eq!(history["items"].as_array().unwrap().len(), 1, "{history}");
}

#[tokio::test]
async fn addons_come_in_their_order_and_the_dead_one_is_named() {
    let (stage, stremio) = start().await;
    let first = FakeAddon::start_on("127.0.0.2", manifest("first")).await;
    let second = FakeAddon::start_on("127.0.0.2", manifest("second")).await;
    // Only this one knows the series, and it is not installed yet.
    let meta = json!({"meta": {"id": "tt20", "type": "series", "name": "Another",
        "videos": [{"id": "tt20:1:1", "season": 1, "episode": 1, "title": "One"}]}});
    second.set("/meta/series/tt20.json", Answer::Json(meta));
    stremio.set_addons(&[
        (&first.link, "first"),
        ("http://127.0.0.1:11470/local-addon/manifest.json", "Local"),
        ("http://localhost:11470/manifest.json", "Local too"),
        ("http://127.0.0.2:9/manifest.json", "Dead"),
        (&second.link, "second"),
    ]);
    let watched = json!({"watched": "tt20:1:1:1:eJxjBAAAAgAC", "video_id": "tt20:1:1"});
    stremio.set_items(vec![
        item("tt20", "series", -1, watched.clone()),
        item("tt30", "series", -1, watched),
    ]);
    let done = import(&stage).await;
    assert_eq!(done["addons"], 2, "{done}");
    assert_eq!(done["addons_refused"], json!(["Dead"]));
    assert_eq!(done["unknown_series"], 1, "{done}");
    assert_eq!(counts(&done)[0], 1);
    let addons = stage.backend.get("/v1/addons").await;
    let names: Vec<_> = addons
        .as_array()
        .unwrap()
        .iter()
        .map(|addon| addon["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Addon one", "Addon first", "Addon second"]);
    assert_eq!(import(&stage).await["addons"], 0, "already there");

    let body = json!({"auth_key": AUTH_KEY, "addons": false});
    let (stage, stremio) = start().await;
    stremio.set_addons(&[(&first.link, "first")]);
    let done = stage.send(Method::POST, "/v1/import/stremio", body).await;
    assert_eq!(done["addons"], 0);
    assert_eq!(stremio.logouts(), 0, "not our session");
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_failed_import_writes_nothing_and_the_account_is_kept_nowhere() {
    let logs = Sink::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter("warn,film_core=trace,film_server=trace,stremio_core=trace")
        .with_writer(move || writer.clone())
        .init();
    let (stage, stremio) = start().await;
    stremio.set_items(vec![finished("tt1", -1)]);
    let before = history(&stage.backend).await;
    let mut answers = String::new();
    let mut fail = async |body: Value, status: StatusCode, code: &str| {
        let path = "/v1/import/stremio";
        let (got, answer) = stage.backend.call(Method::POST, path, body).await;
        assert_eq!(
            (got, answer["code"].as_str()),
            (status, Some(code)),
            "{answer}"
        );
        answers.push_str(&answer.to_string());
    };
    let refused = StatusCode::UNPROCESSABLE_ENTITY;
    let wrong = json!({"email": EMAIL, "password": format!("{PASSWORD}x")});
    fail(wrong, refused, "account_key_invalid").await;
    let stale = json!({"auth_key": format!("{AUTH_KEY}x")});
    fail(stale, refused, "account_key_invalid").await;
    let both = json!({"email": EMAIL, "password": PASSWORD, "auth_key": AUTH_KEY});
    fail(both, StatusCode::BAD_REQUEST, "invalid_request").await;
    stremio.go_down();
    let right = json!({"email": EMAIL, "password": PASSWORD});
    fail(right, StatusCode::BAD_GATEWAY, "upstream_error").await;
    assert_eq!(stremio.logouts(), 1, "logged out even so");
    assert_eq!(history(&stage.backend).await, before);

    // And a successful one.
    let (other, stremio) = start().await;
    stremio.set_items(vec![finished("tt1", -1)]);
    answers.push_str(&import(&other).await.to_string());

    let logs = logs.0.lock().unwrap().clone();
    assert!(logs.len() > 500, "the logs were captured");
    let mut places = vec![("logs", logs), ("answers", answers.into_bytes())];
    for backend in [&stage.backend, &other.backend] {
        backend
            .core
            .db
            .backup_now(film_core::now_ms())
            .await
            .unwrap();
        let mut folders = vec![backend.dir.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if !path.to_string_lossy().ends_with("-shm") {
                    places.push(("data folder", std::fs::read(&path).unwrap()));
                }
            }
        }
    }
    for secret in [EMAIL, PASSWORD, AUTH_KEY] {
        for (place, bytes) in &places {
            let found = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "a secret is in the {place}");
        }
    }
}

/// As `java.util.Properties.store` writes it.
fn properties(key: &str, value: &str) -> Vec<u8> {
    let mut text = format!("#Nuvio desktop preferences\r\n#Mon Jan 01 2024\r\n{key}=");
    for c in value.chars() {
        match c {
            '\\' | ':' | '=' | '#' | '!' => text.extend(['\\', c]),
            ' '..='~' => text.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    text += &format!("\\u{unit:04X}");
                }
            }
        }
    }
    text += "\r\n";
    text.into_bytes()
}

#[tokio::test]
async fn the_data_of_nuvio_is_read() {
    let (stage, _) = start().await;
    let folder = tempfile::tempdir().unwrap();
    let body = json!({"folder": folder.path().join("nothing")});
    for body in [body, json!({"folder": folder.path()})] {
        let (status, error) = stage
            .backend
            .call(Method::POST, "/v1/import/nuvio", body)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    }

    let day = |ago: i64| film_core::now_ms() - ago * 24 * 60 * 60 * 1000;
    let entry = |kind: &str, id: &str, video: &str, position: u64, at: i64| {
        json!({"contentType": kind, "parentMetaType": kind, "parentMetaId": id, "videoId": video,
            "title": "Été à Zürich 🎬: a=b", "lastPositionMs": position, "durationMs": HOUR,
            "lastUpdatedEpochMs": at, "unknownField": {"x": 1}})
    };
    let mut credits = entry("movie", "tt3", "tt3", 40 * MINUTE, day(3));
    credits["completionFraction"] = json!(0.6);
    let mut clip = entry("movie", "tt8", "tt8", 50_000, day(1));
    clip["durationMs"] = json!(60_000);
    let progress = json!({"entries": [
        entry("movie", "tt1", "tt1", 55 * MINUTE, day(5)),
        entry("movie", "tt2", "tt2", 20 * MINUTE, day(2)),
        credits,
        clip,
        {"broken": true},
    ], "deltaCursorEventId": 0});
    let watched = json!({"items": [
        {"id": "tt9", "type": "tv", "name": "é", "season": 1, "episode": 1,
         "markedAtEpochMs": day(4)},
        {"id": "tt9", "type": "series", "name": "é", "season": 1, "episode": 2,
         "videoId": "tt9:1:2", "markedAtEpochMs": day(1)},
    ]});
    let library = json!({"items": [
        {"id": "tt4", "type": "movie", "name": "é", "savedAtEpochMs": day(1)},
    ]});
    let addon = FakeAddon::start_on("127.0.0.2", manifest("nuvio")).await;
    let dead = "http://127.0.0.2:9/SECRETKEY/manifest.json";
    let links = json!([addon.link, dead]);
    for (file, key, value) in [
        ("nuvio_watch_progress", "watch_progress_1", &progress),
        ("nuvio_watched", "watched_1", &watched),
        ("nuvio_library", "library_1", &library),
        ("nuvio_addons", "installed_addon_urls_1", &links),
    ] {
        let path = folder.path().join(format!("{file}.properties"));
        std::fs::write(path, properties(key, &value.to_string())).unwrap();
    }
    let body = json!({"folder": folder.path()});
    let done = stage
        .send(Method::POST, "/v1/import/nuvio", body.clone())
        .await;
    assert_eq!(counts(&done), [4, 1, 1], "{done}");
    assert_eq!(done["addons"], 1);
    assert_eq!(done["addons_refused"], json!(["127.0.0.2"]));
    assert_eq!(stage.continued().await, ["next tt9:1:3", "resume tt2 1195"]);
    assert_eq!(stage.state("movie", "tt4").await["in_library"], true);
    let again = stage
        .send(Method::POST, "/v1/import/nuvio", body.clone())
        .await;
    assert_eq!(counts(&again), [0, 0, 0]);

    // Another profile has nothing there.
    let other = json!({"folder": folder.path(), "profile": 2});
    let done = stage.send(Method::POST, "/v1/import/nuvio", other).await;
    assert_eq!(counts(&done), [0, 0, 0]);

    // A damaged file is an empty one.
    let path = folder.path().join("nuvio_watched.properties");
    std::fs::write(path, b"\x00\xff\\uZZZZ watched_1={broken").unwrap();
    let (fresh, _) = start().await;
    let done = fresh.send(Method::POST, "/v1/import/nuvio", body).await;
    assert_eq!(counts(&done), [2, 1, 1], "{done}");
}
