//! Real-Debrid, Premiumize or AllDebrid on this machine: their paths do not collide, so one fake
//! answers for all three. The answers copy the examples of their documentation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use url::Url;

pub const KEY: &str = "debrid-key-0123456789";
const LONG_AGO: i64 = 1_577_836_800;

struct Known {
    /// `(path, size)`.
    files: Vec<(String, u64)>,
    ready: bool,
}

struct Owned {
    hash: String,
    since: i64,
    /// Real-Debrid: the file the client asked for.
    selected: Option<usize>,
}

#[derive(Default)]
struct Inside {
    known: HashMap<String, Known>,
    account: BTreeMap<u64, Owned>,
    asked: Vec<String>,
    /// `(part of the path, status, body)`: answered instead of the real thing.
    failure: Option<(&'static str, u16, Value)>,
    expired: bool,
}

#[derive(Clone)]
pub struct FakeDebrid {
    pub url: Url,
    inside: Arc<Mutex<Inside>>,
}

impl FakeDebrid {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let fake = Self {
            url: Url::parse(&url).unwrap(),
            inside: Arc::default(),
        };
        let router = Router::new().fallback(answer).with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        fake
    }

    /// A torrent the service knows, ready to play or not.
    pub fn knows(&self, hash: &str, ready: bool, files: &[(&str, u64)]) {
        let files = files.iter().map(|(name, size)| ((*name).to_owned(), *size));
        let files = files.collect();
        let known = Known { files, ready };
        let mut inside = self.inside.lock().unwrap();
        inside.known.insert(hash.to_owned(), known);
    }

    /// Puts a torrent in the account, as if the user had done it.
    pub fn own(&self, id: u64, hash: &str) {
        let owned = Owned {
            hash: hash.to_owned(),
            since: LONG_AGO,
            selected: None,
        };
        self.inside.lock().unwrap().account.insert(id, owned);
    }

    pub fn expire(&self) {
        self.inside.lock().unwrap().expired = true;
    }

    pub fn fail(&self, path: &'static str, status: u16, body: Value) {
        self.inside.lock().unwrap().failure = Some((path, status, body));
    }

    pub fn repair(&self) {
        self.inside.lock().unwrap().failure = None;
    }

    pub fn account(&self) -> Vec<u64> {
        let inside = self.inside.lock().unwrap();
        inside.account.keys().copied().collect()
    }

    /// How many requests had this in their path.
    pub fn asked(&self, path: &str) -> usize {
        let inside = self.inside.lock().unwrap();
        inside.asked.iter().filter(|p| p.contains(path)).count()
    }
}

fn reply(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn hash_of(magnet: &str) -> String {
    magnet.split("btih:").nth(1).unwrap()[..40].to_owned()
}

impl Inside {
    /// The torrent of this magnet, added to the account.
    fn add(&mut self, hash: String) -> u64 {
        let id = 1000 + self.account.len() as u64;
        let owned = Owned {
            hash,
            since: chrono::Utc::now().timestamp(),
            selected: None,
        };
        self.account.insert(id, owned);
        id
    }
}

async fn answer(State(fake): State<FakeDebrid>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let bearer = request.headers().get("authorization").cloned();
    let body = to_bytes(request.into_body(), 1_000_000).await.unwrap();
    let fields: Vec<(String, String)> = url::form_urlencoded::parse(&body).into_owned().collect();
    let field = |name: &str| {
        let found = fields.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value.clone()).unwrap_or_default()
    };
    let mut inside = fake.inside.lock().unwrap();
    inside.asked.push(path.clone());
    if let Some((part, status, body)) = &inside.failure
        && path.contains(part)
    {
        return reply(*status, body.clone());
    }
    if bearer.is_none_or(|value| value != format!("Bearer {KEY}")) {
        return if path.starts_with("/rest/") {
            reply(401, json!({"error": "bad_token", "error_code": 8}))
        } else if path.starts_with("/api/") {
            reply(
                200,
                json!({"status": "error", "message": "no", "code": "authentication_failed"}),
            )
        } else {
            let error = json!({"code": "AUTH_BAD_APIKEY", "message": "no"});
            reply(401, json!({"status": "error", "error": error}))
        };
    }
    if let Some(rest) = path.strip_prefix("/rest/1.0/") {
        return real_debrid(&mut inside, rest, &field);
    }
    if let Some(rest) = path.strip_prefix("/api/") {
        let items = fields.iter().filter(|(key, _)| key == "items[]");
        let items: Vec<_> = items.map(|(_, hash)| hash.as_str()).collect();
        return premiumize(&inside, rest, &items, &field("src"));
    }
    all_debrid(&mut inside, &path, &field)
}

