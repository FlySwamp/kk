#![allow(clippy::unwrap_used)]

mod common;

use common::Backend;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn change(backend: &Backend, changes: Value) -> (StatusCode, Value) {
    backend.call(Method::PATCH, "/v1/settings", changes).await
}

#[tokio::test]
async fn settings_are_described_changed_kept_and_reset() {
    let backend = Backend::start().await;
    let described = backend.get("/v1/settings/schema").await;
    let values = backend.get("/v1/settings").await;
    let described = described.as_array().unwrap();
    for setting in described {
        let id = setting["id"].as_str().unwrap();
        assert_eq!(values[id], setting["default"], "{id}");
        assert!(setting["kind"].is_string() && setting["group"].is_string());
    }
    assert_eq!(values.as_object().unwrap().len(), described.len());

    let changes = json!({"playback.hdr": false, "playback.audio_languages": ["FR-fr", "en"]});
    let (status, values) = change(&backend, changes).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(values["playback.audio_languages"], json!(["fr-FR", "en"]));
    let backend = backend.restart().await;
    assert_eq!(backend.get("/v1/settings").await, values);
    let (_, values) = change(&backend, json!({"playback.hdr": null})).await;
    assert_eq!(values["playback.hdr"], true);
}

#[tokio::test]
async fn one_wrong_value_changes_nothing_and_is_named() {
    let backend = Backend::start().await;
    for (name, value) in [
        ("playback.tries", json!(99)),
        ("zzz.unknown", json!(1)),
        ("zzz.unknown", Value::Null),
    ] {
        let mut changes = json!({"playback.hdr": false});
        changes[name] = value;
        let (status, error) = change(&backend, changes).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error["message"].as_str().unwrap().contains(name), "{error}");
        assert_eq!(backend.get("/v1/settings").await["playback.hdr"], true);
    }
}

#[tokio::test]
async fn a_setting_of_another_version_is_ignored() {
    let backend = Backend::start().await;
    for (id, value) in [
        ("old.setting", "1"),
        ("playback.tries", "\"many\""),
        ("playback.hdr", "{broken"),
        ("home.show_unreleased", "true"),
    ] {
        sqlx::query("INSERT INTO settings (id, value, updated_at) VALUES (?, ?, 0)")
            .bind(id)
            .bind(value)
            .execute(backend.core.db.writer())
            .await
            .unwrap();
    }
    let backend = backend.restart().await;
    let values = backend.get("/v1/settings").await;
    assert_eq!(values["playback.tries"], 5);
    assert_eq!(values["playback.hdr"], true);
    assert_eq!(values["home.show_unreleased"], true);
    assert!(values.get("old.setting").is_none());
}

#[tokio::test]
async fn an_interface_keeps_what_it_wants() {
    let backend = Backend::start().await;
    let path = "/v1/client-state/pc/theme";
    let missing = backend.call(Method::GET, path, Value::Null).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    for value in [json!({"accent": "#f00", "rows": [1, 2]}), json!("dark")] {
        let (status, _) = backend.call(Method::PUT, path, value.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(backend.get(path).await, value);
    }
    let big = json!("x".repeat(65 * 1024));
    let (status, error) = backend.call(Method::PUT, path, big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error["code"], "too_large");
    let backend = backend.restart().await;
    assert_eq!(backend.get(path).await, "dark");
    backend.call(Method::DELETE, path, Value::Null).await;
    let gone = backend.call(Method::GET, path, Value::Null).await;
    assert_eq!(gone.0, StatusCode::NOT_FOUND);
}
