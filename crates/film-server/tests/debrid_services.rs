#![allow(clippy::unwrap_used)]

mod common;

use common::Backend;
use common::debrid::{FakeDebrid, KEY};
use common::torbox::{self, FakeTorbox};
use film_core::error::Code;
use film_core::services::debrid::Torrent;
use film_core::services::debrid::select::Want;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const READY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PACK: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ABSENT: &str = "cccccccccccccccccccccccccccccccccccccccc";

const SERVICES: [&str; 3] = ["real_debrid", "premiumize", "all_debrid"];

async fn started(service: &str) -> (Backend, FakeDebrid) {
    let fake = FakeDebrid::start().await;
    let url = fake.url.clone();
    let backend = Backend::start_with(|core| {
        core.tuning.realdebrid = url.clone();
        core.tuning.premiumize = url.clone();
        core.tuning.alldebrid = url.clone();
    })
    .await;
    let (status, account) = connect(&backend, service, KEY).await;
    assert_eq!(status, StatusCode::OK, "{service}: {account}");
    (backend, fake)
}

async fn connect(backend: &Backend, service: &str, key: &str) -> (StatusCode, Value) {
    let path = format!("/v1/accounts/{service}");
    let body = json!({ "key": key });
    backend.call(Method::PUT, &path, body).await
}

async fn account(backend: &Backend, service: &str) -> Value {
    let accounts = backend.get("/v1/accounts").await;
    let mut accounts = accounts.as_array().unwrap().iter();
    accounts.find(|a| a["provider"] == service).unwrap().clone()
}

fn torrent(hash: &str) -> Torrent {
    Torrent {
        hash: hash.to_owned(),
        trackers: vec!["udp://tracker.example:1".to_owned()],
    }
}

/// How each of them says "too many requests".
fn slow_down(service: &str) -> (u16, Value) {
    match service {
        "real_debrid" => (429, json!({"error": "too_many_requests", "error_code": 34})),
        "premiumize" => (
            200,
            json!({"status": "error", "message": "Slow.", "code": "rate_limit_reached"}),
        ),
        _ => (429, Value::Null),
    }
}

#[tokio::test]
async fn keys_are_checked_before_they_are_kept() {
    for service in SERVICES {
        let (backend, fake) = started(service).await;
        let kept = account(&backend, service).await;
        assert_eq!(kept["kind"], "debrid", "{service}");
        assert_eq!(kept["connected"], true, "{service}");
        assert_eq!(kept["expires_at"], 1_893_456_000_000_i64, "{service}");
        assert!(!kept.to_string().contains(KEY));

        let (status, body) = connect(&backend, service, "wrong").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{service}");
        assert_eq!(body["code"], "account_key_invalid", "{service}");
        assert!(!body.to_string().contains("wrong"), "{service}");

        fake.expire();
        let (_, body) = connect(&backend, service, KEY).await;
        assert_eq!(body["code"], "account_plan_insufficient", "{service}");
        assert_eq!(account(&backend, service).await["connected"], true);
    }
}

#[tokio::test]
async fn a_ready_torrent_gives_the_right_file_of_a_season_pack() {
    let pack: Vec<String> = (1..=10)
        .map(|n| format!("Show.S02/Show.S02E{n:02}.mkv"))
        .collect();
    let pack: Vec<_> = pack.iter().map(|name| (name.as_str(), 100)).collect();
    let want = Want {
        season: Some(2),
        episode: Some(7),
        ..Want::default()
    };
    for service in SERVICES {
        let (backend, fake) = started(service).await;
        fake.knows(PACK, true, &pack);
        let unlocked = backend.core.unlock(&torrent(PACK), &want).await;
        let unlocked = unlocked.unwrap_or_else(|error| panic!("{service}: {error:?}"));
        assert_eq!(unlocked.filename, "Show.S02E07.mkv", "{service}");
        assert_eq!(unlocked.url.host_str(), Some("cdn.example"), "{service}");
        let kept = usize::from(service != "premiumize");
        assert_eq!(fake.account().len(), kept, "{service}: what plays stays");
    }
}

