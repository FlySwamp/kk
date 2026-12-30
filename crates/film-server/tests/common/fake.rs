//! A Stremio addon on this machine, whose answers the test decides.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

#[derive(Clone)]
pub enum Answer {
    Json(Value),
    Text(&'static str),
    Status(u16),
    Slow(Duration, Value),
    Never,
    /// 429, with this `Retry-After`.
    Limited(&'static str),
}

type Shared<T> = Arc<Mutex<T>>;

#[derive(Clone)]
pub struct FakeAddon {
    /// Holds a key, as the links of real configured addons do.
    pub link: String,
    pub key: String,
    base: String,
    answers: Shared<HashMap<String, Answer>>,
    asked: Shared<Vec<String>>,
    down: Shared<bool>,
}

impl FakeAddon {
    pub async fn start(manifest: Value) -> Self {
        Self::start_on("127.0.0.1", manifest).await
    }

    /// On another address of this machine than the usual one.
    pub async fn start_on(ip: &str, manifest: Value) -> Self {
        let key = format!("KEY{}", film_core::random_id());
        let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let addon = Self {
            link: format!("{base}/debrid={key}/manifest.json"),
            base,
            key,
            answers: Shared::default(),
            asked: Shared::default(),
            down: Shared::default(),
        };
        addon.set("/manifest.json", Answer::Json(manifest));
        let router = Router::new().fallback(answer).with_state(addon.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        addon
    }

    /// `path` as in the protocol: `/stream/movie/tt1.json`.
    pub fn set(&self, path: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(path.to_owned(), answer);
    }

    /// How many times this path was requested.
    pub fn asked(&self, path: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|p| *p == path).count()
    }

    /// From now on, it only answers 503.
    pub fn go_down(&self) {
        *self.down.lock().unwrap() = true;
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}/debrid={}{path}", self.base, self.key)
    }
}

async fn answer(State(addon): State<FakeAddon>, request: Request) -> Response {
    let prefix = format!("/debrid={}", addon.key);
    let Some(path) = request.uri().path().strip_prefix(&prefix) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    addon.asked.lock().unwrap().push(path.to_owned());
    if *addon.down.lock().unwrap() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let answer = addon.answers.lock().unwrap().get(path).cloned();
    match answer {
        Some(Answer::Json(value)) => axum::Json(value).into_response(),
        Some(Answer::Text(text)) => text.into_response(),
        Some(Answer::Status(code)) => StatusCode::from_u16(code).unwrap().into_response(),
        Some(Answer::Slow(wait, value)) => {
            tokio::time::sleep(wait).await;
            axum::Json(value).into_response()
        }
        Some(Answer::Never) => std::future::pending().await,
        Some(Answer::Limited(wait)) => {
            (StatusCode::TOO_MANY_REQUESTS, [("retry-after", wait)]).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A manifest that does everything for movies and series with IMDb ids.
pub fn manifest(id: &str) -> Value {
    json!({
        "id": id,
        "version": "1.0.0",
        "name": format!("Addon {id}"),
        "types": ["movie", "series"],
        "resources": ["catalog", "meta", "stream", "subtitles"],
        "idPrefixes": ["tt"],
        "catalogs": [],
    })
}
