#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::fake::{Answer, FakeAddon, manifest};
use common::{Backend, messages};
use serde_json::{Value, json};

const MOVIE: &str = "/stream/movie/tt1.json";
const ROUTE: &str = "/v1/streams/movie/tt1";

fn of_type<'a>(messages: &'a [(Duration, Value)], kind: &str) -> Vec<&'a (Duration, Value)> {
    messages.iter().filter(|(_, m)| m["type"] == kind).collect()
}

#[tokio::test]
async fn each_answer_arrives_as_soon_as_it_is_there() {
    let quick = FakeAddon::start(manifest("quick")).await;
    let mute = FakeAddon::start(manifest("mute")).await;
    let broken = FakeAddon::start(manifest("broken")).await;
    let list = json!({"streams": [{"url": "https://cdn.example/a.mkv"}]});
    quick.set(MOVIE, Answer::Slow(Duration::from_millis(100), list));
    mute.set(MOVIE, Answer::Never);
    broken.set(MOVIE, Answer::Status(403));
    let backend = Backend::start_with(|core| core.tuning.sources = Duration::from_secs(2)).await;
    for fake in [&mute, &quick, &broken] {
        backend.add(&fake.link).await;
    }

    let received = messages(backend.request_get(ROUTE)).await;
    assert_eq!(received[0].1["type"], "asking");
    let names: Vec<_> = received[0].1["addons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["name"])
        .collect();
    assert_eq!(names, ["Addon mute", "Addon quick", "Addon broken"]);

    let (at, found) = of_type(&received, "sources")[0];
    assert_eq!(found["addon_name"], "Addon quick");
    assert!(*at < Duration::from_secs(1), "{at:?}");

    let problems = of_type(&received, "problem");
    assert_eq!(problems[0].1["code"], "upstream_error");
    assert_eq!(problems[1].1["code"], "upstream_timeout");
    assert_eq!(problems[1].1["addon_name"], "Addon mute");
    assert!(problems[1].0 >= Duration::from_millis(1900));
    assert_eq!(received.last().unwrap().1["type"], "done");
    assert_eq!(received.len(), 5);

    let addons = backend.get("/v1/addons").await;
    assert_eq!(
        addons[0]["problem"], "upstream_timeout",
        "the mute addon is reported"
    );
}

#[tokio::test]
async fn every_kind_of_source_is_told_apart_and_none_is_lost() {
    let fake = FakeAddon::start(manifest("one")).await;
    let hash = "49f59b05b48dd1a5d8dab97830a11dba048ad0b7";
    fake.set(
        MOVIE,
        Answer::Json(json!({"streams": [
            {"url": "https://cdn.example/KEY/Movie.2024.1080p.WEB-DL.x264.mkv", "name": "Direct",
             "behaviorHints": {"filename": "Movie.2024.MULTi.VFF.2160p.BluRay.HEVC.mkv", "videoSize": 5_000,
                               "bingeGroup": "g1"}},
            {"infoHash": hash, "fileIdx": 1, "title": "Movie 2024 720p\n👤 4 💾 1.5 GB ⚙️ Site"},
            {"url": format!("magnet:?xt=urn:btih:{hash}")},
            {"ytId": "abc"},
            {"externalUrl": "https://site.example/watch"},
            {"playerFrameUrl": "https://site.example/frame"},
            {"rarUrls": [["https://cdn.example/a.rar", 123]]},
            {"nzbUrl": "https://cdn.example/a.nzb", "servers": ["nntps://news.example"]},
            {"url": "rtmp://live.example/a"},
            {"name": "no address at all", "url": 12},
            "junk",
        ]})),
    );
    let backend = Backend::start().await;
    backend.add(&fake.link).await;
    let received = messages(backend.request_get(ROUTE)).await;
    let sources = received[1].1["sources"].as_array().unwrap();
    let seen: Vec<_> = sources
        .iter()
        .map(|s| {
            (
                s["kind"].as_str().unwrap(),
                s["obstacle"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let expected = [
        ("direct", ""),
        ("torrent", "needs_debrid"),
        ("torrent", "needs_debrid"),
        ("youtube", "needs_browser"),
        ("external", "needs_browser"),
        ("web_page", "needs_browser"),
        ("archive", "not_supported"),
        ("usenet", "not_supported"),
        ("unknown", "not_supported"),
    ];
    assert_eq!(seen[..9], expected);
    assert_eq!(sources[3]["youtube_id"], "abc");
    assert_eq!(sources[4]["open_url"], "https://site.example/watch");
    assert!(
        !received[1].1.to_string().contains("cdn.example"),
        "video links stay inside"
    );

    let release = &sources[0]["release"];
    assert_eq!(
        release["resolution"], 2160,
        "the file name says more than the rest"
    );
    assert_eq!(release["languages"], json!(["vff", "multi"]));
    assert_eq!(release["size_bytes"], 5_000);
    assert_eq!(sources[1]["release"]["size_bytes"], 1_500_000_000_u64);
    let ids: std::collections::HashSet<_> = sources.iter().map(|s| s["id"].as_str()).collect();
    assert_eq!(ids.len(), sources.len(), "ids are unique");
}

#[tokio::test]
async fn followers_of_the_same_search_share_it() {
    let fake = FakeAddon::start(manifest("one")).await;
    let list = json!({"streams": [{"url": "https://cdn.example/a.mkv"}]});
    fake.set(MOVIE, Answer::Slow(Duration::from_millis(200), list));
    let backend = Backend::start().await;
    backend.add(&fake.link).await;

    // The first one leaves before the answer: the search goes on.
    let first = tokio::time::timeout(
        Duration::from_millis(50),
        messages(backend.request_get(ROUTE)),
    );
    assert!(first.await.is_err());
    let (a, b) = futures::join!(
        messages(backend.request_get(ROUTE)),
        messages(backend.request_get(ROUTE))
    );
    let start = Instant::now();
    let again = messages(backend.request_get(ROUTE)).await;
    assert!(start.elapsed() < Duration::from_millis(150));
    for received in [a, b, again] {
        assert_eq!(received.len(), 3);
        assert_eq!(received[1].1["sources"].as_array().unwrap().len(), 1);
    }
    assert_eq!(fake.asked(MOVIE), 1);
}

#[tokio::test]
async fn a_video_nobody_has_ends_at_once() {
    let fake = FakeAddon::start(manifest("one")).await;
    let backend = Backend::start().await;
    backend.add(&fake.link).await;
    let received = messages(backend.request_get("/v1/streams/movie/tt404")).await;
    assert_eq!(received[1].1["sources"], json!([]));
    let received = messages(backend.request_get("/v1/streams/movie/zz1")).await;
    assert_eq!(received.len(), 2, "no addon to ask: {received:?}");
}
