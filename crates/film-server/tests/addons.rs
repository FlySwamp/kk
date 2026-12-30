#![allow(clippy::unwrap_used)]

mod common;

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn ids(backend: &Backend) -> Vec<String> {
    let list = backend.get("/v1/addons").await;
    let addons = list.as_array().unwrap();
    for (n, addon) in addons.iter().enumerate() {
        assert_eq!(addon["position"], n);
    }
    addons
        .iter()
        .map(|a| a["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn an_addon_says_whether_it_has_a_page_of_options() {
    let mut about = manifest("one");
    about["behaviorHints"] = json!({ "configurable": true });
    let fake = FakeAddon::start(about).await;
    let backend = Backend::start().await;
    let (_, added) = backend.add(&fake.link).await;
    assert_eq!(added["configurable"], true);
}

#[tokio::test]
async fn an_addon_is_added_kept_after_a_restart_and_removed() {
    let fake = FakeAddon::start(manifest("one")).await;
    let backend = Backend::start().await;
    let (status, added) = backend.add(&fake.link).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["name"], "Addon one");
    assert_eq!(
        added["resources"],
        json!(["catalog", "meta", "stream", "subtitles"])
    );
    assert!(!added.to_string().contains(&fake.key));
    assert_eq!(added["configurable"], false);

    let (_, again) = backend.add(&format!(" {} ", fake.link)).await;
    assert_eq!(again["id"], added["id"], "the same link twice is one addon");

    let backend = backend.restart().await;
    assert_eq!(backend.get("/v1/addons").await, json!([added]));

    let path = format!("/v1/addons/{}", added["id"].as_str().unwrap());
    let (status, _) = backend.call(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = backend.call(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    assert_eq!(backend.get("/v1/addons").await, json!([]));
}

#[tokio::test]
async fn the_same_link_sent_many_times_at_once_is_one_addon() {
    let fake = FakeAddon::start(manifest("one")).await;
    let backend = Backend::start().await;
    let all = futures::future::join_all((0..8).map(|_| backend.add(&fake.link))).await;
    for (status, addon) in &all {
        assert_eq!(*status, StatusCode::OK);
        assert_eq!(addon["id"], all[0].1["id"]);
    }
    assert_eq!(ids(&backend).await.len(), 1);
}

#[tokio::test]
async fn order_and_switch_are_kept() {
    let backend = Backend::start().await;
    let mut added = Vec::new();
    for name in ["a", "b", "c"] {
        let fake = FakeAddon::start(manifest(name)).await;
        let (_, addon) = backend.add(&fake.link).await;
        added.push(addon["id"].as_str().unwrap().to_owned());
    }
    let [a, b, c] = [&added[0], &added[1], &added[2]];
    let patch = async |id: &str, body: Value| {
        let path = format!("/v1/addons/{id}");
        let (status, addon) = backend.call(Method::PATCH, &path, body).await;
        assert_eq!(status, StatusCode::OK, "{addon}");
        addon
    };
    assert_eq!(patch(c, json!({"position": 0})).await["position"], 0);
    assert_eq!(ids(&backend).await, [c, a, b].map(String::clone));
    patch(c, json!({"position": 99, "enabled": false})).await;
    assert_eq!(ids(&backend).await, [a, b, c].map(String::clone));
    let backend = backend.restart().await;
    let list = backend.get("/v1/addons").await;
    assert_eq!(list[0]["enabled"], true);
    assert_eq!(list[2]["enabled"], false);
}

#[tokio::test]
async fn links_that_are_not_usable_addons_are_refused() {
    let backend = Backend::start().await;
    let mut to_configure = manifest("conf");
    to_configure["behaviorHints"] = json!({"configurable": true, "configurationRequired": true});
    for (answer, code) in [
        (Answer::Json(to_configure), "addon_needs_configuration"),
        (Answer::Json(json!({"hello": "world"})), "addon_invalid"),
        (Answer::Text("<html>welcome</html>"), "addon_invalid"),
        (Answer::Status(404), "addon_invalid"),
        (Answer::Status(403), "upstream_error"),
    ] {
        let fake = FakeAddon::start(json!({})).await;
        fake.set("/manifest.json", answer);
        let (status, body) = backend.add(&fake.link).await;
        assert!(!status.is_success());
        assert_eq!(body["code"], code, "{body}");
        assert!(!body.to_string().contains(&fake.key));
    }
    let (status, body) = backend.add("http://public.example/KEY/manifest.json").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "addon_invalid");
    let wrong_field = json!({"url": "x"});
    let (status, body) = backend.call(Method::POST, "/v1/addons", wrong_field).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_request");
    assert_eq!(backend.get("/v1/addons").await, json!([]));
}

#[tokio::test]
async fn refresh_reads_the_manifest_again_and_a_breakdown_is_reported() {
    let fake = FakeAddon::start(manifest("one")).await;
    let backend = Backend::start().await;
    let (_, addon) = backend.add(&fake.link).await;
    let path = format!("/v1/addons/{}/refresh", addon["id"].as_str().unwrap());

    fake.set("/manifest.json", Answer::Json(manifest("two")));
    let (_, addon) = backend.call(Method::POST, &path, Value::Null).await;
    assert_eq!(addon["name"], "Addon two");

    fake.set("/manifest.json", Answer::Status(403));
    let (status, body) = backend.call(Method::POST, &path, Value::Null).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["code"], "upstream_error");
    let list = backend.get("/v1/addons").await;
    assert_eq!(list[0]["problem"], "upstream_error");
    assert_eq!(list[0]["name"], "Addon two", "the old description stays");

    fake.set("/manifest.json", Answer::Json(manifest("two")));
    backend.call(Method::POST, &path, Value::Null).await;
    assert_eq!(backend.get("/v1/addons").await[0]["problem"], Value::Null);
}

#[tokio::test]
async fn the_link_can_be_replaced() {
    let old = FakeAddon::start(manifest("old")).await;
    let new = FakeAddon::start(manifest("new")).await;
    let backend = Backend::start().await;
    let (_, before) = backend.add(&old.link).await;
    let path = format!("/v1/addons/{}", before["id"].as_str().unwrap());
    let link = json!({"link": new.link});
    let (_, after) = backend.call(Method::PATCH, &path, link).await;
    assert_eq!(after["id"], before["id"]);
    assert_eq!(after["name"], "Addon new");
}

#[tokio::test]
async fn an_idempotency_key_gives_the_first_answer_again() {
    let one = FakeAddon::start(manifest("one")).await;
    let two = FakeAddon::start(manifest("two")).await;
    let backend = Backend::start().await;
    let post = async |key: &str, fake: &FakeAddon| {
        backend
            .request(Method::POST, "/v1/addons")
            .header("idempotency-key", key)
            .json(&json!({ "link": fake.link }))
            .send()
            .await
            .unwrap()
    };
    let first: Value = post("k1", &one).await.json().await.unwrap();
    let (a, b) = futures::join!(post("k1", &two), post("k1", &two));
    assert_eq!(a.json::<Value>().await.unwrap(), first);
    assert_eq!(b.json::<Value>().await.unwrap(), first);
    assert_eq!(ids(&backend).await.len(), 1);

    two.set("/manifest.json", Answer::Status(403));
    assert_eq!(post("k2", &two).await.status(), StatusCode::BAD_GATEWAY);
    two.set("/manifest.json", Answer::Json(manifest("two")));
    let retried = post("k2", &two).await;
    assert_eq!(retried.status(), StatusCode::OK, "a failure is not kept");
}
