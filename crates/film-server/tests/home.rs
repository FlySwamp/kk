#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use common::tmdb::{FakeTmdb, KEY, movie};
use film_core::events::Event;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const GENRES: [&str; 4] = ["Crime", "Comedy", "Romance", "Western"];

fn genre_links(genres: &[&str]) -> Vec<Value> {
    let link = |g: &&str| json!({"name": g, "category": "Genres", "url": "stremio:///discover"});
    genres.iter().map(link).collect()
}

/// `tt100` to `tt159`: crime, comedy, romance, western, crime...
fn title(n: usize) -> Value {
    json!({"id": format!("tt{n}"), "type": "movie", "name": format!("Movie {n}"),
        "poster": "https://img.example/p.jpg", "links": genre_links(&[GENRES[n % 4]])})
}

async fn addon(id: &str) -> FakeAddon {
    let mut description = manifest(id);
    description["catalogs"] = json!([
        {"type": "movie", "id": "top", "name": "Popular",
         "extra": [{"name": "genre", "options": GENRES}]},
        {"type": "movie", "id": "find", "extra": [{"name": "search", "isRequired": true}]},
        {"type": "movie", "id": "new", "name": "New"},
    ]);
    let fake = FakeAddon::start(description).await;
    let list = |from: usize, to: usize| json!({"metas": (from..to).map(title).collect::<Vec<_>>()});
    fake.set("/catalog/movie/top.json", Answer::Json(list(100, 160)));
    fake.set("/catalog/movie/new.json", Answer::Json(list(140, 150)));
    for (n, genre) in GENRES.iter().enumerate() {
        let movies: Vec<_> = (100..200).filter(|m| m % 4 == n).map(title).collect();
        let path = format!("/catalog/movie/top/genre={genre}.json");
        fake.set(&path, Answer::Json(json!({ "metas": movies })));
    }
    for n in 100..200 {
        let page = json!({ "meta": title(n) });
        fake.set(&format!("/meta/movie/tt{n}.json"), Answer::Json(page));
    }
    fake
}

async fn backend() -> (Backend, FakeAddon) {
    let fake = addon("one").await;
    let backend = Backend::start().await;
    backend.add(&fake.link).await;
    (backend, fake)
}

async fn send(backend: &Backend, method: Method, path: &str, body: Value) -> Value {
    let (status, body) = backend.call(method, path, body).await;
    assert!(status.is_success(), "{path}: {status} {body}");
    body
}

async fn watched(backend: &Backend, n: usize) {
    let path = format!("/v1/watched/movie/tt{n}");
    send(backend, Method::PUT, &path, json!({})).await;
}

async fn opinion(backend: &Backend, id: &str, value: &str) {
    let path = format!("/v1/feedback/movie/{id}");
    send(backend, Method::PUT, &path, json!({ "value": value })).await;
}

fn kinds(home: &Value) -> Vec<&str> {
    let rows = home["rows"].as_array().unwrap().iter();
    rows.map(|row| row["kind"].as_str().unwrap()).collect()
}

fn row<'a>(home: &'a Value, kind: &str) -> &'a Value {
    let mut rows = home["rows"].as_array().unwrap().iter();
    let found = rows.find(|row| row["kind"] == kind);
    found.unwrap_or_else(|| panic!("no {kind} in {:?}", kinds(home)))
}

