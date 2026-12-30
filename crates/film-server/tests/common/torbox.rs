//! A TorBox on this machine. Its answers copy the examples of https://api.torbox.app/openapi.json.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use url::Url;

pub const KEY: &str = "torbox-key-0123456789";
/// Any date in the past: a torrent the user added long ago.
pub const LONG_AGO: &str = "2020-01-01T00:00:00Z";

#[derive(Default)]
struct Inside {
    /// Hash to files: `(name, size)`.
    cached: HashMap<String, Vec<(String, u64)>>,
    /// Torrents of the account: id and date.
    account: HashMap<i64, (String, String)>,
    asked: Vec<String>,
    /// `(part of the path, status, error code)`: answered instead of the real thing.
    failure: Option<(&'static str, u16, &'static str)>,
    links: HashMap<String, String>,
    wait: std::time::Duration,
}

#[derive(Clone)]
pub struct FakeTorbox {
    pub url: Url,
    inside: Arc<Mutex<Inside>>,
}

impl FakeTorbox {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let torbox = Self {
            url: Url::parse(&url).unwrap(),
            inside: Arc::default(),
        };
        let router = Router::new().fallback(answer).with_state(torbox.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        torbox
    }

    /// Makes a torrent ready to play.
    pub fn cache(&self, hash: &str, files: &[(&str, u64)]) {
        let files = files.iter().map(|(name, size)| ((*name).to_owned(), *size));
        let mut inside = self.inside.lock().unwrap();
        inside.cached.insert(hash.to_owned(), files.collect());
    }

    /// Puts a torrent in the account, as if the user had done it.
    pub fn own(&self, id: i64, hash: &str) {
        let mut inside = self.inside.lock().unwrap();
        inside
            .account
            .insert(id, (hash.to_owned(), LONG_AGO.to_owned()));
    }

    /// Where the link of a file leads, instead of an address that does not exist.
    pub fn link(&self, file: &str, url: &str) {
        let mut inside = self.inside.lock().unwrap();
        inside.links.insert(file.to_owned(), url.to_owned());
    }

    pub fn fail(&self, path: &'static str, status: u16, error: &'static str) {
        self.inside.lock().unwrap().failure = Some((path, status, error));
    }

    /// From now on, each answer takes this long.
    pub fn slow_down(&self, wait: std::time::Duration) {
        self.inside.lock().unwrap().wait = wait;
    }

    pub fn repair(&self) {
        self.inside.lock().unwrap().failure = None;
    }

    pub fn account(&self) -> Vec<i64> {
        self.inside
            .lock()
            .unwrap()
            .account
            .keys()
            .copied()
            .collect()
    }

    /// How many requests had this in their path.
    pub fn asked(&self, path: &str) -> usize {
        let inside = self.inside.lock().unwrap();
        inside.asked.iter().filter(|p| p.contains(path)).count()
    }
}

fn error(status: u16, code: &str) -> Response {
    let body = json!({"success": false, "error": code, "detail": "Some words.", "data": null});
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn success(data: Value) -> Response {
    axum::Json(json!({"success": true, "error": null, "detail": "Fine.", "data": data}))
        .into_response()
}

async fn answer(State(torbox): State<FakeTorbox>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let query: HashMap<String, String> =
        url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let bearer = request.headers().get("authorization").cloned();
    let body = to_bytes(request.into_body(), 1_000_000).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    let wait = torbox.inside.lock().unwrap().wait;
    // What it answers is decided when the request arrives.
    let failure = torbox.inside.lock().unwrap().failure;
    tokio::time::sleep(wait).await;
    let mut inside = torbox.inside.lock().unwrap();
    inside.asked.push(path.clone());
    if let Some((part, status, code)) = failure
        && path.contains(part)
    {
        return error(status, code);
    }
    if bearer.is_none_or(|value| value != format!("Bearer {KEY}")) {
        return error(401, "BAD_TOKEN");
    }
    let item = |inside: &Inside, id: i64| {
        let (hash, created_at) = inside.account.get(&id)?;
        let cached = inside.cached.get(hash)?.iter().enumerate();
        let files: Vec<_> = cached
            .map(|(n, (name, size))| {
                json!({"id": n, "name": name, "size": size, "mimetype": "application/octet-stream",
                       "short_name": name.rsplit('/').next(), "absolute_path": name})
            })
            .collect();
        Some(json!({"id": id, "hash": hash, "created_at": created_at, "files": files}))
    };
    match path.as_str() {
        "/v1/api/user/me" => success(json!({
            "id": 1, "email": "user@example.com", "plan": 1, "premium_expires_at": "2030-01-01T00:00:00Z"
        })),
        "/v1/api/torrents/checkcached" => {
            let asked: Value = serde_json::from_str(&body).unwrap();
            let hashes = asked["hashes"].as_array().unwrap().iter();
            let found =
                hashes.filter_map(|h| h.as_str().filter(|h| inside.cached.contains_key(*h)));
            success(
                found
                    .map(|h| (h.to_owned(), json!({"hash": h, "size": 1})))
                    .collect(),
            )
        }
        "/v1/api/torrents/createtorrent" => {
            assert!(
                body.contains("name=\"add_only_if_cached\"\r\n\r\ntrue"),
                "{body}"
            );
            let hash = body.split("btih:").nth(1).unwrap()[..40].to_owned();
            if !inside.cached.contains_key(&hash) {
                return error(404, "DOWNLOAD_NOT_CACHED");
            }
            let known = inside
                .account
                .iter()
                .find(|(_, (h, _))| *h == hash)
                .map(|(id, _)| *id);
            let id = known.unwrap_or(1000 + inside.account.len() as i64);
            let now = chrono::Utc::now().to_rfc3339();
            inside.account.entry(id).or_insert((hash.clone(), now));
            let details = item(&inside, id);
            success(json!({"hash": hash, "torrent_id": id, "auth_id": "x", "details": details}))
        }
        "/v1/api/torrents/myitem" => match item(&inside, query["id"].parse().unwrap()) {
            Some(item) => success(item),
            None => error(404, "ITEM_NOT_FOUND"),
        },
        "/v1/api/torrents/requestdl" => {
            assert_eq!(query["token"], KEY);
            let id: i64 = query["torrent_id"].parse().unwrap();
            let n: usize = query["file_id"].parse().unwrap();
            let name = &inside.cached[&inside.account[&id].0][n].0;
            let default = format!("https://cdn.example/{name}?signature=abc");
            success(json!(inside.links.get(name).unwrap_or(&default)))
        }
        "/v1/api/torrents/controltorrent" => {
            let asked: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(asked["operation"], "delete");
            inside
                .account
                .remove(&asked["torrent_id"].as_i64().unwrap());
            success(Value::Null)
        }
        _ => error(404, "ENDPOINT_NOT_FOUND"),
    }
}
