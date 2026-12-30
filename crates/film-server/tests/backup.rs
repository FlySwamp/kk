#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::Backend;
use common::fake::Answer;
use common::stage::{MINUTE, Stage, stage_with};
use common::torbox::{FakeTorbox, KEY};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const POSTER: &str = "https://img.example/POSTERKEY.jpg";

/// A backend where the user did a bit of everything.
async fn filled() -> Stage {
    let torbox = FakeTorbox::start().await;
    let address = torbox.url.clone();
    let stage = stage_with(|core| core.tuning.torbox = address.clone()).await;
    let video = stage
        .videos
        .set("/more.mkv", common::video::File::Video { size: 9000 });
    for id in ["tt1", "tt2", "tt3"] {
        let meta = json!({"meta": {"id": id, "type": "movie", "name": format!("Movie {id}"),
            "poster": POSTER, "imdbRating": "7.3", "genres": ["Drama"]}});
        stage
            .addon
            .set(&format!("/meta/movie/{id}.json"), Answer::Json(meta));
    }
    for id in ["tt2", "tt3"] {
        let streams = json!({"streams": [{"name": "s", "url": video,
            "behaviorHints": {"filename": "Movie.2024.1080p.mkv"}}]});
        stage
            .addon
            .set(&format!("/stream/movie/{id}.json"), Answer::Json(streams));
    }
    let account = json!({ "key": KEY });
    stage
        .send(Method::PUT, "/v1/accounts/torbox", account)
        .await;

    let settings = json!({"playback.hdr": false, "playback.audio_languages": ["fr-FR", "en"]});
    stage.send(Method::PATCH, "/v1/settings", settings).await;
    let theme = json!({"accent": "#f00", "scale": 1.100000000000001});
    stage
        .send(Method::PUT, "/v1/client-state/pc/theme", theme)
        .await;

    stage.finish("series", "tt9:1:1").await;
    let mut player = stage.play("series", "tt9:1:2").await;
    player.watch(0, 10 * MINUTE).await;
    player.stop().await;
    let mut player = stage.play("movie", "tt1").await;
    player.watch(0, 20 * MINUTE).await;
    let path = format!("/v1/sessions/{}/tracks", player.session);
    let tracks = json!({"audio": "fr", "subtitles": "off"});
    stage.send(Method::PUT, &path, tracks).await;
    player.stop().await;
    let mut player = stage.play("movie", "tt2").await;
    player.watch(0, 20 * MINUTE).await;
    player.stop().await;
    stage.finish("movie", "tt3").await;

    for path in ["/v1/library/series/tt9", "/v1/library/movie/tt1"] {
        stage.send(Method::PUT, path, Value::Null).await;
    }
    let like = json!({"value": "like"});
    stage
        .send(Method::PUT, "/v1/feedback/series/tt9", like)
        .await;
    stage
        .send(Method::DELETE, "/v1/continue/movie/tt2", Value::Null)
        .await;
    stage
        .send(Method::DELETE, "/v1/history/movie/tt3", Value::Null)
        .await;
    for sql in [
        "INSERT INTO home_rows (id, position, hidden, name) VALUES ('row', 2, 1, 'Mine')",
        "INSERT INTO announced (type, title_id, video_id, announced_at)
         VALUES ('series', 'tt9', 'tt9:2:3', 5)",
    ] {
        sqlx::query(sql)
            .execute(stage.backend.core.db.writer())
            .await
            .unwrap();
    }
    // Titles are kept in the background.
    for _ in 0..200 {
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM titles")
            .fetch_one(stage.backend.core.db.reader())
            .await
            .unwrap();
        if kept >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    stage
}

async fn export(backend: &Backend) -> String {
    let response = backend
        .request(Method::POST, "/v1/backup")
        .header("idempotency-key", "same")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let disposition = response.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap();
    assert!(
        disposition.starts_with("attachment; filename=\"film-backup-20")
            && disposition.ends_with(".json\""),
        "{disposition}"
    );
    response.text().await.unwrap()
}

/// The part of a file that does not change from one export to the next.
fn content(file: &str) -> &str {
    &file[file.find("\"content\":").unwrap()..]
}

async fn restore(backend: &Backend, file: impl Into<String>) -> (StatusCode, Value) {
    let response = backend
        .request(Method::POST, "/v1/restore")
        .header(header::CONTENT_TYPE, "application/json")
        .body(file.into())
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap())
}

/// A restored title has no image and no description until an addon gives them again.
fn without_images(mut value: Value) -> Value {
    match &mut value {
        Value::Object(map) => {
            for (name, inner) in std::mem::take(map) {
                if !["poster", "background", "logo", "description"].contains(&name.as_str()) {
                    map.insert(name, without_images(inner));
                }
            }
        }
        Value::Array(list) => {
            for inner in list {
                *inner = without_images(inner.take());
            }
        }
        _ => {}
    }
    value
}

