#![allow(clippy::unwrap_used)]

mod common;

use common::fake::{Answer, FakeAddon, manifest};
use common::tmdb::{FakeTmdb, KEY, TOKEN, movie};
use common::{Backend, messages};
use film_core::services::tmdb::Details;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn backend() -> (Backend, FakeTmdb) {
    let tmdb = FakeTmdb::start().await;
    let url = tmdb.url.clone();
    let backend = Backend::start_with(|core| core.tuning.tmdb = url.clone()).await;
    (backend, tmdb)
}

async fn connect(backend: &Backend, key: &str) -> (StatusCode, Value) {
    let body = json!({ "key": key });
    backend.call(Method::PUT, "/v1/accounts/tmdb", body).await
}

async fn connected() -> (Backend, FakeTmdb) {
    let (backend, tmdb) = backend().await;
    let (status, account) = connect(&backend, KEY).await;
    assert_eq!(status, StatusCode::OK, "{account}");
    (backend, tmdb)
}

/// An addon that knows one movie, `tt0000001`.
async fn addon(backend: &Backend) -> FakeAddon {
    let fake = FakeAddon::start(manifest("one")).await;
    let meta = json!({"meta": {
        "id": "tt0000001", "type": "movie", "name": "From the addon",
        "links": [
            {"name": "Addon Actor", "category": "Cast", "url": "stremio:///search?search=a"},
            {"name": "Addon Director", "category": "Directors", "url": "stremio:///search?search=d"},
        ],
    }});
    fake.set("/meta/movie/tt0000001.json", Answer::Json(meta));
    backend.add(&fake.link).await;
    fake
}

fn ids(list: &[Details]) -> Vec<&str> {
    list.iter().map(|d| d.title.id.as_str()).collect()
}

async fn tmdb_account(backend: &Backend) -> Value {
    backend.get("/v1/accounts").await[4].clone()
}

#[tokio::test]
async fn both_kinds_of_key_connect_and_neither_is_ever_shown() {
    let (backend, _tmdb) = backend().await;
    let wrong = "f".repeat(32);
    let (status, refusal) = connect(&backend, &wrong).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refusal["code"], "account_key_invalid");
    assert!(!refusal.to_string().contains(&wrong));
    assert_eq!(tmdb_account(&backend).await["connected"], false);

    for key in [KEY, TOKEN] {
        let (status, account) = connect(&backend, key).await;
        assert_eq!(status, StatusCode::OK, "{account}");
        assert_eq!(account["kind"], "metadata");
        assert_eq!(account["expires_at"], Value::Null);
        assert!(!account.to_string().contains(key));
        assert!(!backend.get("/v1/accounts").await.to_string().contains(key));
        for entry in std::fs::read_dir(backend.dir.path()).unwrap() {
            // The folder of backups, and the shared memory file that Windows locks.
            let Ok(bytes) = std::fs::read(entry.unwrap().path()) else {
                continue;
            };
            assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()));
        }
    }
}

#[tokio::test]
async fn a_title_is_completed_from_its_imdb_id() {
    let (backend, tmdb) = connected().await;
    let more = backend.get("/v1/meta/movie/tt0000001/more").await;
    assert_eq!(more["from_tmdb"], true);
    assert_eq!(more["imdb_id"], "tt0000001");
    assert_eq!(more["tmdb_id"], 1);
    assert_eq!(more["original_language"], "ja");
    assert_eq!(more["certification"], "PG-13");
    assert_eq!(more["keywords"], json!(["dream"]));
    assert_eq!(more["directors"], json!(["Someone"]));
    assert_eq!(more["cast"][0]["character"], "Hero");
    assert_eq!(
        more["cast"][0]["photo"],
        "https://image.tmdb.org/t/p/w185/face.jpg"
    );
    // Recommendations first, then similar ones, each once.
    let similar: Vec<_> = (0..3).map(|n| more["similar"][n]["id"].clone()).collect();
    assert_eq!(similar, ["tt0000003", "tt0000002", "tt0000004"]);
    assert_eq!(more["similar"][0]["genres"], json!(["Sci-Fi"]));

    let details = backend.core.tmdb_details("movie", "tmdb:1").await.unwrap();
    assert_eq!(details.unwrap().title.id, "tt0000001");
    for unknown in ["tt9999999", "tmdb:99", "kitsu:1", "tt1/../x"] {
        let found = backend.core.tmdb_details("movie", unknown).await.unwrap();
        assert_eq!(found, None, "{unknown}");
    }
    assert!(tmdb.requests().iter().all(|r| !r.contains("..")));
}