fn real_debrid(inside: &mut Inside, path: &str, field: &dyn Fn(&str) -> String) -> Response {
    if path == "user" {
        let kind = if inside.expired { "free" } else { "premium" };
        return reply(
            200,
            json!({"id": 1, "type": kind, "premium": 1000, "expiration": "2030-01-01T00:00:00.000Z"}),
        );
    }
    if path == "torrents/addMagnet" {
        let id = inside.add(hash_of(&field("magnet")));
        return reply(201, json!({"id": id.to_string(), "uri": "x"}));
    }
    if path == "unrestrict/link" {
        let link = field("link");
        let mut parts = link.rsplit('/');
        let n: usize = parts.next().unwrap().parse().unwrap();
        let id: u64 = parts.next().unwrap().parse().unwrap();
        let (name, size) = &inside.known[&inside.account[&id].hash].files[n];
        let download = format!("https://cdn.example/{name}");
        let name = name.rsplit('/').next();
        return reply(
            200,
            json!({"filename": name, "filesize": size, "download": download}),
        );
    }
    let (action, id) = path.rsplit_once('/').unwrap();
    let id: u64 = id.parse().unwrap();
    let Inside { known, account, .. } = inside;
    match action {
        "torrents/delete" => {
            account.remove(&id);
            StatusCode::NO_CONTENT.into_response()
        }
        "torrents/selectFiles" => {
            let n = field("files").parse().unwrap();
            account.get_mut(&id).unwrap().selected = Some(n);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => {
            let owned = &account[&id];
            let Some(torrent) = known.get(&owned.hash) else {
                return reply(
                    200,
                    json!({"status": "downloading", "files": [], "links": []}),
                );
            };
            let files: Vec<_> = torrent
                .files
                .iter()
                .enumerate()
                .map(
                    |(n, (name, size))| json!({"id": n, "path": format!("/{name}"), "bytes": size}),
                )
                .collect();
            let (status, links) = match owned.selected {
                None => ("waiting_files_selection", vec![]),
                Some(n) if torrent.ready => (
                    "downloaded",
                    vec![format!("https://real-debrid.com/d/{id}/{n}")],
                ),
                Some(_) => ("downloading", vec![]),
            };
            reply(
                200,
                json!({"status": status, "files": files, "links": links}),
            )
        }
    }
}

fn premiumize(inside: &Inside, path: &str, items: &[&str], src: &str) -> Response {
    let ready = |hash: &str| inside.known.get(hash).filter(|known| known.ready);
    let body = match path {
        "account/info" => {
            let until: i64 = if inside.expired {
                LONG_AGO
            } else {
                1_893_456_000
            };
            json!({"status": "success", "customer_id": "1", "premium_until": until})
        }
        "cache/check" => {
            let cached: Vec<_> = items.iter().map(|hash| ready(hash).is_some()).collect();
            json!({"status": "success", "response": cached})
        }
        _ => match ready(&hash_of(src)) {
            Some(known) => {
                let content: Vec<_> = known
                    .files
                    .iter()
                    .map(|(name, size)| {
                        json!({"path": name, "size": size, "link": format!("https://cdn.example/{name}")})
                    })
                    .collect();
                json!({"status": "success", "content": content})
            }
            None => json!({"status": "error", "message": "Not cached.", "code": "not_found"}),
        },
    };
    reply(200, body)
}

fn all_debrid(inside: &mut Inside, path: &str, field: &dyn Fn(&str) -> String) -> Response {
    let data = match path {
        "/v4/user" => {
            json!({"user": {"isPremium": !inside.expired, "premiumUntil": 1_893_456_000}})
        }
        "/v4/magnet/upload" => {
            let hash = hash_of(&field("magnets[]"));
            let ready = inside.known.get(&hash).is_some_and(|known| known.ready);
            let there = inside.account.iter().find(|(_, owned)| owned.hash == hash);
            let id = there.map(|(id, _)| *id);
            let id = id.unwrap_or_else(|| inside.add(hash.clone()));
            json!({"magnets": [{"id": id, "hash": hash, "ready": ready}]})
        }
        "/v4.1/magnet/status" => {
            let id: u64 = field("id").parse().unwrap();
            json!({"magnets": {"id": id, "uploadDate": inside.account[&id].since}})
        }
        "/v4/magnet/files" => {
            let id: u64 = field("id[]").parse().unwrap();
            let known = &inside.known[&inside.account[&id].hash];
            let files: Vec<_> = known
                .files
                .iter()
                .map(|(path, size)| {
                    let mut parts = path.rsplit('/');
                    let name = parts.next().unwrap();
                    let link = format!("https://alldebrid.com/f/{path}");
                    let file = json!({"n": name, "s": size, "l": link});
                    parts.fold(file, |inner, folder| json!({"n": folder, "e": [inner]}))
                })
                .collect();
            json!({"magnets": [{"id": id.to_string(), "files": files}]})
        }
        "/v4/link/unlock" => {
            let path = field("link").replace("https://alldebrid.com/f/", "");
            let name = path.rsplit('/').next();
            json!({"link": format!("https://cdn.example/{path}"), "filename": name})
        }
        "/v4/magnet/delete" => {
            inside.account.remove(&field("id").parse().unwrap());
            json!({"message": "Magnet was successfully deleted"})
        }
        _ => return reply(404, json!({})),
    };
    reply(200, json!({"status": "success", "data": data}))
}
