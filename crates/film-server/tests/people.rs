//! Torrents without a debrid account, from the people who share them. Here, one person: this
//! computer.
#![allow(clippy::unwrap_used)]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::video::bytes;
use film_core::playback::people::Meeting;
use film_core::playback::play::PlayRequest;
use librqbit::{CreateTorrentOptions, ListenerOptions, Session, SessionOptions};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};

const MB: u64 = 1024 * 1024;
const EPISODE: &str = "/stream/series/tt9%3A1%3A2.json";

struct Sharer {
    session: Arc<Session>,
    folder: TempDir,
}

impl Sharer {
    async fn start() -> Self {
        let options = SessionOptions {
            listen: Some(ListenerOptions {
                listen_addr: "127.0.0.1:0".parse().unwrap(),
                ..ListenerOptions::default()
            }),
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            ..SessionOptions::default()
        };
        let folder = tempfile::tempdir().unwrap();
        let session = Session::new_with_opts(folder.path().to_owned(), options);
        Self {
            session: session.await.unwrap(),
            folder,
        }
    }

    /// Shares these files together, and gives the name of the torrent.
    async fn share(&self, name: &str, files: &[(&str, u64)]) -> String {
        let folder = self.folder.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        for (file, size) in files {
            std::fs::write(folder.join(file), bytes(0, *size)).unwrap();
        }
        let options = CreateTorrentOptions {
            piece_length: Some(256 * 1024),
            ..CreateTorrentOptions::default()
        };
        let shared = self.session.create_and_serve_torrent(&folder, options);
        let (torrent, handle) = shared.await.ok().unwrap();
        handle.wait_until_completed().await.unwrap();
        torrent.info_hash().as_string()
    }

    fn address(&self) -> SocketAddr {
        self.session.listen_addr().unwrap()
    }

    async fn backend(&self) -> (Backend, FakeAddon) {
        backend_that_meets(vec![self.address()]).await
    }
}

async fn backend_that_meets(people: Vec<SocketAddr>) -> (Backend, FakeAddon) {
    let backend = Backend::start_with(|core| {
        core.tuning.meeting = Meeting::Only(people.clone());
        core.tuning.min_video = 1000;
        core.tuning.lease = Duration::from_millis(100);
    })
    .await;
    let addon = FakeAddon::start(manifest("one")).await;
    backend.add(&addon.link).await;
    (backend, addon)
}

/// Leads to somebody who only answers this long after the first visit.
async fn slow_door(to: SocketAddr, wait: Duration) -> SocketAddr {
    door(to, wait, false).await
}

/// `each`: every visitor waits as long, and never two at once.
async fn door(to: SocketAddr, wait: Duration, each: bool) -> SocketAddr {
    let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = door.local_addr().unwrap();
    tokio::spawn(async move {
        let mut first = None;
        while let Ok((mut visitor, _)) = door.accept().await {
            let now = tokio::time::Instant::now();
            let opens = if each { now } else { *first.get_or_insert(now) } + wait;
            tokio::spawn(async move {
                tokio::time::sleep_until(opens).await;
                let mut inside = TcpStream::connect(to).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut visitor, &mut inside).await;
            });
        }
    });
    address
}

fn torrent(name: &str, hash: &str, seeders: u32) -> Value {
    json!({"name": name, "description": format!("{name}\n👤 {seeders}"), "infoHash": hash})
}

async fn play(backend: &Backend) -> (StatusCode, Value) {
    let body = json!({"type": "series", "video_id": "tt9:1:2"});
    backend.call(Method::POST, "/v1/play", body).await
}

/// Stops, and waits until the torrent may be put away.
async fn stop(backend: &Backend, playback: &Value) {
    let session = playback["session_id"].as_str().unwrap();
    let path = format!("/v1/sessions/{session}/stop");
    let (status, _) = backend.call(Method::POST, &path, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(400)).await;
}

async fn read(backend: &Backend, playback: &Value, from: u64, to: u64) -> Vec<u8> {
    let request = backend.bare(Method::GET, playback["url"].as_str().unwrap());
    let range = format!("bytes={from}-{}", to - 1);
    let response = request.header("range", range).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    response.bytes().await.unwrap().to_vec()
}

