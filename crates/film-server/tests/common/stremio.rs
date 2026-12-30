//! The API of Stremio on this machine, with one account.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use url::Url;

pub const EMAIL: &str = "someone-private@example.com";
pub const PASSWORD: &str = "stremio-password-0123456789";
pub const AUTH_KEY: &str = "stremio-auth-key-0123456789";

#[derive(Default)]
struct Inside {
    items: Vec<Value>,
    addons: Vec<Value>,
    logouts: usize,
    down: bool,
}

#[derive(Clone)]
pub struct FakeStremio {
    pub url: Url,
    inside: Arc<Mutex<Inside>>,
}

impl FakeStremio {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let fake = Self {
            url: url.parse().unwrap(),
            inside: Arc::default(),
        };
        let router = Router::new()
            .route("/api/{method}", post(answer))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        fake
    }

    pub fn set_items(&self, items: Vec<Value>) {
        self.inside.lock().unwrap().items = items;
    }

    /// `(link, name of the manifest)`, in order.
    pub fn set_addons(&self, addons: &[(&str, &str)]) {
        let addons = addons.iter().map(|(link, name)| {
            json!({"transportUrl": link, "manifest": {"id": name, "name": name}, "flags": {}})
        });
        self.inside.lock().unwrap().addons = addons.collect();
    }

    pub fn logouts(&self) -> usize {
        self.inside.lock().unwrap().logouts
    }

    /// From now on, the library cannot be read.
    pub fn go_down(&self) {
        self.inside.lock().unwrap().down = true;
    }
}

fn error(code: u64, message: &str) -> Response {
    axum::Json(json!({"error": {"code": code, "message": message}})).into_response()
}

async fn answer(
    State(fake): State<FakeStremio>,
    Path(method): Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut inside = fake.inside.lock().unwrap();
    if method != "login" && body["authKey"] != AUTH_KEY {
        return error(1, "Session does not exist");
    }
    let result = match method.as_str() {
        "login" => {
            if body["type"] != "Login" || body["email"] != EMAIL || body["password"] != PASSWORD {
                return error(3, &format!("Wrong passphrase for {}", body["email"]));
            }
            json!({"authKey": AUTH_KEY, "user": {}})
        }
        "datastoreGet" => {
            if inside.down {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            assert_eq!(body["collection"], "libraryItem");
            assert_eq!(body["all"], true);
            json!(inside.items)
        }
        "addonCollectionGet" => {
            json!({"addons": inside.addons, "lastModified": "2024-01-01T00:00:00Z"})
        }
        "logout" => {
            inside.logouts += 1;
            json!({"success": true})
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    axum::Json(json!({ "result": result })).into_response()
}
