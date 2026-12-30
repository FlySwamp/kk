//! A TMDB on this machine. Field names as in https://developer.themoviedb.org/reference.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use url::Url;

/// The short key, sent in the address.
pub const KEY: &str = "0123456789abcdef0123456789abcdef";
/// The long read access token, sent in a header.
pub const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJmaWxtIn0.c2lnbmF0dXJl";

#[derive(Default)]
struct Inside {
    answers: HashMap<String, Value>,
    /// `path?query` of every request.
    asked: Vec<String>,
    /// Answered to everything.
    failure: Option<u16>,
    mute: bool,
}

#[derive(Clone)]
pub struct FakeTmdb {
    pub url: Url,
    inside: Arc<Mutex<Inside>>,
}

/// Movie `number`, known to IMDb as `tt000000<number>`.
pub fn movie(number: u32, recommendations: &[u32], similar: &[u32]) -> Value {
    let list = |ids: &[u32]| {
        let entries: Vec<_> = ids
            .iter()
            .map(|id| json!({"id": id, "adult": false}))
            .collect();
        json!({"page": 1, "results": entries})
    };
    json!({
        "id": number, "title": format!("Movie {number}"), "overview": "Words.",
        "original_language": "ja", "release_date": "2010-07-15", "runtime": 148,
        "vote_average": 8.0, "vote_count": 100, "popularity": 12.5,
        "poster_path": "/poster.jpg", "backdrop_path": "/back.jpg",
        "genres": [{"id": 878, "name": "Science Fiction"}],
        "external_ids": {"imdb_id": format!("tt000000{number}")},
        "keywords": {"keywords": [{"id": 1, "name": "Dream"}]},
        "credits": {
            "cast": [{"name": "Actor", "character": "Hero", "profile_path": "/face.jpg"}],
            "crew": [{"name": "Someone", "job": "Director"}, {"name": "Other", "job": "Editor"}],
        },
        "release_dates": {"results": [
            {"iso_3166_1": "US", "release_dates": [{"certification": ""}, {"certification": "PG-13"}]}
        ]},
        "images": {"logos": [{"iso_639_1": "en", "file_path": "/logo.png"}]},
        "recommendations": list(recommendations),
        "similar": list(similar),
    })
}

impl FakeTmdb {
    /// Knows movies 1 to 4: the first one is close to 2, 3 and 4.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let tmdb = Self {
            url: Url::parse(&url).unwrap(),
            inside: Arc::default(),
        };
        tmdb.set("/3/configuration", json!({"images": {}}));
        tmdb.set("/3/movie/1", movie(1, &[3, 2], &[2, 4]));
        for number in 2..=4 {
            tmdb.set(&format!("/3/movie/{number}"), movie(number, &[], &[]));
        }
        for number in 1..=4 {
            let found = json!({"movie_results": [{"id": number}], "tv_results": []});
            tmdb.set(&format!("/3/find/tt000000{number}"), found);
        }
        let list = json!({"page": 1, "results": [{"id": 2}, {"id": 1}, {"id": 3, "adult": true}]});
        tmdb.set("/3/trending/movie/week", list.clone());
        tmdb.set("/3/discover/movie", list);
        let genres = json!({"genres": [{"id": 878, "name": "Science Fiction"}]});
        tmdb.set("/3/genre/movie/list", genres);
        let router = Router::new().fallback(answer).with_state(tmdb.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        tmdb
    }

    pub fn set(&self, path: &str, answer: Value) {
        let mut inside = self.inside.lock().unwrap();
        inside.answers.insert(path.to_owned(), answer);
    }

    /// From now on, it takes the requests and never answers.
    pub fn mute(&self) {
        self.inside.lock().unwrap().mute = true;
    }

    pub fn fail(&self, status: u16) {
        self.inside.lock().unwrap().failure = Some(status);
    }

    /// How many requests had this path.
    pub fn asked(&self, path: &str) -> usize {
        let inside = self.inside.lock().unwrap();
        let paths = inside.asked.iter().map(|a| a.split('?').next().unwrap());
        paths.filter(|p| *p == path).count()
    }

    pub fn requests(&self) -> Vec<String> {
        self.inside.lock().unwrap().asked.clone()
    }
}

fn error(status: u16, code: u16, message: &str) -> Response {
    let body = json!({"status_code": code, "status_message": message, "success": false});
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

async fn answer(State(tmdb): State<FakeTmdb>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or("");
    let key = url::form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "api_key");
    let bearer = request.headers().get("authorization");
    let known = key.is_some_and(|(_, key)| key == KEY)
        || bearer.is_some_and(|value| *value == format!("Bearer {TOKEN}"));
    if tmdb.inside.lock().unwrap().mute {
        return std::future::pending().await;
    }
    let mut inside = tmdb.inside.lock().unwrap();
    inside.asked.push(format!("{path}?{query}"));
    if let Some(status) = inside.failure.filter(|status| *status != 401) {
        return error(status, 11, "Internal error.");
    }
    if !known || inside.failure.is_some() {
        let message = "Invalid API key: You must be granted a valid key.";
        return error(401, 7, message);
    }
    match inside.answers.get(&path) {
        Some(answer) => axum::Json(answer.clone()).into_response(),
        None => error(404, 34, "The resource you requested could not be found."),
    }
}
