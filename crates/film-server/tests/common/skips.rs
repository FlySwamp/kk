//! IntroDB, AniSkip and the anime id service on this machine, whose answers the test decides.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use url::Url;

use super::fake::Answer;

#[derive(Clone)]
pub struct FakeSkips {
    pub url: Url,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl FakeSkips {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let skips = Self {
            url: Url::parse(&url).unwrap(),
            answers: Arc::default(),
            asked: Arc::default(),
        };
        let router = Router::new().fallback(answer).with_state(skips.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        skips
    }

    /// `path` with its query, except for AniSkip whose query never changes. Unset paths give 404.
    pub fn set(&self, path: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(path.to_owned(), answer);
    }

    /// Every request so far.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

async fn answer(State(skips): State<FakeSkips>, request: Request) -> Response {
    let uri = request.uri();
    let path = match uri.path_and_query() {
        Some(full) if !uri.path().starts_with("/v2/") => full.as_str(),
        _ => uri.path(),
    };
    skips.asked.lock().unwrap().push(path.to_owned());
    let answer = skips.answers.lock().unwrap().get(path).cloned();
    match answer {
        Some(Answer::Json(value)) => axum::Json(value).into_response(),
        Some(Answer::Status(code)) => StatusCode::from_u16(code).unwrap().into_response(),
        Some(Answer::Never) => std::future::pending().await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
