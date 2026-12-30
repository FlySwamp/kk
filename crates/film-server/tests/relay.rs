#![allow(clippy::unwrap_used)]

mod common;

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::video::{File, VideoServer, bytes};
use futures::StreamExt;
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};

const MB: u64 = 1024 * 1024;

/// Opens the relay on one source, and gives the address of the video in the backend.
async fn open(stream: Value) -> (Backend, String) {
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    let addon = FakeAddon::start(manifest("one")).await;
    let streams = json!({ "streams": [stream] });
    addon.set("/stream/movie/tt1.json", Answer::Json(streams));
    backend.add(&addon.link).await;
    let body = json!({"type": "movie", "video_id": "tt1", "relay": true});
    let (status, playback) = backend.call(Method::POST, "/v1/play", body).await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    assert_eq!(playback["relayed"], true);
    let url = playback["url"].as_str().unwrap().to_owned();
    (backend, url)
}

/// Without the access token: players only know the address.
async fn get(backend: &Backend, url: &str, range: &str) -> Response {
    let mut request = backend.bare(Method::GET, url);
    if !range.is_empty() {
        request = request.header("range", range);
    }
    request.send().await.unwrap()
}

async fn body(response: Response) -> Vec<u8> {
    response.bytes().await.unwrap().to_vec()
}

#[tokio::test]
async fn a_source_that_demands_headers_is_relayed_without_being_asked() {
    let videos = VideoServer::start().await;
    let header = ("referer", "https://site.example/");
    let url = videos.set(
        "/a.mkv",
        File::Guarded {
            size: 3 * MB,
            header,
        },
    );
    let hints = json!({"proxyHeaders": {"request": {"Referer": "https://site.example/"}}});
    let (backend, address) = open(json!({"url": url, "behaviorHints": hints})).await;

    let whole = get(&backend, &address, "").await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.headers()["accept-ranges"], "bytes");
    assert_eq!(whole.headers()["content-type"], "video/x-matroska");
    assert_eq!(whole.headers()["content-length"], (3 * MB).to_string());
    assert!(body(whole).await == bytes(0, 3 * MB));

    let jump = get(&backend, &address, "bytes=2000000-2000099").await;
    assert_eq!(jump.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        jump.headers()["content-range"],
        format!("bytes 2000000-2000099/{}", 3 * MB)
    );
    assert_eq!(body(jump).await, bytes(2_000_000, 2_000_100));
    let end = get(&backend, &address, "bytes=-10").await;
    assert_eq!(body(end).await, bytes(3 * MB - 10, 3 * MB));
    let outside = get(&backend, &address, &format!("bytes={}-", 3 * MB)).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        outside.headers()["content-range"],
        format!("bytes */{}", 3 * MB)
    );
}

#[tokio::test]
async fn going_back_downloads_nothing_again() {
    let videos = VideoServer::start().await;
    let url = videos.set("/a.mkv", File::Video { size: 200 * MB });
    let (backend, address) = open(json!({ "url": url })).await;
    let watched = get(&backend, &address, &format!("bytes=0-{}", 100 * MB - 1)).await;
    assert_eq!(body(watched).await.len() as u64, 100 * MB);
    let (asked, sent) = (videos.asked("/a.mkv").len(), videos.sent());

    let back = get(
        &backend,
        &address,
        &format!("bytes={}-{}", 60 * MB, 90 * MB),
    )
    .await;
    assert!(body(back).await == bytes(60 * MB, 90 * MB + 1));
    assert_eq!(
        (videos.asked("/a.mkv").len(), videos.sent()),
        (asked, sent),
        "from memory"
    );

    // A jump forward only takes the useful part.
    let jump = get(
        &backend,
        &address,
        &format!("bytes={}-{}", 150 * MB, 151 * MB),
    )
    .await;
    assert!(body(jump).await == bytes(150 * MB, 151 * MB + 1));
    assert!(videos.sent() - sent < 10 * MB, "{}", videos.sent() - sent);
}

#[tokio::test]
async fn a_cut_connection_is_resumed_at_the_same_byte() {
    let videos = VideoServer::start().await;
    let url = videos.set(
        "/a.mkv",
        File::Cut {
            size: 5 * MB,
            at: 2 * MB + 77,
            times: 2,
        },
    );
    let (backend, address) = open(json!({ "url": url })).await;
    let whole = get(&backend, &address, "").await;
    assert!(body(whole).await == bytes(0, 5 * MB));
}

#[tokio::test]
async fn a_link_that_dies_in_the_middle_is_replaced() {
    let videos = VideoServer::start().await;
    // The link of the addon leads to a passing address, as debrid links do.
    let first = videos.set("/first.mkv", File::Video { size: 80 * MB });
    let second = videos.set("/second.mkv", File::Video { size: 80 * MB });
    let url = videos.set("/resolve", File::Redirect(first));
    let (backend, address) = open(json!({ "url": url })).await;
    let mut stream = get(&backend, &address, "").await.bytes_stream();
    let mut received = Vec::new();
    while received.len() < MB as usize {
        received.extend_from_slice(&stream.next().await.unwrap().unwrap());
    }
    videos.set("/first.mkv", File::Status(410));
    videos.set("/resolve", File::Redirect(second));
    // Another request of the same player falls on the dead link.
    let jump = get(
        &backend,
        &address,
        &format!("bytes={}-{}", 70 * MB, 71 * MB),
    )
    .await;
    assert!(body(jump).await == bytes(70 * MB, 71 * MB + 1));
    assert!(!videos.asked("/second.mkv").is_empty());
    while let Some(chunk) = stream.next().await {
        received.extend_from_slice(&chunk.unwrap());
    }
    assert!(received == bytes(0, 80 * MB));
}