#[tokio::test]
async fn one_broken_related_title_does_not_spoil_the_list() {
    let (backend, tmdb) = connected().await;
    tmdb.set("/3/movie/2", json!("broken"));
    let related = backend.core.tmdb_related("movie", "tt0000001").await;
    assert_eq!(ids(&related.unwrap()), ["tt0000003", "tt0000004"]);
}

#[tokio::test]
async fn trending_and_genres_are_lists_without_adult_titles() {
    let (backend, tmdb) = connected().await;
    let trending = backend.core.tmdb_trending("movie").await.unwrap();
    assert_eq!(ids(&trending), ["tt0000002", "tt0000001"]);
    let by_genre = backend.core.tmdb_by_genre("movie", "Sci-Fi").await;
    assert_eq!(ids(&by_genre.unwrap()), ["tt0000002", "tt0000001"]);
    let discover = tmdb.requests().into_iter();
    let mut discover = discover.filter(|r| r.starts_with("/3/discover/movie?"));
    assert!(discover.next_back().unwrap().contains("with_genres=878&"));
    let none = backend.core.tmdb_by_genre("movie", "Polka").await.unwrap();
    assert!(none.is_empty());
}

#[tokio::test]
async fn what_was_read_is_not_asked_again_until_the_account_changes() {
    let (backend, tmdb) = connected().await;
    let ask = async || {
        backend.get("/v1/meta/movie/tt0000001/more").await;
        backend.core.tmdb_trending("movie").await.unwrap();
        backend.core.tmdb_by_genre("movie", "Sci-Fi").await.unwrap();
    };
    ask().await;
    let before = tmdb.requests().len();
    ask().await;
    assert_eq!(tmdb.requests().len(), before);

    connect(&backend, TOKEN).await;
    ask().await;
    assert_eq!(tmdb.asked("/3/movie/1"), 2);
}

#[tokio::test]
async fn without_an_account_the_addon_answers() {
    let (backend, tmdb) = backend().await;
    addon(&backend).await;
    assert!(!backend.core.has_tmdb().await.unwrap());
    let related = backend.core.tmdb_related("movie", "tt0000001").await;
    assert!(related.unwrap().is_empty());
    assert!(
        backend
            .core
            .tmdb_trending("movie")
            .await
            .unwrap()
            .is_empty()
    );
    let by_genre = backend.core.tmdb_by_genre("movie", "Sci-Fi").await;
    assert!(by_genre.unwrap().is_empty());

    let more = backend.get("/v1/meta/movie/tt0000001/more").await;
    assert_eq!(more["from_tmdb"], false);
    assert_eq!(more["imdb_id"], "tt0000001");
    assert_eq!(more["cast"][0]["name"], "Addon Actor");
    assert_eq!(more["cast"][0]["photo"], Value::Null);
    assert_eq!(more["directors"], json!(["Addon Director"]));
    assert_eq!(more["similar"], json!([]));
    assert!(tmdb.requests().is_empty());

    let (status, _) = backend
        .call(Method::GET, "/v1/meta/movie/tt5/more", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_failing_tmdb_leaves_the_page_to_the_addon() {
    let (backend, tmdb) = connected().await;
    addon(&backend).await;
    tmdb.fail(500);
    let more = backend.get("/v1/meta/movie/tt0000001/more").await;
    assert_eq!(more["from_tmdb"], false);
    assert_eq!(more["directors"], json!(["Addon Director"]));
    assert_eq!(tmdb_account(&backend).await["problem"], "upstream_error");
}

#[tokio::test]
async fn a_key_refused_later_is_said_and_left_alone() {
    let (backend, tmdb) = connected().await;
    addon(&backend).await;
    tmdb.fail(401);
    let more = backend.get("/v1/meta/movie/tt0000001/more").await;
    assert_eq!(more["from_tmdb"], false);
    let account = tmdb_account(&backend).await;
    assert_eq!(account["problem"], "account_key_invalid");
    assert!(!backend.core.has_tmdb().await.unwrap());

    let before = tmdb.requests().len();
    backend.get("/v1/meta/movie/tt0000001/more").await;
    assert!(backend.core.tmdb_trending("movie").await.is_err());
    assert_eq!(tmdb.requests().len(), before);
}

#[tokio::test]
async fn tmdb_is_not_a_debrid_service() {
    let (backend, tmdb) = connected().await;
    tmdb.set("/3/movie/1", movie(1, &[], &[]));
    let fake = addon(&backend).await;
    let streams = json!({"streams": [{"infoHash": "a".repeat(40), "name": "1080p"}]});
    fake.set("/stream/movie/tt0000001.json", Answer::Json(streams));
    assert_eq!(backend.core.debrid().await.unwrap(), None);
    let received = messages(backend.request_get("/v1/streams/movie/tt0000001")).await;
    assert_eq!(received[1].1["sources"][0]["obstacle"], "needs_debrid");
}
