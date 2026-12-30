//! A whole day of watching in a few minutes: the real program, 24 episodes of one hour one after the
//! other, each read to its end through the backend, with jumps, subtitles and a visit to the home
//! page in between.
//! `cargo test --release -p film-server --test endurance -- --ignored --nocapture`
#![allow(clippy::unwrap_used)]

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Instant;

use common::fake::{Answer, FakeAddon, manifest};
use common::video::{File, VideoServer};
use common::{handles_of, memory_of_mb};
use futures::StreamExt;
use reqwest::{Client, Method};
use serde_json::{Value, json};

const HOURS: u64 = 24;
const HOUR_MS: u64 = 3_600_000;
/// Of one episode, as a good 1080p stream.
const SIZE: u64 = 2_000_000_000;
const EVERY_MS: u64 = 10_000;

struct Api {
    client: Client,
    base: String,
    token: String,
}

impl Api {
    async fn call(&self, method: Method, path: &str, body: Value) -> Value {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        request = request.bearer_auth(&self.token);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    /// Reads a part of the video and gives how much came.
    async fn read(&self, url: &str, range: String) -> u64 {
        let request = self.client.get(format!("{}{url}", self.base));
        let response = request.header("range", range).send().await.unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        let mut stream = response.bytes_stream();
        let mut received = 0;
        while let Some(chunk) = stream.next().await {
            received += chunk.unwrap().len() as u64;
        }
        received
    }
}

async fn addon(videos: &VideoServer) -> FakeAddon {
    let addon = FakeAddon::start(manifest("one")).await;
    let link = videos.set("/episode.mkv", File::Video { size: SIZE });
    let episodes: Vec<_> = (1..=HOURS)
        .map(|e| {
            json!({"id": format!("tt9:1:{e}"), "season": 1, "episode": e,
                "title": format!("Episode {e}"), "released": "2020-01-01T00:00:00Z"})
        })
        .collect();
    let page =
        json!({"meta": {"id": "tt9", "type": "series", "name": "A day", "videos": episodes}});
    addon.set("/meta/series/tt9.json", Answer::Json(page));
    for e in 1..=HOURS {
        let source = json!({"streams": [{"name": "s", "url": link,
            "behaviorHints": {"filename": format!("Show.S01E{e:02}.1080p.mkv")}}]});
        let path = format!("/stream/series/tt9%3A1%3A{e}.json");
        addon.set(&path, Answer::Json(source));
    }
    addon
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes several minutes"]
async fn a_day_of_watching_leaves_no_trace() {
    let videos = VideoServer::start().await;
    let addon = addon(&videos).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("master.key"), [9; 32]).unwrap();
    let program = env!("CARGO_BIN_EXE_film-server");
    let token = Command::new(program)
        .args(["token", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    let mut child = Command::new(program)
        .env("FILM_DATA_DIR", dir.path())
        .env("FILM_LISTEN", "127.0.0.1:41099")
        .env("FILM_LOG", "warn")
        .stdout(Stdio::piped())
        .spawn()
        .map(common::Running)
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let api = Api {
        client: Client::new(),
        base: "http://127.0.0.1:41099".to_owned(),
        token: String::from_utf8(token.stdout).unwrap().trim().to_owned(),
    };
    api.call(Method::POST, "/v1/addons", json!({"link": addon.link}))
        .await;

    let start = Instant::now();
    let mut readings = Vec::new();
    for hour in 1..=HOURS {
        let body = json!({"type": "series", "video_id": format!("tt9:1:{hour}"), "relay": true,
            "autoplay": hour > 1});
        let playback = api.call(Method::POST, "/v1/play", body).await;
        let session = playback["session_id"].as_str().unwrap().to_owned();
        let url = playback["url"].as_str().unwrap().to_owned();
        let path = format!("/v1/sessions/{session}/progress");
        // The video and the news of the player go together, as in a real player.
        let watching = async {
            for n in 0..=HOUR_MS / EVERY_MS {
                let at = n * EVERY_MS;
                let beat = json!({"n": n + 1, "at_ms": at, "position_ms": at,
                    "duration_ms": HOUR_MS, "state": "playing"});
                api.call(Method::POST, &path, beat).await;
            }
        };
        let reading = async {
            assert_eq!(api.read(&url, "bytes=0-".to_owned()).await, SIZE);
            // Back to a scene, then a jump far ahead, given up in the middle.
            for from in [SIZE - 30_000_000, SIZE / 3, SIZE / 2] {
                let range = format!("bytes={from}-{}", from + 9_999_999);
                assert_eq!(api.read(&url, range).await, 10_000_000);
            }
            let request = api.client.get(format!("{}{url}", api.base)).send();
            let mut left = request.await.unwrap().bytes_stream();
            left.next().await;
        };
        futures::join!(watching, reading);
        let subtitles = format!("/v1/sessions/{session}/subtitles");
        api.call(Method::GET, &subtitles, Value::Null).await;
        let next = format!("/v1/sessions/{session}/next");
        let next = api.call(Method::GET, &next, Value::Null).await;
        assert_eq!(next["episode"].is_null(), hour == HOURS);
        let stopped = format!("/v1/sessions/{session}/stop");
        let stopped = api.call(Method::POST, &stopped, json!({})).await;
        assert_eq!(stopped["finished"], true, "{stopped}");
        api.call(Method::GET, "/v1/home", Value::Null).await;
        let (memory, handles) = (memory_of_mb(child.0.id()), handles_of(child.0.id()));
        println!(
            "after {hour:>2} h: {memory:>4} MB of memory, {handles:>4} open files and connections"
        );
        readings.push((memory, handles));
    }
    println!(
        "in {:.0?}, {} GB read",
        start.elapsed(),
        HOURS * SIZE / 1_000_000_000
    );
    let history = api.call(Method::GET, "/v1/history", Value::Null).await;
    assert_eq!(history["items"].as_array().unwrap().len() as u64, HOURS);
    // Four days in a row (96 hours, 192 GB) went from 28 to 35 MB at rest, and from 87 to 110 MB
    // with the 64 MB of the last video still there: what is kept fills up, nothing leaks.
    let (before, after) = readings.split_at(readings.len() / 2);
    let bounds = |some: &[(u64, u64)]| {
        let memory = || some.iter().map(|reading| reading.0);
        (memory().min().unwrap(), memory().max().unwrap())
    };
    let ((low, _), (still_low, high)) = (bounds(before), bounds(after));
    assert!(
        still_low <= low + 15,
        "at rest: {low} MB then {still_low} MB"
    );
    assert!(high < 150, "at most: {high} MB");
    let opened = |some: &[(u64, u64)]| some.iter().map(|reading| reading.1).max().unwrap();
    assert!(
        opened(after) <= opened(before) + 15,
        "open files: {readings:?}"
    );
}