fn ids(row: &Value) -> Vec<String> {
    let items = row["items"].as_array().unwrap().iter();
    items
        .map(|item| item["title"]["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The home page once everything behind it is ready.
async fn settled(backend: &Backend) -> Value {
    let mut home = backend.get("/v1/home").await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let next = backend.get("/v1/home").await;
        if next == home {
            return home;
        }
        home = next;
    }
    panic!("the home page never settles");
}

#[tokio::test]
async fn an_empty_account_gets_a_complete_home_page() {
    let (backend, _addon) = backend().await;
    let home = backend.get("/v1/home").await;
    assert_eq!(kinds(&home), ["pick_titles", "catalog", "catalog"]);
    let picked = ids(row(&home, "pick_titles"));
    assert_eq!(picked.len(), 24);
    let of = |g: usize| {
        let numbers = picked.iter().map(|id| id[2..].parse::<usize>().unwrap());
        numbers.filter(|n| n % 4 == g).count()
    };
    assert!(
        (0..4).all(|genre| of(genre) >= 4),
        "of all kinds: {picked:?}"
    );
    let catalog = row(&home, "catalog");
    assert_eq!(catalog["name"], "Popular");
    assert_eq!(catalog["catalog"]["id"], "top");
    assert_eq!(catalog["items"].as_array().unwrap().len(), 30);

    // A few answers, and the suggestions replace the question.
    for id in ["tt100", "tt104", "tt108"] {
        opinion(&backend, id, "like").await;
    }
    let home = settled(&backend).await;
    let kinds = kinds(&home);
    assert!(!kinds.contains(&"pick_titles"), "{kinds:?}");
    assert!(kinds.contains(&"for_you"), "{kinds:?}");
}

#[tokio::test]
async fn suggestions_follow_what_is_watched_and_say_why() {
    let (backend, _addon) = backend().await;
    for n in [100, 104, 108, 101] {
        watched(&backend, n).await;
    }
    opinion(&backend, "tt102", "dislike").await;
    let home = settled(&backend).await;
    let for_you = row(&home, "for_you");
    let suggested = ids(for_you);
    for known in ["tt100", "tt104", "tt108", "tt101", "tt102"] {
        assert!(!suggested.contains(&known.to_owned()), "{known}");
    }
    let genre = |id: &String| id[2..].parse::<usize>().unwrap() % 4;
    let crimes = suggested[..10].iter().filter(|id| genre(id) == 0).count();
    assert!(crimes >= 4, "{suggested:?}");
    let romances = suggested[..10].iter().filter(|id| genre(id) == 2).count();
    assert_eq!(romances, 0, "{suggested:?}");
    let first = &for_you["items"][0]["reason"];
    assert_eq!(first["kind"], "genre");
    let because = row(&home, "because");
    assert!(because["because"]["name"].is_string());
    assert!(because["items"].as_array().unwrap().len() >= 5);

    // Gone at once, without waiting for a new list.
    opinion(&backend, &suggested[0], "not_for_me").await;
    let home = backend.get("/v1/home").await;
    assert!(!ids(row(&home, "for_you")).contains(&suggested[0]));
    // Removed from the history: neither suggested nor a reason to suggest.
    let path = "/v1/history/movie/tt100";
    send(&backend, Method::DELETE, path, Value::Null).await;
    let home = settled(&backend).await;
    assert!(!ids(row(&home, "for_you")).contains(&"tt100".to_owned()));
    let rows = home["rows"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["because"]["id"] != "tt100"));
}

#[tokio::test]
async fn the_same_history_on_the_same_day_gives_the_same_suggestions() {
    let mut lists = Vec::new();
    for _ in 0..2 {
        let (backend, _addon) = backend().await;
        for n in [100, 105, 108, 111] {
            watched(&backend, n).await;
        }
        let home = settled(&backend).await;
        lists.push(ids(row(&home, "for_you")));
        let backend = backend.restart().await;
        let home = settled(&backend).await;
        lists.push(ids(row(&home, "for_you")));
    }
    assert_eq!(lists[0].len(), 30);
    assert!(lists.iter().all(|list| *list == lists[0]), "{lists:?}");
}

#[tokio::test]
async fn the_home_page_shows_without_internet() {
    let (backend, addon) = backend().await;
    for n in [100, 104, 108] {
        watched(&backend, n).await;
    }
    send(
        &backend,
        Method::PUT,
        "/v1/library/movie/tt120",
        Value::Null,
    )
    .await;
    let before = settled(&backend).await;
    let backend = backend.restart().await;
    addon.go_down();
    let start = Instant::now();
    let after = backend.get("/v1/home").await;
    assert_eq!(after, before);
    assert!(start.elapsed().as_millis() < 1000, "{:?}", start.elapsed());
}

#[tokio::test]
async fn a_broken_row_is_left_out_and_a_slow_one_comes_later() {
    let (backend, first) = backend().await;
    let second = addon("two").await;
    let slow = json!({"metas": [title(100)]});
    let wait = Duration::from_millis(4500);
    second.set("/catalog/movie/top.json", Answer::Slow(wait, slow));
    second.set("/catalog/movie/new.json", Answer::Status(500));
    backend.add(&second.link).await;
    let mut events = backend.core.events.subscribe();
    let start = Instant::now();
    let home = backend.get("/v1/home").await;
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    let catalogs = |home: &Value| kinds(home).iter().filter(|k| **k == "catalog").count();
    assert_eq!(catalogs(&home), 2);
    let announced = async {
        loop {
            let event = serde_json::to_value(events.recv().await.unwrap()).unwrap();
            if event == json!({"type": "content_updated", "path": "/v1/home"}) {
                break;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), announced)
        .await
        .unwrap();
    assert_eq!(catalogs(&backend.get("/v1/home").await), 3);
    drop(first);
}

#[tokio::test]
async fn rows_are_moved_hidden_and_renamed_for_good() {
    let (backend, _addon) = backend().await;
    let rows = backend.get("/v1/home/rows").await;
    let list = |rows: &Value| -> Vec<String> {
        let rows = rows.as_array().unwrap().iter();
        rows.map(|r| r["id"].as_str().unwrap().to_owned()).collect()
    };
    let before = list(&rows);
    assert_eq!(
        before[..4],
        ["continue", "new_episodes", "pick_titles", "for_you"]
    );
    let catalog = before.last().unwrap().clone();
    assert!(catalog.ends_with(":movie:new"), "{catalog}");

    let changes = json!([{"id": catalog, "position": 0, "name": " Mine "},
        {"id": "pick_titles", "hidden": true}]);
    let rows = send(&backend, Method::PATCH, "/v1/home/rows", changes).await;
    assert_eq!(list(&rows)[0], catalog);
    let backend = backend.restart().await;
    let home = backend.get("/v1/home").await;
    assert_eq!(kinds(&home), ["catalog", "catalog"]);
    assert_eq!(home["rows"][0]["name"], "Mine");
    assert_eq!(home["rows"][0]["renamed"], true);
    let changes = json!([{"id": catalog, "name": ""}]);
    let rows = send(&backend, Method::PATCH, "/v1/home/rows", changes).await;
    assert_eq!(rows[0]["name"], "New");
    assert_eq!(rows[0]["renamed"], false);
    assert_eq!(rows[0]["catalog"]["type"], "movie");

    let wrong = json!([{"id": "pick_titles", "hidden": false}, {"id": "nothing"}]);
    let path = "/v1/home/rows";
    let (status, _) = backend.call(Method::PATCH, path, wrong).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let rows = backend.get(path).await;
    let hidden = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "pick_titles");
    assert_eq!(hidden.unwrap()["hidden"], true, "nothing changed");
}

#[tokio::test]
async fn new_episodes_and_my_list_have_their_rows() {
    let stage = common::stage::stage().await;
    let path = "/v1/library/series/tt9";
    stage.send(Method::PUT, path, Value::Null).await;
    let now = common::stage::date(-3);
    let earlier = common::stage::date(-4);
    let page = json!({"meta": {"id": "tt9", "type": "series", "name": "A series", "videos": [
        {"id": "tt9:1:1", "season": 1, "episode": 1, "title": "Old", "released": common::stage::date(-90)},
        {"id": "tt9:1:2", "season": 1, "episode": 2, "title": "New", "released": earlier},
        {"id": "tt9:1:3", "season": 1, "episode": 3, "title": "Newer", "released": now},
    ]}});
    stage.addon.set("/meta/series/tt9.json", Answer::Json(page));
    stage.backend.core.clear_cache().await.unwrap();
    let home = stage.backend.get("/v1/home").await;
    let row_of = row(&home, "new_episodes");
    assert_eq!(
        row_of["items"].as_array().unwrap().len(),
        1,
        "one place for a series"
    );
    assert_eq!(row_of["items"][0]["action"]["video_id"], "tt9:1:2");
    assert_eq!(ids(row(&home, "library")), ["tt9"]);
    let which = json!({"video_id": "tt9:1:2"});
    stage
        .send(Method::PUT, "/v1/watched/series/tt9", which)
        .await;
    let home = stage.backend.get("/v1/home").await;
    let row_of = row(&home, "new_episodes");
    assert_eq!(row_of["items"][0]["action"]["video_id"], "tt9:1:3");
    assert_eq!(row(&home, "continue")["items"][0]["action"]["kind"], "next");
}

#[tokio::test]
async fn with_tmdb_the_neighbours_of_what_was_liked_come_first() {
    let tmdb = FakeTmdb::start().await;
    let list = json!({"page": 1, "results": [{"id": 2}, {"id": 4}]});
    tmdb.set("/3/trending/movie/week", list);
    tmdb.set("/3/movie/4", movie(4, &[], &[]));
    let url = tmdb.url.clone();
    let backend = Backend::start_with(|core| core.tuning.tmdb = url.clone()).await;
    send(
        &backend,
        Method::PUT,
        "/v1/accounts/tmdb",
        json!({"key": KEY}),
    )
    .await;
    opinion(&backend, "tt0000001", "like").await;
    let home = settled(&backend).await;
    let for_you = row(&home, "for_you");
    assert_eq!(for_you["items"][0]["reason"]["kind"], "similar_to");
    assert_eq!(for_you["items"][0]["reason"]["name"], "Movie 1");
    let mut found = ids(for_you);
    found.sort_unstable();
    assert_eq!(found, ["tt0000002", "tt0000003", "tt0000004"]);
}

/// How many times Home is made again by itself while it is on screen.
async fn made_again(backend: &Backend, time: Duration) -> usize {
    let mut events = backend.core.events.subscribe();
    let end = tokio::time::Instant::now() + time;
    let mut made = 0;
    backend.core.home().await.unwrap();
    while let Ok(event) = tokio::time::timeout_at(end, events.recv()).await {
        let sport = matches!(event, Ok(Event::SportChanged));
        let page = match &event {
            Ok(Event::ContentUpdated { path }) => path == "/v1/home",
            _ => true,
        };
        if page && !sport {
            made += 1;
            backend.core.home().await.unwrap();
        }
    }
    made
}

fn rows(ids: &[&str]) -> Value {
    let mut all = manifest("rows");
    all["idPrefixes"] = json!(["tt", "kitsu"]);
    let row = |id: &&str| json!({"type": "series", "id": id, "name": id});
    all["catalogs"] = ids.iter().map(row).collect();
    all
}

#[tokio::test]
async fn an_addon_half_broken_does_not_make_home_again_for_ever() {
    let backend = Backend::start().await;
    let addon = FakeAddon::start(rows(&["gone", "broken"])).await;
    addon.set("/catalog/series/broken.json", Answer::Status(500));
    backend.add(&addon.link).await;
    let made = made_again(&backend, Duration::from_secs(8)).await;
    assert!(made <= 3, "{made} times");
}

#[tokio::test]
async fn an_anime_without_an_answer_does_not_make_home_again_for_ever() {
    let list = FakeAddon::start(manifest("list")).await;
    let entries = json!([{"type": "TV", "imdb_id": ["tt77"], "kitsu_id": 5, "tvdb_id": 7}]);
    list.set("/list.json", Answer::Json(entries));
    let address: url::Url = list.url("/list.json").parse().unwrap();
    let backend = Backend::start_with(|core| core.tuning.anime_list = address.clone()).await;
    let addon = FakeAddon::start(rows(&["anime"])).await;
    let row = json!({"metas": [{"type": "series", "id": "kitsu:5", "name": "One"}]});
    addon.set("/catalog/series/anime.json", Answer::Json(row));
    addon.set("/meta/series/tt77.json", Answer::Never);
    backend.add(&addon.link).await;
    let made = made_again(&backend, Duration::from_secs(14)).await;
    assert!(made <= 3, "{made} times");
    let home = backend.core.home().await.unwrap();
    assert_eq!(home.home.rows.len(), 1, "the row is there all the same");
}
