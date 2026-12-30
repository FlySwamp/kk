//! Addons and clients that mean harm, or do not know what they do.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::stage::stage;
use common::video::{File, VideoServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn every_route_of_the_contract_demands_the_token() {
    let backend = Backend::start().await;
    let contract: Value = serde_json::to_value(film_server::api::openapi()).unwrap();
    let mut tried = 0;
    for (path, methods) in contract["paths"].as_object().unwrap() {
        for method in methods.as_object().unwrap().keys() {
            let Ok(method) = method.to_uppercase().parse::<Method>() else {
                continue;
            };
            let open = path == "/v1/health" || path.starts_with("/v1/media/");
            let address = path.replace(['{', '}'], "");
            let request = backend.bare(method.clone(), &address);
            let status = request.json(&json!({})).send().await.unwrap().status();
            tried += 1;
            match open {
                // A video or subtitles: refused too, for want of the proof in their address.
                true if path != "/v1/health" => assert!(status.is_client_error(), "{path}"),
                true => assert_eq!(status, StatusCode::OK),
                false => assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}"),
            }
        }
    }
    assert!(tried > 45, "{tried} routes");
}

#[tokio::test]
async fn text_that_looks_like_sql_is_only_text() {
    let stage = stage().await;
    let nasty = "x'); DROP TABLE viewings; --";
    let kind = "movie' OR '1'='1";
    let address = |path: &str| {
        let escape = |t: &str| {
            url::form_urlencoded::byte_serialize(t.as_bytes())
                .collect::<String>()
                .replace('+', "%20")
        };
        format!("/v1/{path}/{}/{}", escape(kind), escape(nasty))
    };
    for (method, path, body) in [
        (Method::PUT, "library", Value::Null),
        (Method::PUT, "feedback", json!({"value": "like"})),
        (Method::PUT, "watched", json!({"video_id": nasty})),
        (Method::DELETE, "continue", Value::Null),
        (Method::GET, "state", Value::Null),
    ] {
        let (status, answer) = stage.backend.call(method, &address(path), body).await;
        assert!(status.is_success(), "{path}: {status} {answer}");
    }
    let library = stage.backend.get("/v1/library").await;
    assert_eq!(library["items"][0]["title"]["id"], nasty);
    assert_eq!(library["items"][0]["title"]["type"], kind);
    let history = stage.backend.get("/v1/history").await;
    assert_eq!(history["items"].as_array().unwrap().len(), 1);
    stage.finish("movie", "tt1").await;
}