const PAGES: [&str; 8] = [
    "/v1/settings",
    "/v1/client-state/pc/theme",
    "/v1/history",
    "/v1/library",
    "/v1/state/series/tt9",
    "/v1/state/movie/tt1",
    "/v1/state/movie/tt2",
    "/v1/continue",
];

#[tokio::test]
async fn everything_comes_back_and_no_secret_leaves() {
    let stage = filled().await;
    let file = export(&stage.backend).await;
    for secret in [
        stage.addon.key.as_str(),
        stage.addon.link.as_str(),
        stage.backend.token.as_str(),
        KEY,
        "POSTERKEY",
    ] {
        assert!(!file.contains(secret), "{secret}");
    }

    let other = Backend::start().await;
    let (status, restored) = restore(&other, file.clone()).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["addons"], 1);
    assert_eq!(restored["addons_without_link"], 1);
    assert_eq!(restored["settings"], 2);
    assert_eq!(restored["titles_decided"], 4);
    assert!(restored["viewings"].as_u64() >= Some(4), "{restored}");
    // Nothing differs but the date of the file, which is outside `content`.
    assert_eq!(content(&export(&other).await), content(&file));

    let addons = other.get("/v1/addons").await;
    assert_eq!(addons[0]["needs_link"], true);
    assert_eq!(addons[0]["name"], "Addon one");
    let id = addons[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(stage.backend.get("/v1/addons").await[0]["id"], id.as_str());
    let path = format!("/v1/addons/{id}");
    let link = json!({"link": stage.addon.link});
    let (status, addon) = other.call(Method::PATCH, &path, link).await;
    assert_eq!(status, StatusCode::OK, "{addon}");
    assert_eq!(addon["id"], id.as_str());
    assert_eq!(addon["needs_link"], false);

    for page in PAGES {
        assert_eq!(
            without_images(other.get(page).await),
            without_images(stage.backend.get(page).await),
            "{page}"
        );
    }
    let copies = std::fs::read_dir(other.dir.path().join("backups")).unwrap();
    assert!(copies.count() >= 1, "a safety copy");

    // Over what is already there: the installed addon keeps its link.
    let (status, restored) = restore(&stage.backend, file.clone()).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["addons_without_link"], 0);
    assert_eq!(
        stage.backend.get("/v1/addons").await[0]["needs_link"],
        false
    );
    assert_eq!(content(&export(&stage.backend).await), content(&file));
}

#[tokio::test]
async fn a_damaged_file_changes_nothing() {
    let stage = filled().await;
    let backend = &stage.backend;
    let file = export(backend).await;
    // What would be lost if a damaged file were taken.
    let later = json!({"playback.tries": 5});
    stage.send(Method::PATCH, "/v1/settings", later).await;
    let before = export(backend).await;

    let start = file.find("\"content\":").unwrap() + "\"content\":".len();
    let checksum = file.find("\"checksum\":\"").unwrap() + "\"checksum\":\"".len();
    let step = (file.len() - 1 - start) / 25;
    let positions = (0..25).map(|n| start + n * step).chain([
        file.len() - 2,
        file.len() - 1,
        checksum,
        checksum + 63,
    ]);
    let mut wrong: Vec<String> = positions
        .map(|at| {
            let mut bytes = file.clone().into_bytes();
            bytes[at] = if bytes[at] == b'1' { b'2' } else { b'1' };
            String::from_utf8(bytes).unwrap()
        })
        .collect();
    wrong.push(file[..file.len() - 1].to_owned());
    wrong.push(file[..file.len() / 2].to_owned());
    wrong.push(String::new());
    wrong.push(file.replace("\"film-backup\"", "\"film-backups\""));
    wrong.push(file.replace("\"version\":1", "\"version\":0"));
    for damaged in wrong {
        assert_ne!(damaged, file);
        let (status, error) = restore(backend, damaged).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "backup_damaged");
    }
    let newer = file.replace("\"version\":1", "\"version\":2");
    let (status, error) = restore(backend, newer).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["message"].as_str().unwrap().contains("newer version"));
    assert_eq!(content(&export(backend).await), content(&before));
    assert_eq!(backend.get("/v1/settings").await["playback.tries"], 5);
}

#[tokio::test]
async fn a_large_file_goes_both_ways() {
    let backend = Backend::start().await;
    let value = json!("x".repeat(60 * 1024));
    for n in 0..80 {
        let path = format!("/v1/client-state/pc/{n}");
        let (status, _) = backend.call(Method::PUT, &path, value.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let file = export(&backend).await;
    assert!(file.len() > 4 * 1024 * 1024);
    let other = Backend::start().await;
    let (status, restored) = restore(&other, file).await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(other.get("/v1/client-state/pc/79").await, value);
}
