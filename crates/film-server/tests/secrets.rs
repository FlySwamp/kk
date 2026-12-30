//! Looks for known secrets everywhere they must not be. Alone in its file: it captures all the logs
//! of the process, at the most talkative level.
#![allow(clippy::unwrap_used)]

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::torbox::{FakeTorbox, KEY};
use common::video::{File, VideoServer};
use reqwest::Method;
use serde_json::{Value, json};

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
async fn known_secrets_are_nowhere_in_clear() {
    let logs = Sink::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .json()
        .with_env_filter("warn,film_core=trace,film_server=trace,stremio_core=trace")
        .with_writer(move || writer.clone())
        .init();

    let torbox = FakeTorbox::start().await;
    let address = torbox.url.clone();
    let backend = Backend::start_with(|core| {
        core.tuning.torbox = address.clone();
        // Nobody answers there: tests never touch the Internet.
        core.tuning.stremio = "http://127.0.0.1:9/".parse().unwrap();
        core.tuning.introdb = "http://127.0.0.1:9/".parse().unwrap();
        core.tuning.min_video = 1000;
    })
    .await;
    let videos = VideoServer::start().await;
    let fake = FakeAddon::start(manifest("one")).await;
    let secrets = [fake.key.clone(), backend.token.clone(), KEY.to_owned()];
    let mut answers = String::new();
    let mut ask = async |method: Method, path: &str, body: Value| {
        let (_, answer) = backend.call(method, path, body).await;
        answers.push_str(&answer.to_string());
        answer
    };

    let link = json!({"link": fake.link});
    let addon = ask(Method::POST, "/v1/addons", link.clone()).await;
    let path = format!("/v1/addons/{}", addon["id"].as_str().unwrap());
    let refresh = format!("{path}/refresh");
    ask(Method::GET, "/v1/addons", Value::Null).await;
    for broken in [
        Answer::Status(500),
        Answer::Status(403),
        Answer::Text("{\"a\":"),
    ] {
        fake.set("/manifest.json", broken);
        ask(Method::POST, &refresh, Value::Null).await;
    }
    ask(Method::PATCH, &path, link).await;
    // Playing: a link that holds the key of the addon, a torrent, and their failures.
    let account = "/v1/accounts/torbox";
    ask(Method::PUT, account, json!({ "key": KEY })).await;
    ask(Method::PUT, account, json!({ "key": format!("{KEY}x") })).await;
    let video = videos.set(&format!("/{}/a.mkv", fake.key), File::Video { size: 5000 });
    let dead = videos.set(&format!("/{}/dead.mkv", fake.key), File::Status(404));
    let hash = "a".repeat(40);
    let streams = json!({"streams": [
        {"url": dead, "name": "2160p"}, {"infoHash": hash, "name": "1080p"}, {"url": video, "name": "720p"},
    ]});
    fake.set("/stream/movie/tt1.json", Answer::Json(streams));
    torbox.cache(&hash, &[("a.mkv", 5000)]);
    torbox.link("a.mkv", &dead);
    let request = json!({"type": "movie", "video_id": "tt1"});
    let playback = ask(Method::POST, "/v1/play", request.clone()).await;
    assert_eq!(
        playback["relayed"], true,
        "an address with the key goes through us: {playback}"
    );
    torbox.fail("torrents", 401, "BAD_TOKEN");
    let mut again = request;
    again["exclude"] = json!([playback["source"]["id"]]);
    let failure = ask(Method::POST, "/v1/play", again).await;
    assert_eq!(failure["code"], "all_sources_failed", "{failure}");

    // Watching: posters of some addons hold a key too. Interfaces need them, the disk does not have to
    // tell them.
    let poster_key = format!("POSTER{}", film_core::random_id());
    let page = json!({"meta": {"id": "tt1", "type": "movie", "name": "M",
        "poster": format!("https://posters.example/{poster_key}/tt1.jpg")}});
    fake.set("/meta/movie/tt1.json", Answer::Json(page));
    let session = playback["session_id"].as_str().unwrap();
    for (n, position) in [(1, 0), (2, 600_000)] {
        let beat = json!({"n": n, "at_ms": position, "position_ms": position,
            "duration_ms": 3_600_000, "state": "playing"});
        ask(
            Method::POST,
            &format!("/v1/sessions/{session}/progress"),
            beat,
        )
        .await;
    }
    ask(
        Method::GET,
        &format!("/v1/sessions/{session}/subtitles"),
        Value::Null,
    )
    .await;
    ask(Method::PUT, "/v1/library/movie/tt1", Value::Null).await;
    for path in [
        "home",
        "continue",
        "history",
        "library",
        "state/movie/tt1",
        "sources/movie/tt1",
    ] {
        ask(Method::GET, &format!("/v1/{path}"), Value::Null).await;
    }
    let backup = ask(Method::POST, "/v1/backup", Value::Null).await;
    assert!(!backup.to_string().contains(&poster_key), "the backup file");
    ask(Method::POST, "/v1/restore", backup).await;
    let login = json!({"email": "me@example.com", "password": format!("{KEY}-password")});
    ask(Method::POST, "/v1/import/stremio", login).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let unreachable = format!("http://127.0.0.1:1/{}/manifest.json", fake.key);
    ask(Method::POST, "/v1/addons", json!({"link": unreachable})).await;
    let malformed = format!("ftp://{}", fake.key);
    ask(Method::POST, "/v1/addons", json!({"link": malformed})).await;
    ask(Method::POST, "/v1/addons", json!({"link": [fake.key]})).await;
    ask(Method::GET, &format!("/v1/{}", fake.key), Value::Null).await;

    backend.core.db.backup_if_due(i64::MAX / 2).await.unwrap();
    let logs = logs.0.lock().unwrap().clone();
    assert!(logs.len() > 1000, "the logs were captured");
    assert!(answers.len() > 1000, "the answers were captured");
    let mut places = vec![("logs", logs), ("answers", answers.into_bytes())];
    let mut folders = vec![backend.dir.path().to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                // The shared memory file is locked on Windows, and only holds page numbers.
                match std::fs::read(&path) {
                    Ok(bytes) => places.push(("data folder", bytes)),
                    Err(e) => assert!(path.to_string_lossy().ends_with("-shm"), "{e}"),
                }
            }
        }
    }
    assert!(places.len() >= 5, "database, journal and backup were read");
    for secret in secrets {
        for (place, bytes) in &places {
            let found = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "a secret is in the {place}");
        }
    }
    for (place, bytes) in places.iter().filter(|(place, _)| *place != "answers") {
        let found = bytes
            .windows(poster_key.len())
            .any(|w| w == poster_key.as_bytes());
        assert!(!found, "the key of a poster is in the {place}");
    }
}
