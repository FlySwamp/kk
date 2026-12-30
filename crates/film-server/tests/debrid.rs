#![allow(clippy::unwrap_used)]

mod common;

use common::fake::{Answer, FakeAddon, manifest};
use common::torbox::{FakeTorbox, KEY};
use common::{Backend, messages};
use film_core::error::Code;
use film_core::services::debrid::Torrent;
use film_core::services::debrid::select::Want;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const READY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PACK: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ABSENT: &str = "cccccccccccccccccccccccccccccccccccccccc";

async fn connected() -> (Backend, FakeTorbox) {
    let torbox = FakeTorbox::start().await;
    let url = torbox.url.clone();
    let backend = Backend::start_with(|core| core.tuning.torbox = url.clone()).await;
    let (status, account) = connect(&backend, KEY).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    (backend, torbox)
}

async fn connect(backend: &Backend, key: &str) -> (StatusCode, Value) {
    let body = json!({ "key": key });
    backend.call(Method::PUT, "/v1/accounts/torbox", body).await
}

fn torrent(hash: &str) -> Torrent {
    Torrent {
        hash: hash.to_owned(),
        trackers: vec!["udp://tracker.example:1".to_owned()],
    }
}

fn episode(season: u32, episode: u32) -> Want {
    Want {
        season: Some(season),
        episode: Some(episode),
        ..Want::default()
    }
}

#[tokio::test]
async fn an_account_is_checked_before_it_is_kept() {
    let (backend, torbox) = connected().await;
    let accounts = backend.get("/v1/accounts").await;
    assert_eq!(accounts[0]["provider"], "torbox");
    assert_eq!(accounts[0]["kind"], "debrid");
    assert_eq!(accounts[0]["connected"], true);
    assert_eq!(accounts[0]["expires_at"], 1_893_456_000_000_i64);
    assert!(!accounts.to_string().contains(KEY));

    let (status, body) = connect(&backend, "wrong").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "account_key_invalid");
    assert_eq!(
        backend.get("/v1/accounts").await[0]["connected"],
        true,
        "the good one stays"
    );
    let (_, body) = connect(&backend, "  ").await;
    assert_eq!(body["code"], "invalid_request");
    let (_, body) = connect(&backend, "caf\u{e9}\n1").await;
    assert_eq!(body["code"], "account_key_invalid");

    torbox.fail("user/me", 403, "PLAN_RESTRICTED_FEATURE");
    let (_, body) = connect(&backend, KEY).await;
    assert_eq!(body["code"], "account_plan_insufficient");
    torbox.fail("user/me", 503, "AUTH_UNAVAILABLE");
    let (_, body) = connect(&backend, KEY).await;
    assert_eq!(
        (&body["code"], &body["retryable"]),
        (&json!("upstream_error"), &json!(true))
    );

    let (status, _) = backend
        .call(Method::DELETE, "/v1/accounts/torbox", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(backend.get("/v1/accounts").await[0]["connected"], false);
    let error = backend
        .core
        .unlock(&torrent(READY), &Want::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::DebridMissing);
}

#[tokio::test]
async fn a_ready_torrent_gives_the_right_file() {
    let (backend, torbox) = connected().await;
    torbox.cache(
        READY,
        &[
            ("Movie/sample.mkv", 10),
            ("Movie/Movie.2024.mkv", 5000),
            ("Movie/a.txt", 1),
        ],
    );
    let unlocked = backend
        .core
        .unlock(&torrent(READY), &Want::default())
        .await
        .unwrap();
    assert_eq!(unlocked.filename, "Movie.2024.mkv");
    assert_eq!(unlocked.size, 5000);
    assert_eq!(unlocked.url.host_str(), Some("cdn.example"));

    let pack: Vec<(String, u64)> = (1..=10)
        .map(|n| (format!("Show.S02/Show.S02E{n:02}.mkv"), n))
        .collect();
    let pack: Vec<_> = pack
        .iter()
        .map(|(name, size)| (name.as_str(), *size))
        .collect();
    torbox.cache(PACK, &pack);
    let unlocked = backend
        .core
        .unlock(&torrent(PACK), &episode(2, 7))
        .await
        .unwrap();
    assert_eq!(unlocked.filename, "Show.S02E07.mkv");
    assert_eq!(torbox.account().len(), 2, "what plays stays in the account");
}

#[tokio::test]
async fn a_torrent_that_is_not_ready_never_starts_a_download() {
    let (backend, torbox) = connected().await;
    let error = backend
        .core
        .unlock(&torrent(ABSENT), &Want::default())
        .await
        .unwrap_err();
    assert_eq!((error.code, error.retryable), (Code::NotCached, false));
    assert!(torbox.account().is_empty());
    assert_eq!(torbox.asked("createtorrent"), 1);
    assert_eq!(
        backend.get("/v1/accounts").await[0]["problem"],
        Value::Null,
        "the account is fine"
    );
}

