//! Section 6 of the backlog, measured. Only means something in the final version:
//! `cargo test --release -p film-server --test speed -- --ignored --nocapture`
#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::fake::{Answer, FakeAddon, manifest};
use common::stage::{HOUR, date};
use common::video::{File, VideoServer};
use common::{Backend, memory_mb};
use film_core::catalog::content::{Shape, Title};
use film_core::playback::rank::{Wish, rank};
use film_core::playback::release::Release;
use film_core::playback::sources::{Candidate, Source, SourceKind, Target};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use tempfile::TempDir;

const TITLES: usize = 10_000;
const SERIES: usize = 200;
const EPISODES: usize = 80;
const CATALOGS: usize = 20;
const ROUNDS: usize = 300;
const GENRES: [&str; 6] = ["Crime", "Comedy", "Romance", "Western", "Drama", "Horror"];

fn show(name: &str, goal: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |share: usize| times[(times.len() * share / 100).min(times.len() - 1)];
    println!(
        "{name:44} goal {goal:>8}   median {:>9.3?}   p95 {:>9.3?}   max {:>9.3?}",
        at(50),
        at(95),
        times[times.len() - 1]
    );
}

async fn time<T>(work: impl Future<Output = T>) -> Duration {
    let start = Instant::now();
    work.await;
    start.elapsed()
}

fn preview(n: usize) -> Value {
    let words = "Someone does something, somewhere, and it does not go as planned. ".repeat(4);
    json!({"id": format!("tt{n}"), "type": "movie", "name": format!("Movie {n}"),
        "poster": format!("https://images.example/poster/medium/tt{n}/img"), "description": words,
        "background": format!("https://images.example/background/medium/tt{n}/img"),
        "releaseInfo": "2010", "imdbRating": "7.4", "runtime": "109 min",
        "links": [{"name": GENRES[n % 6], "category": "Genres", "url": "stremio:///discover"}]})
}

async fn addon(videos: &VideoServer) -> FakeAddon {
    let mut description = manifest("one");
    let catalogs = (0..CATALOGS).map(|n| {
        json!({"type": "movie", "id": format!("c{n}"), "name": format!("Catalog {n}"),
            "extra": [{"name": "genre", "options": GENRES}, {"name": "skip"}]})
    });
    description["catalogs"] = catalogs.collect();
    let fake = FakeAddon::start(description).await;
    for n in 0..CATALOGS {
        let items: Vec<_> = (0..100).map(|m| preview(20_000 + n * 60 + m)).collect();
        let path = format!("/catalog/movie/c{n}.json");
        fake.set(&path, Answer::Json(json!({ "metas": items })));
        for genre in GENRES {
            let path = format!("/catalog/movie/c{n}/genre={genre}.json");
            fake.set(&path, Answer::Json(json!({ "metas": items[..50] })));
        }
    }
    let link = videos.set("/video.mkv", File::Video { size: 9_000_000 });
    let source =
        |name: String| json!({"name": "s", "url": link, "behaviorHints": {"filename": name}});
    for n in 0..SERIES {
        let episodes: Vec<_> = (1..=EPISODES)
            .map(|e| {
                json!({"id": format!("tt{n}:1:{e}"), "season": 1, "episode": e,
                    "title": format!("Episode {e}"), "released": date(e as i64 - 70),
                    "overview": "What happens in this episode is told here in two lines of text."})
            })
            .collect();
        let mut page = preview(n);
        (page["type"], page["videos"]) = (json!("series"), json!(episodes));
        let path = format!("/meta/series/tt{n}.json");
        fake.set(&path, Answer::Json(json!({ "meta": page })));
    }
    for n in 0..50 {
        let page = json!({ "meta": preview(20_000 + n) });
        fake.set(
            &format!("/meta/movie/tt{}.json", 20_000 + n),
            Answer::Json(page),
        );
        let sources: Vec<_> = (0..200)
            .map(|s| {
                source(format!(
                    "Movie.{n}.2020.{}p.WEB-DL.x264-G{s}.mkv",
                    [720, 1080][s % 2]
                ))
            })
            .collect();
        let path = format!("/stream/movie/tt{}.json", 20_000 + n);
        fake.set(&path, Answer::Json(json!({ "streams": sources })));
    }
    fake
}