#[tokio::test]
async fn an_addon_cannot_send_us_into_the_private_network() {
    let videos = VideoServer::start().await;
    let link = videos.set("/a.mkv", File::Video { size: 5000 });
    let addon = FakeAddon::start(manifest("one")).await;
    // The addon of the user is on this machine: it may lead here, but nowhere else inside.
    let subtitles = json!([
        {"id": "1", "lang": "eng", "url": "http://169.254.169.254/latest/meta-data"},
        {"id": "2", "lang": "eng", "url": "http://192.168.1.1/admin.srt"},
        {"id": "3", "lang": "eng", "url": "http://[::ffff:10.0.0.1]/x.srt"},
        {"id": "4", "lang": "eng", "url": "file:///C:/Windows/win.ini"},
    ]);
    let streams = json!({"streams": [
        {"url": "http://192.168.1.1/a.mkv", "name": "2160p"},
        {"url": "http://169.254.169.254/a.mkv", "name": "1080p"},
        {"url": link, "name": "720p", "subtitles": subtitles},
    ]});
    addon.set("/stream/movie/tt1.json", Answer::Json(streams));
    let backend = Backend::start_with(|core| core.tuning.min_video = 1000).await;
    backend.add(&addon.link).await;
    let body = json!({"type": "movie", "video_id": "tt1"});
    let (_, playback) = backend.call(Method::POST, "/v1/play", body).await;
    let failed: Vec<_> = playback["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["code"].as_str().unwrap())
        .collect();
    assert_eq!(failed, ["blocked_address", "blocked_address"], "{playback}");
    let session = playback["session_id"].as_str().unwrap();
    let path = format!("/v1/sessions/{session}/subtitles");
    let found = backend.get(&path).await;
    let items = found["languages"][0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "a file of this computer is not even listed");
    for item in items {
        let path = item["url"].as_str().unwrap();
        let response = backend.bare(Method::GET, path).send().await.unwrap();
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["code"], "blocked_address", "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_enormous_addon_does_not_stop_the_others() {
    let small = FakeAddon::start(manifest("small")).await;
    let page = json!({"meta": {"id": "tt1", "type": "movie", "name": "Fine"}});
    small.set("/meta/movie/tt1.json", Answer::Json(page));
    let mut description = manifest("huge");
    description["catalogs"] = (0..300)
        .map(|n| json!({"type": "series", "id": format!("c{n}"), "name": "C"}))
        .collect();
    let huge = FakeAddon::start(description).await;
    let long = "x".repeat(2000);
    let metas: Vec<_> = (0..5000)
        .map(|n| json!({"id": format!("tt9{n}"), "type": "series", "name": long}))
        .collect();
    for n in 0..5 {
        let path = format!("/catalog/series/c{n}.json");
        huge.set(&path, Answer::Json(json!({ "metas": metas })));
    }
    let videos: Vec<_> = (0..50_000)
        .map(|n| {
            json!({"id": format!("tt9:{}:{}", n / 100 + 1, n % 100 + 1), "season": n / 100 + 1,
                "episode": n % 100 + 1, "title": "E", "released": "2020-01-01T00:00:00Z"})
        })
        .collect();
    let page =
        json!({"meta": {"id": "tt9", "type": "series", "name": "Endless", "videos": videos}});
    huge.set("/meta/series/tt9.json", Answer::Json(page));
    let backend = Backend::start().await;
    backend.add(&huge.link).await;
    backend.add(&small.link).await;

    let quick = async |path: &str, limit: u64| {
        let start = Instant::now();
        let answer = backend.get(path).await;
        assert!(
            start.elapsed() < Duration::from_secs(limit),
            "{path}: {:?}",
            start.elapsed()
        );
        answer
    };
    let home = quick("/v1/home", 6).await;
    let rows = home["rows"].as_array().unwrap();
    let most = rows.iter().map(|r| r["items"].as_array().unwrap().len());
    assert!(most.max().unwrap() <= 30);
    assert_eq!(quick("/v1/meta/movie/tt1", 3).await["name"], "Fine");
    let path = "/v1/watched/series/tt9";
    let which = json!({"video_id": "tt9:200:1"});
    backend.call(Method::PUT, path, which).await;
    let state = quick("/v1/state/series/tt9", 5).await;
    assert_eq!(state["action"]["video_id"], "tt9:200:2");
    quick("/v1/continue", 5).await;
}

#[tokio::test]
async fn requests_that_are_too_large_are_refused() {
    let backend = Backend::start().await;
    let body = json!({"value": "x".repeat(2 * 1024 * 1024)});
    for (method, path) in [
        (Method::PUT, "/v1/feedback/movie/tt1"),
        (Method::PATCH, "/v1/settings"),
        (Method::POST, "/v1/play"),
    ] {
        // Refused before all of it is sent: Windows may then drop the answer with the connection.
        let send = || backend.request(method.clone(), path).json(&body).send();
        let mut answer = send().await;
        for _ in 0..9 {
            if answer.is_err() {
                answer = send().await;
            }
        }
        let answer = answer.unwrap();
        assert_eq!(answer.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        let error: Value = answer.json().await.unwrap();
        assert_eq!(error["code"], "too_large");
    }
    let long = "x".repeat(400);
    let path = format!("/v1/library/movie/{long}");
    let (status, _) = backend.call(Method::PUT, &path, Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
