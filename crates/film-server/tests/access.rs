#![allow(clippy::unwrap_used)]

mod common;

use common::{Backend, ORIGIN};
use futures::StreamExt;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[test]
fn the_contract_file_is_up_to_date() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../openapi.json");
    let saved = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    assert!(
        saved == film_server::api::contract().unwrap(),
        "the API changed: run `cargo run -p film-server -- openapi > openapi.json`"
    );
}

#[tokio::test]
async fn only_health_is_open_without_a_token() {
    let backend = Backend::start().await;
    let health = backend
        .bare(Method::GET, "/v1/health")
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    for (path, token) in [
        ("/v1/events", None),
        ("/v1/events", Some("wrong")),
        ("/v1/events", Some("")),
        ("/v1/unknown", None),
        ("/", None),
    ] {
        let mut request = backend.bare(Method::GET, path);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        let id = response.headers()["x-request-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "unauthorized");
        assert_eq!(body["request_id"], json!(id));
        assert_eq!(body["retryable"], false);
    }
}

#[tokio::test]
async fn unknown_routes_and_methods_use_the_common_error() {
    let backend = Backend::start().await;
    for (method, path) in [(Method::GET, "/v1/nope"), (Method::DELETE, "/v1/events")] {
        let (status, body) = backend.call(method, path, Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["code"], "not_found");
    }
}

#[tokio::test]
async fn only_listed_origins_are_accepted() {
    let backend = Backend::start().await;
    let from = |origin: &'static str| {
        backend
            .request(Method::GET, "/v1/health")
            .header("origin", origin)
    };

    let ours = from(ORIGIN).send().await.unwrap();
    assert_eq!(ours.status(), StatusCode::OK);
    assert_eq!(ours.headers()["access-control-allow-origin"], ORIGIN);

    let other = from("http://evil.example").send().await.unwrap();
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    assert!(!other.headers().contains_key("access-control-allow-origin"));
    let body: Value = other.json().await.unwrap();
    assert_eq!(body["code"], "forbidden_origin");

    let preflight = backend
        .bare(Method::OPTIONS, "/v1/events")
        .header("origin", ORIGIN)
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "authorization")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::OK);
    assert_eq!(preflight.headers()["access-control-allow-origin"], ORIGIN);
}

#[tokio::test]
async fn events_start_with_a_resync_and_end_with_the_backend() {
    let backend = Backend::start().await;
    let response = backend
        .request(Method::GET, "/v1/events")
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first, "data: {\"type\":\"resync\"}\n\n");
    let token = backend.token.clone();
    // An open event stream does not hold the shutdown back.
    let start = std::time::Instant::now();
    let backend = backend.restart().await;
    assert!(start.elapsed().as_secs() < 5);
    assert_eq!(backend.token, token, "the token survives a restart");
}

#[tokio::test]
async fn listening_to_the_network_must_be_asked_for() {
    // Reserved for documentation, so no machine has it: really listening to the network would make
    // Windows ask the user about its firewall at each new build of this test.
    let outside = "192.0.2.1:0".parse().unwrap();
    let error = film_server::bind(outside, false).await.unwrap_err();
    assert!(error.message.contains("--allow-network"), "{error}");
    let error = film_server::bind(outside, true).await.unwrap_err();
    assert!(error.message.contains("cannot listen on"), "{error}");
}

#[tokio::test]
async fn a_busy_port_is_explained() {
    let first = film_server::bind("127.0.0.1:0".parse().unwrap(), false)
        .await
        .unwrap();
    let error = film_server::bind(first.local_addr().unwrap(), false)
        .await
        .unwrap_err();
    assert!(error.message.contains("already used"), "{error}");
}

#[tokio::test]
async fn a_database_made_with_another_key_is_refused() {
    use film_core::Core;
    use film_core::error::Code;
    use film_core::storage::secret::Vault;
    let dir = tempfile::tempdir().unwrap();
    Core::open(dir.path(), Vault::from_key(&[1; 32]))
        .await
        .unwrap();
    let error = Core::open(dir.path(), Vault::from_key(&[2; 32]))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::KeyUnavailable);
}