/// Years of history: 200 series and 9,800 movies, a quarter of them in the list.
async fn fill(backend: &Backend) {
    let core = &backend.core;
    let now = film_core::now_ms();
    let mut tx = core.db.writer().begin().await.unwrap();
    for n in 0..TITLES {
        let (kind, id) = if n < SERIES {
            ("series", n)
        } else {
            ("movie", n)
        };
        let (id, rank) = (format!("tt{id}"), (TITLES - n) as i64);
        let video = if n < SERIES {
            format!("{id}:1:1")
        } else {
            id.clone()
        };
        let at = now - n as i64 * HOUR as i64;
        let half = n % 5 == 1;
        let seen = format!("[[0,{}]]", if half { HOUR / 2 } else { HOUR });
        sqlx::query(
            "INSERT INTO viewings (id, type, title_id, video_id, season, episode, rank, started_at,
                updated_at, state, position_ms, duration_ms, seen, finished)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'stopped', ?, ?, ?, ?)",
        )
        .bind(format!("{n:032x}"))
        .bind(kind)
        .bind(&id)
        .bind(video)
        .bind((n < SERIES).then_some(1))
        .bind((n < SERIES).then_some(1))
        .bind(rank)
        .bind(at)
        .bind(at)
        .bind(if half { HOUR / 2 } else { HOUR } as i64)
        .bind(HOUR as i64)
        .bind(seen)
        .bind(!half)
        .execute(&mut *tx)
        .await
        .unwrap();
        if n % 4 == 0 {
            sqlx::query("INSERT INTO decisions (type, title_id, listed_at, listed_rank) VALUES (?, ?, ?, ?)")
                .bind(kind)
                .bind(&id)
                .bind(at)
                .bind(rank)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let title = Title {
            r#type: kind.to_owned(),
            id: id.clone(),
            name: format!("Title {n}"),
            poster: Some(format!("https://images.example/poster/{id}")),
            poster_large: None,
            poster_shape: Shape::Poster,
            background: None,
            background_large: None,
            background_small: None,
            logo: None,
            description: Some("Words. ".repeat(30)),
            release_info: Some("2010".to_owned()),
            released_at: None,
            runtime_ms: None,
            rating: Some(7.0),
            genres: vec![GENRES[n % 6].to_owned()],
            season_count: None,
        };
        let sealed = core.vault.seal_json(&format!("titles:{kind}:{id}"), &title);
        sqlx::query("INSERT INTO titles VALUES (?, ?, ?, 0)")
            .bind(kind)
            .bind(&id)
            .bind(sealed.unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE ranks SET last = ?")
        .bind(TITLES as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Written under the app: it must read everything again.
    core.clear_memory();
}

struct Api {
    client: Client,
    base: String,
    token: String,
}

impl Api {
    async fn call(&self, method: Method, path: &str, body: Value) -> Value {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        request = request.bearer_auth(&self.token);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        let bytes = response.bytes().await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    /// Without reading the JSON: that is the work of the interface.
    async fn get(&self, path: &str) -> usize {
        let request = self.client.get(format!("{}{path}", self.base));
        let response = request.bearer_auth(&self.token).send().await.unwrap();
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        response.bytes().await.unwrap().len()
    }

    async fn many(&self, path: impl Fn(usize) -> String) -> Vec<Duration> {
        let mut times = Vec::new();
        for n in 0..ROUNDS {
            times.push(time(self.get(&path(n))).await);
        }
        times
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes a minute, and only means something with --release"]
async fn how_fast_is_it() {
    let videos = VideoServer::start().await;
    let fake = addon(&videos).await;
    let backend = Backend::start().await;
    backend.add(&fake.link).await;
    fill(&backend).await;
    let api = Api {
        client: Client::new(),
        base: format!("http://{}", backend.address),
        token: backend.token.clone(),
    };
    println!();
    let first = time(api.get("/v1/home")).await;
    println!("the very first home page, nothing in cache: {first:.0?}");
    for _ in 0..10 {
        api.get("/v1/home").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let home = api.call(Method::GET, "/v1/home", Value::Null).await;
    let rows = home["rows"].as_array().unwrap();
    assert_eq!(rows[0]["kind"], "continue", "the history is there");
    println!(
        "size of the home page: {} KB, {} rows: {}",
        api.get("/v1/home").await / 1024,
        rows.len(),
        rows.iter()
            .map(|r| format!("{}={}", r["kind"], r["items"].as_array().unwrap().len()))
            .collect::<Vec<_>>()
            .join(" ")
    );
    show(
        "home page",
        "20 ms",
        api.many(|_| "/v1/home".to_owned()).await,
    );
    let mut after_change = Vec::new();
    for n in 0..50 {
        let path = format!("/v1/library/movie/tt{}", 20_000 + n);
        api.call(Method::PUT, &path, Value::Null).await;
        after_change.push(time(api.get("/v1/home")).await);
    }
    show("home page, just after a change", "20 ms", after_change);
    for n in 0..SERIES {
        api.get(&format!("/v1/meta/series/tt{n}")).await;
    }
    let page = |n| format!("/v1/meta/series/tt{}", n % SERIES);
    show(
        "page of a series, 80 episodes",
        "20 ms",
        api.many(page).await,
    );
    let state = |n| format!("/v1/state/series/tt{}", n % SERIES);
    show(
        "what was watched of a series",
        "20 ms",
        api.many(state).await,
    );
    let catalogs = backend.get("/v1/catalogs").await;
    let id = catalogs[0]["addon_id"].as_str().unwrap();
    let catalog = |n| format!("/v1/catalogs/{id}/movie/c{}", n % CATALOGS);
    show(
        "page of a catalog, 100 titles",
        "20 ms",
        api.many(catalog).await,
    );
    show(
        "continue",
        "20 ms",
        api.many(|_| "/v1/continue".to_owned()).await,
    );
    show(
        "history",
        "20 ms",
        api.many(|_| "/v1/history".to_owned()).await,
    );
    show(
        "my list",
        "20 ms",
        api.many(|_| "/v1/library".to_owned()).await,
    );
    show(
        "settings",
        "20 ms",
        api.many(|_| "/v1/settings".to_owned()).await,
    );

    let mut plays = Vec::new();
    let mut sessions = Vec::new();
    for n in 0..50 {
        let id = format!("tt{}", 20_000 + n);
        // The page was open: its sources are known, as in real life.
        api.get(&format!("/v1/streams/movie/{id}")).await;
        let body = json!({"type": "movie", "video_id": id});
        let start = Instant::now();
        let playback = api.call(Method::POST, "/v1/play", body).await;
        plays.push(start.elapsed());
        sessions.push(playback["session_id"].as_str().unwrap().to_owned());
    }
    show("play, 200 sources, instant network", "50 ms", plays);
    let session = &sessions[0];
    let mut beats = Vec::new();
    for n in 1..=1000_u64 {
        let beat = json!({"n": n, "at_ms": n * 10_000, "position_ms": n * 10_000,
            "duration_ms": 12_000_000, "state": "playing"});
        let path = format!("/v1/sessions/{session}/progress");
        beats.push(time(api.call(Method::POST, &path, beat)).await);
    }
    show("save a position", "20 ms", beats);
    let mut again = Vec::new();
    for (n, session) in sessions.iter().enumerate() {
        let beat = json!({"n": 5000, "at_ms": 0, "position_ms": 60_000, "state": "playing"});
        let path = format!("/v1/sessions/{session}/progress");
        api.call(Method::POST, &path, beat).await;
        api.call(
            Method::POST,
            &format!("/v1/sessions/{session}/stop"),
            json!({}),
        )
        .await;
        let body = json!({"type": "movie", "video_id": format!("tt{}", 20_000 + n)});
        again.push(time(api.call(Method::POST, "/v1/play", body)).await);
    }
    show("play again, link already known", "500 ms", again);

    let candidates: Vec<Candidate> = (0..1000).map(candidate).collect();
    let mut sorts = Vec::new();
    for _ in 0..100 {
        let start = Instant::now();
        assert_eq!(
            rank(&candidates, &Wish::default(), &Default::default()).len(),
            1000
        );
        sorts.push(start.elapsed());
    }
    show("sort 1,000 sources", "10 ms", sorts);
    println!("memory of this whole test: {} MB", memory_mb());

    let dir = backend.stop().await;
    starts(dir).await;
}

/// The real program, on the same data.
async fn starts(dir: TempDir) {
    std::fs::write(dir.path().join("master.key"), [9; 32]).unwrap();
    let mut times = Vec::new();
    for n in 0..15 {
        let port = 41_000 + n;
        let start = Instant::now();
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_film-server"))
            .env("FILM_DATA_DIR", dir.path())
            .env("FILM_LISTEN", format!("127.0.0.1:{port}"))
            .env("FILM_LOG", "error")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map(common::Running)
            .unwrap();
        // It says when it listens. Knocking before is slow: Windows takes half a second to tell
        // that a port is closed.
        let mut line = String::new();
        let output = child.0.stdout.take().unwrap();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(output), &mut line).unwrap();
        assert!(line.contains("listening"), "{line}");
        let health = format!("http://127.0.0.1:{port}/v1/health");
        assert!(reqwest::get(health).await.unwrap().status().is_success());
        times.push(start.elapsed());
        if n == 14 {
            tokio::time::sleep(Duration::from_secs(8)).await;
            println!(
                "memory of the program at rest: {} MB (goal 80 MB)",
                memory_of(child.0.id())
            );
        }
        drop(child);
    }
    show("start until the first answer", "500 ms", times);
}

fn memory_of(id: u32) -> u64 {
    common::memory_of_mb(id)
}

fn candidate(n: usize) -> Candidate {
    let name = format!(
        "Movie.2024.MULTi.VFF.{}p.WEB-DL.x265-G{n}",
        [720, 1080, 2160][n % 3]
    );
    Candidate {
        source: Source {
            id: n.to_string(),
            addon_id: "a".to_owned(),
            addon_name: "A".to_owned(),
            kind: SourceKind::Direct,
            obstacle: None,
            ready: Some(true),
            name: None,
            description: None,
            filename: Some(name.clone()),
            release: Release::parse(&name),
            binge_group: None,
            open_url: None,
            youtube_id: None,
            seeders: None,
        },
        target: Target::Nothing,
        subtitles: Vec::new(),
        given_by: "https://a.example".parse().unwrap(),
    }
}