#[tokio::test]
async fn a_torrent_that_is_not_ready_leaves_nothing_behind() {
    for service in SERVICES {
        let (backend, fake) = started(service).await;
        fake.knows(ABSENT, false, &[("Movie.mkv", 1)]);
        let error = backend
            .core
            .unlock(&torrent(ABSENT), &Want::default())
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.retryable),
            (Code::NotCached, false),
            "{service}"
        );
        assert!(fake.account().is_empty(), "{service}");
        assert_eq!(account(&backend, service).await["problem"], Value::Null);
    }
}

#[tokio::test]
async fn what_the_user_added_is_never_removed() {
    let (backend, fake) = started("all_debrid").await;
    fake.knows(ABSENT, false, &[]);
    fake.own(77, ABSENT);
    let error = backend
        .core
        .unlock(&torrent(ABSENT), &Want::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::NotCached);
    assert_eq!(fake.account(), [77]);
}

#[tokio::test]
async fn only_premiumize_tells_what_is_ready() {
    let hashes = [READY.to_owned(), ABSENT.to_owned()];
    for service in SERVICES {
        let (backend, fake) = started(service).await;
        fake.knows(READY, true, &[("Movie.mkv", 1)]);
        let told = backend.core.ready_torrents(&hashes).await.unwrap();
        if service == "premiumize" {
            assert_eq!(told.get(READY), Some(&true));
            assert_eq!(told.get(ABSENT), Some(&false));
        } else {
            assert!(told.is_empty(), "{service}: unknown");
        }
    }
}

#[tokio::test]
async fn too_many_requests_is_said_as_such() {
    for service in SERVICES {
        let (backend, fake) = started(service).await;
        let (status, body) = slow_down(service);
        fake.fail("/", status, body);
        let error = backend
            .core
            .unlock(&torrent(READY), &Want::default())
            .await
            .unwrap_err();
        assert_eq!(error.code, Code::UpstreamRateLimited, "{service}");
        assert!(!format!("{error:?}").contains(KEY), "{service}");
    }
}

#[tokio::test]
async fn the_next_account_is_used_when_the_first_cannot() {
    let torbox = FakeTorbox::start().await;
    let other = FakeDebrid::start().await;
    let (first, second) = (torbox.url.clone(), other.url.clone());
    let backend = Backend::start_with(|core| {
        core.tuning.torbox = first.clone();
        core.tuning.premiumize = second.clone();
        core.tuning.realdebrid = second.clone();
    })
    .await;
    connect(&backend, "torbox", torbox::KEY).await;
    connect(&backend, "premiumize", KEY).await;
    torbox.cache(READY, &[("First.mkv", 1)]);
    other.knows(READY, true, &[("Second.mkv", 1)]);
    other.knows(PACK, true, &[("Second.mkv", 1)]);
    let unlock = async |hash: &str| {
        let unlocked = backend.core.unlock(&torrent(hash), &Want::default()).await;
        unlocked.map(|unlocked| unlocked.filename)
    };

    assert_eq!(unlock(READY).await.unwrap(), "First.mkv", "in order");
    assert_eq!(unlock(PACK).await.unwrap(), "Second.mkv", "not ready");
    assert_eq!(unlock(ABSENT).await.unwrap_err().code, Code::NotCached);
    let hashes = [PACK.to_owned(), ABSENT.to_owned()];
    let told = backend.core.ready_torrents(&hashes).await.unwrap();
    assert_eq!(
        (told.get(PACK), told.get(ABSENT)),
        (Some(&true), Some(&false))
    );

    // A service that cannot say leaves the doubt open.
    connect(&backend, "real_debrid", KEY).await;
    let told = backend.core.ready_torrents(&hashes).await.unwrap();
    assert_eq!((told.get(PACK), told.get(ABSENT)), (Some(&true), None));

    torbox.fail("torrents", 429, "MONTHLY_LIMIT");
    assert_eq!(unlock(PACK).await.unwrap(), "Second.mkv", "limit reached");
    torbox.fail("torrents", 401, "BAD_TOKEN");
    assert_eq!(unlock(PACK).await.unwrap(), "Second.mkv", "key refused");
}