fn on_disk(backend: &Backend) -> usize {
    let folder = std::fs::read_dir(backend.dir.path().join("torrents"));
    folder.map_or(0, Iterator::count)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_plays_without_any_account() {
    let sharer = Sharer::start().await;
    let season = [
        ("Show.S01E01.1080p.mkv", 3 * MB),
        ("Show.S01E02.1080p.mkv", 6 * MB),
        ("Show.S01E03.1080p.mkv", 3 * MB),
    ];
    let hash = sharer.share("Show.S01.1080p", &season).await;
    let (backend, addon) = sharer.backend().await;
    let streams = json!({"streams": [torrent("Show.S01.1080p", &hash, 60)]});
    addon.set(EPISODE, Answer::Json(streams));

    let (status, playback) = play(&backend).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["relayed"], true);
    assert_eq!(playback["size_bytes"], 6 * MB, "the right episode");
    for (from, to) in [(0, 1000), (4 * MB, 4 * MB + 700_000), (6 * MB - 10, 6 * MB)] {
        let part = read(&backend, &playback, from, to).await;
        assert!(part == bytes(from, to), "from {from} to {to}");
    }
    let session = playback["session_id"].as_str().unwrap();
    let sharing = backend
        .get(&format!("/v1/sessions/{session}/torrent"))
        .await;
    assert_eq!(sharing["size_bytes"], 6 * MB);
    assert!(
        sharing["downloaded_bytes"].as_u64().unwrap() > MB,
        "{sharing}"
    );

    backend.core.tidy_torrents(u64::MAX).await;
    assert_eq!(on_disk(&backend), 1, "somebody watches it");
    stop(&backend, &playback).await;
    assert_eq!(on_disk(&backend), 1, "kept, to start again at once");

    let (_, again) = play(&backend).await;
    assert!(read(&backend, &again, MB, 2 * MB).await == bytes(MB, 2 * MB));
    stop(&backend, &again).await;
    backend.core.tidy_torrents(u64::MAX).await;
    assert_eq!(on_disk(&backend), 0, "erased when the room is needed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_that_nobody_gives_does_not_hold_the_others_back() {
    let sharer = Sharer::start().await;
    let files = [("Show.S01E02.1080p.mkv", 2 * MB)];
    let good = sharer.share("Show.S01E02.1080p", &files).await;
    let (backend, addon) = sharer.backend().await;
    let dead = "0123456789abcdef0123456789abcdef01234567";
    let streams = json!({"streams": [
        torrent("Show.S01E02.2160p.mkv", dead, 500),
        torrent("Show.S01E02.1080p.mkv", &good, 60),
    ]});
    addon.set(EPISODE, Answer::Json(streams));
    let start = Instant::now();
    let (status, playback) = play(&backend).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(playback["source"]["release"]["resolution"], 1080);
    assert_eq!(playback["failed"].as_array().unwrap().len(), 1);
    assert!(read(&backend, &playback, 0, 5000).await == bytes(0, 5000));
}

/// Which languages play when the best version is ready after 4 seconds, and this one at once.
async fn quicker(name: &str, pick_first: &str) -> Value {
    let (slow, quick) = (Sharer::start().await, Sharer::start().await);
    let door = slow_door(slow.address(), Duration::from_secs(4)).await;
    let (backend, addon) = backend_that_meets(vec![door, quick.address()]).await;
    let change = json!({"playback.pick_first": pick_first});
    backend.call(Method::PATCH, "/v1/settings", change).await;
    let best = slow.share("best", &[("Show.S01E02.mkv", MB)]).await;
    let other = quick.share("other", &[("Show.S01E02.mkv", 2 * MB)]).await;
    let streams = json!({"streams": [
        torrent("Show.S01E02.2160p.mkv", &best, 60),
        torrent(name, &other, 60),
    ]});
    addon.set(EPISODE, Answer::Json(streams));
    let (status, playback) = play(&backend).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    playback["source"]["release"]["resolution"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn being_quicker_does_not_make_up_for_the_wrong_language_nor_for_a_lesser_picture() {
    let (foreign, lesser, as_good) = tokio::join!(
        quicker("Show.S01E02.FRENCH.1080p.mkv", "language"),
        quicker("Show.S01E02.1080p.mkv", "picture"),
        quicker("Show.S01E02.1080p.mkv", "language"),
    );
    assert_eq!(foreign, 2160, "the right one had time to start");
    assert_eq!(lesser, 2160, "the user wants the best picture");
    assert_eq!(as_good, 1080, "no time lost for a version as good");
}

#[tokio::test(flavor = "multi_thread")]
async fn torrents_can_be_turned_off_and_on() {
    let sharer = Sharer::start().await;
    let files = [("Show.S01E02.1080p.mkv", MB)];
    let hash = sharer.share("Show.S01E02.1080p", &files).await;
    let (backend, addon) = sharer.backend().await;
    let streams = json!({"streams": [torrent("Show.S01E02.1080p.mkv", &hash, 60)]});
    addon.set(EPISODE, Answer::Json(streams));
    for (on, expected) in [(false, 422), (true, 200)] {
        let change = json!({"playback.torrents_without_debrid": on});
        backend.call(Method::PATCH, "/v1/settings", change).await;
        let (status, answer) = play(&backend).await;
        assert_eq!(status, expected, "{answer}");
        if !on {
            assert_eq!(answer["code"], "debrid_missing");
        }
    }
}

/// A movie that one torrent gives.
fn give(addon: &FakeAddon, id: &str, hash: &str) {
    let streams = json!({"streams": [torrent("Film.2020.1080p.mkv", hash, 60)]});
    addon.set(&format!("/stream/movie/{id}.json"), Answer::Json(streams));
}

async fn play_movie(backend: &Backend, id: &str) -> (StatusCode, Value) {
    let body = json!({"type": "movie", "video_id": id});
    backend.call(Method::POST, "/v1/play", body).await
}

#[tokio::test(flavor = "multi_thread")]
async fn looking_at_a_movie_does_not_stop_the_one_that_is_opened() {
    let (slow, quick) = (Sharer::start().await, Sharer::start().await);
    // Four seconds to say what is in it, and as long for its first bytes.
    let door = door(slow.address(), Duration::from_secs(4), true).await;
    let (backend, addon) = backend_that_meets(vec![door, quick.address()]).await;
    let wanted = slow.share("wanted", &[("Film.mkv", 2 * MB)]).await;
    let other = quick.share("other", &[("Film.mkv", 3 * MB)]).await;
    give(&addon, "tt2", &wanted);
    give(&addon, "tt1", &other);
    let core = backend.core.clone();
    let looking = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        core.get_ready(&PlayRequest::new("movie", "tt1")).await
    });
    let (status, playback) = play_movie(&backend, "tt2").await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    looking.await.unwrap().unwrap();
    // The other one is ready now, and still leaves the one that plays alone.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(read(&backend, &playback, MB, 2 * MB).await == bytes(MB, 2 * MB));
}

#[tokio::test(flavor = "multi_thread")]
async fn videos_kept_are_counted_and_erased_before_any_torrent_plays() {
    let sharer = Sharer::start().await;
    let hash = sharer.share("film", &[("Film.mkv", 3 * MB)]).await;
    let (backend, addon) = sharer.backend().await;
    give(&addon, "tt1", &hash);
    let (_, playback) = play_movie(&backend, "tt1").await;
    read(&backend, &playback, 0, 3 * MB).await;
    stop(&backend, &playback).await;
    let backend = backend.restart().await;
    let folder = backend.dir.path().join("torrents");
    let mine = folder.join("mine.txt");
    std::fs::write(&mine, "x").unwrap();
    // Windows gives a file its place on the disk once it is really written.
    let film = folder.join(&hash).join("Film.mkv");
    let film = std::fs::File::options().write(true).open(film).unwrap();
    film.sync_all().unwrap();
    let kept = backend.core.kept_videos().await.bytes;
    assert!((3 * MB..4 * MB).contains(&kept), "{kept}");
    backend.core.erase_videos().await;
    assert_eq!(backend.core.kept_videos().await.bytes, 0);
    assert_eq!(on_disk(&backend), 1);
    assert!(mine.exists(), "what is not a video of KK stays");
}