#[tokio::test]
async fn another_file_never_replaces_the_one_being_watched() {
    let videos = VideoServer::start().await;
    let first = videos.set("/first.mkv", File::Video { size: 5 * MB });
    let other = videos.set("/other.mkv", File::Video { size: 6 * MB });
    let url = videos.set("/resolve", File::Redirect(first));
    let (backend, address) = open(json!({ "url": url })).await;
    videos.set("/first.mkv", File::Status(410));
    videos.set("/resolve", File::Redirect(other));
    let response = get(&backend, &address, "").await;
    assert!(
        response.bytes().await.is_err(),
        "the player must know it stopped"
    );
}

#[tokio::test]
async fn a_server_without_ranges_is_read_from_the_start() {
    let videos = VideoServer::start().await;
    let url = videos.set("/a.mkv", File::NoRange { size: 2 * MB });
    let (backend, address) = open(json!({ "url": url })).await;
    let whole = get(&backend, &address, "bytes=100-").await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.headers()["accept-ranges"], "none");
    assert!(body(whole).await == bytes(0, 2 * MB));
}

#[tokio::test]
async fn hls_playlists_lead_back_to_the_relay() {
    let videos = VideoServer::start().await;
    let main = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow/index.m3u8\n";
    let low = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\"\n#EXTINF:4,\n../seg1.ts\n";
    let kind = "application/x-mpegURL";
    let url = videos.set("/hls/main.m3u8", File::Page(kind, main));
    videos.set("/hls/low/index.m3u8", File::Page(kind, low));
    videos.set("/hls/seg1.ts", File::Video { size: MB });
    videos.set("/key.bin", File::Video { size: 16 });
    let (backend, address) = open(json!({ "url": url })).await;

    let lines = async |address: &str| {
        let response = get(&backend, address, "").await;
        assert_eq!(
            response.headers()["content-type"],
            "application/vnd.apple.mpegurl"
        );
        response.text().await.unwrap()
    };
    let main = lines(&address).await;
    let low = main.lines().last().unwrap().to_owned();
    assert!(low.starts_with("/v1/media/"), "{main}");
    let low = lines(&low).await;
    let segment = low.lines().last().unwrap();
    assert!(body(get(&backend, segment, "").await).await == bytes(0, MB));
    let key = low.split('"').nth(1).unwrap();
    assert_eq!(body(get(&backend, key, "").await).await, bytes(0, 16));
}

#[tokio::test]
async fn only_our_own_addresses_are_served() {
    let videos = VideoServer::start().await;
    let url = videos.set("/a.mkv", File::Video { size: MB });
    let (backend, address) = open(json!({ "url": url })).await;
    let (path, pass) = address.split_once("?pass=").unwrap();
    let last = if pass.ends_with('0') { '1' } else { '0' };
    let changed = format!("{path}?pass={}{last}", &pass[..pass.len() - 1]);
    let other = format!("/v1/media/{}?pass={pass}", film_core::random_id());
    for address in [
        path.to_owned(),
        format!("{path}?pass="),
        format!("{path}?pass=zz"),
        format!("{path}?pass=\u{e9}\u{e9}"),
        changed,
        other,
    ] {
        let status = get(&backend, &address, "").await.status();
        assert!(status.is_client_error(), "{address}: {status}");
    }

    let backend = backend.restart().await;
    let response = get(&backend, &address, "").await;
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "session_gone");
}

/// Five gigabytes through the relay. Run it alone, in the final version, and watch the memory:
/// `cargo test --release -p film-server --test relay -- --ignored five --nocapture`
#[tokio::test]
#[ignore = "long"]
async fn five_gigabytes_do_not_fill_the_memory() {
    let videos = VideoServer::start().await;
    let size = 5 * 1024 * MB;
    let url = videos.set("/a.mkv", File::Video { size });
    let (backend, address) = open(json!({ "url": url })).await;
    let mut stream = get(&backend, &address, "").await.bytes_stream();
    let (mut received, mut next, mut readings) = (0, 0, Vec::new());
    while let Some(chunk) = stream.next().await {
        received += chunk.unwrap().len() as u64;
        if received >= next {
            readings.push(common::memory_mb());
            println!(
                "{:>5} MB received, {:>4} MB of memory",
                received / MB,
                readings.last().unwrap()
            );
            next += 512 * MB;
        }
    }
    assert_eq!(received, size);
    let settled = readings[1];
    assert!(
        readings[1..].iter().all(|m| m.abs_diff(settled) < 60),
        "{readings:?}"
    );
}

/// A real server, that redirects to another one: `cargo test -p film-server --test relay -- --ignored real`
#[tokio::test]
#[ignore = "uses the Internet"]
async fn a_real_video_behind_a_redirect_can_be_jumped_into() {
    let url = "https://archive.org/download/Night.Of.The.Living.Dead_1080p/NightOfTheLivingDead_1080p.mkv";
    let (backend, address) = open(json!({ "url": url })).await;
    let jump = get(&backend, &address, "bytes=5700000000-5700000999").await;
    assert_eq!(jump.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        jump.headers()["content-range"],
        "bytes 5700000000-5700000999/11523767255"
    );
    assert_eq!(body(jump).await.len(), 1000);
}