#[tokio::test]
async fn the_account_is_cleaned_after_a_failure_but_not_of_what_the_user_added() {
    let (backend, torbox) = connected().await;
    torbox.cache(PACK, &[("Show.S01E01.mkv", 1), ("Show.S01E02.mkv", 1)]);
    let error = backend
        .core
        .unlock(&torrent(PACK), &episode(5, 1))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::FileNotFound);
    assert!(torbox.account().is_empty(), "removed");

    torbox.own(77, PACK);
    let error = backend
        .core
        .unlock(&torrent(PACK), &episode(5, 1))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::FileNotFound);
    assert_eq!(torbox.account(), [77], "it was there before us");

    torbox.cache(READY, &[("Movie.mkv", 1)]);
    torbox.fail("requestdl", 503, "DOWNLOAD_SERVER_OFFLINE");
    let error = backend
        .core
        .unlock(&torrent(READY), &Want::default())
        .await
        .unwrap_err();
    assert_eq!((error.code, error.retryable), (Code::UpstreamError, true));
    assert_eq!(torbox.account(), [77]);
}

#[tokio::test]
async fn every_refusal_has_a_clear_code() {
    let (backend, torbox) = connected().await;
    torbox.cache(READY, &[("Movie.mkv", 1)]);
    for (status, error, code) in [
        (403, "ITEM_NOT_ALLOWED", Code::SourceRefused),
        (400, "BOZO_TORRENT", Code::SourceRefused),
        (429, "MONTHLY_LIMIT", Code::AccountLimitReached),
        (429, "ACTIVE_LIMIT", Code::AccountLimitReached),
        (422, "VALIDATION_ERROR", Code::UpstreamError),
        (400, "DOWNLOAD_TOO_LARGE", Code::SourceRefused),
    ] {
        torbox.fail("createtorrent", status, error);
        let before = torbox.asked("createtorrent");
        let got = backend
            .core
            .unlock(&torrent(READY), &Want::default())
            .await
            .unwrap_err();
        assert_eq!(got.code, code, "{error}");
        assert!(!got.retryable, "{error}");
        assert_eq!(
            torbox.asked("createtorrent") - before,
            1,
            "{error}: asked once"
        );
    }
}

#[tokio::test]
async fn a_dead_key_is_not_tried_again_and_again() {
    let (backend, torbox) = connected().await;
    torbox.fail("torrents", 401, "BAD_TOKEN");
    for _ in 0..20 {
        let error = backend
            .core
            .unlock(&torrent(READY), &Want::default())
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.retryable),
            (Code::AccountKeyInvalid, false)
        );
    }
    assert_eq!(torbox.asked("createtorrent"), 1);
    assert_eq!(
        backend.get("/v1/accounts").await[0]["problem"],
        "account_key_invalid"
    );

    // Giving the key again is enough to start over.
    torbox.repair();
    torbox.cache(READY, &[("Movie.mkv", 1)]);
    connect(&backend, KEY).await;
    backend
        .core
        .unlock(&torrent(READY), &Want::default())
        .await
        .unwrap();
    assert_eq!(backend.get("/v1/accounts").await[0]["problem"], Value::Null);
}

#[tokio::test]
async fn sources_tell_which_torrents_are_ready() {
    let (backend, torbox) = connected().await;
    torbox.cache(READY, &[("Movie.mkv", 1)]);
    let fake = FakeAddon::start(manifest("one")).await;
    let list = json!({"streams": [
        {"infoHash": ABSENT, "name": "a"}, {"infoHash": READY, "name": "b"},
        {"url": "https://cdn.example/a.mkv"},
    ]});
    fake.set("/stream/movie/tt1.json", Answer::Json(list));
    backend.add(&fake.link).await;
    let received = messages(backend.request_get("/v1/streams/movie/tt1")).await;
    let sources = received[1].1["sources"].as_array().unwrap();
    let ready: Vec<_> = sources
        .iter()
        .map(|s| (&s["ready"], &s["obstacle"]))
        .collect();
    let none = &Value::Null;
    assert_eq!(
        ready,
        [
            (&json!(false), none),
            (&json!(true), none),
            (&json!(true), none)
        ]
    );

    // When the service cannot tell, the sources still come.
    torbox.fail("checkcached", 500, "UNKNOWN_ERROR");
    backend
        .add(&FakeAddon::start(manifest("two")).await.link)
        .await;
    let received = messages(backend.request_get("/v1/streams/movie/tt1")).await;
    let found = received
        .iter()
        .find(|(_, m)| m["addon_name"] == "Addon one")
        .unwrap();
    assert_eq!(found.1["sources"].as_array().unwrap().len(), 3);
    assert_eq!(found.1["sources"][0]["ready"], Value::Null);
}
