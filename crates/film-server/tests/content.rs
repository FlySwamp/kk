#![allow(clippy::unwrap_used)]

mod common;

use std::time::{Duration, Instant};

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

fn title(id: &str, name: &str) -> Value {
    json!({"id": id, "type": "movie", "name": name, "poster": "https://img.example/p.jpg"})
}

/// An addon with a catalog that has pages, a genre filter and a search.
async fn with_catalog(id: &str) -> FakeAddon {
    let mut description = manifest(id);
    description["catalogs"] = json!([
        {"type": "movie", "id": "top", "name": "Popular",
         "extra": [{"name": "genre", "options": ["Action"]}, {"name": "skip"}, {"name": "search"}]},
        {"type": "movie", "id": "find", "extra": [{"name": "search", "isRequired": true}]},
    ]);
    FakeAddon::start(description).await
}

async fn add(backend: &Backend, fake: &FakeAddon) -> String {
    let (_, addon) = backend.add(&fake.link).await;
    addon["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn catalogs_are_listed_and_browsed_page_by_page() {
    let fake = with_catalog("one").await;
    let page = |from: usize, to: usize| {
        let items: Vec<_> = (from..to).map(|n| title(&format!("tt{n}"), "x")).collect();
        Answer::Json(json!({ "metas": items }))
    };
    fake.set("/catalog/movie/top.json", page(0, 150));
    fake.set("/catalog/movie/top/skip=150.json", page(150, 160));
    fake.set("/catalog/movie/top/skip=160.json", page(0, 150));
    fake.set("/catalog/movie/top/genre=Action.json", page(500, 501));
    let backend = Backend::start().await;
    let id = add(&backend, &fake).await;

    let catalogs = backend.get("/v1/catalogs").await;
    assert_eq!(catalogs[0]["name"], "Popular");
    assert_eq!(catalogs[0]["filters"][0]["options"], json!(["Action"]));
    assert_eq!(catalogs[0]["searchable"], true);
    assert_eq!(catalogs[0]["only_search"], false);
    assert_eq!(catalogs[1]["only_search"], true);

    let path = format!("/v1/catalogs/{id}/movie/top");
    let mut seen = Vec::new();
    let mut cursor = String::new();
    let mut sizes = Vec::new();
    loop {
        let page = backend.get(&format!("{path}?limit=100{cursor}")).await;
        let items = page["items"].as_array().unwrap();
        sizes.push(items.len());
        seen.extend(items.iter().map(|i| i["id"].as_str().unwrap().to_owned()));
        match page["next_cursor"].as_str() {
            Some(next) => cursor = format!("&cursor={next}"),
            None => break,
        }
    }
    // The last page is the first one again: the addon has nothing more.
    assert_eq!(sizes, [100, 50, 10, 0]);
    assert_eq!(seen, (0..160).map(|n| format!("tt{n}")).collect::<Vec<_>>());

    let action = backend.get(&format!("{path}?genre=Action")).await;
    assert_eq!(action["items"][0]["id"], "tt500");

    for (path, code) in [
        (format!("{path}?cursor=nope"), "invalid_request"),
        (format!("{path}?limit=abc"), "invalid_request"),
        (format!("/v1/catalogs/{id}/movie/nope"), "not_found"),
        ("/v1/catalogs/nope/movie/top".to_owned(), "not_found"),
    ] {
        let (_, body) = backend.call(Method::GET, &path, Value::Null).await;
        assert_eq!(body["code"], code, "{path}");
    }
}

#[tokio::test]
async fn a_malformed_item_is_skipped_and_the_others_stay() {
    let fake = with_catalog("one").await;
    let items =
        json!([title("tt1", "Good"), {"id": 5, "name": null}, "junk", title("tt2", "Fine")]);
    fake.set(
        "/catalog/movie/top.json",
        Answer::Json(json!({ "metas": items })),
    );
    let backend = Backend::start().await;
    let id = add(&backend, &fake).await;
    let page = backend.get(&format!("/v1/catalogs/{id}/movie/top")).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_title_has_its_episodes_in_order() {
    let fake = FakeAddon::start(manifest("one")).await;
    let video = |season: u32, episode: u32| {
        json!({"id": format!("tt1:{season}:{episode}"), "season": season, "episode": episode,
               "name": format!("E{episode}"), "released": "2008-01-20T00:00:00.000Z"})
    };
    fake.set(
        "/meta/series/tt1.json",
        Answer::Json(json!({"meta": {
            "id": "tt1", "type": "series", "name": "Show", "runtime": "49 min",
            "releaseInfo": "2008-2013", "imdbRating": "9.5", "genres": ["Crime", "Drama"],
            "trailers": [{"source": "abc", "type": "Trailer"}],
            "videos": [video(0, 1), video(1, 2), video(2, 1), video(1, 1)],
        }})),
    );
    let backend = Backend::start().await;
    add(&backend, &fake).await;
    let meta = backend.get("/v1/meta/series/tt1").await;
    let order: Vec<_> = meta["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["video_id"])
        .collect();
    assert_eq!(order, ["tt1:1:1", "tt1:1:2", "tt1:2:1", "tt1:0:1"]);
    assert_eq!(
        meta["seasons"],
        json!([{"number": 1, "episode_count": 2}, {"number": 2, "episode_count": 1}, {"number": 0, "episode_count": 1}])
    );
    assert_eq!(meta["runtime_ms"], 49 * 60_000);
    assert_eq!(meta["rating"], 9.5);
    assert_eq!(meta["genres"], json!(["Crime", "Drama"]));
    assert_eq!(meta["trailers"], json!(["abc"]));
    assert_eq!(meta["episodes"][0]["released_at"], 1_200_787_200_000_i64);

    let (status, body) = backend
        .call(Method::GET, "/v1/meta/series/tt404", Value::Null)
        .await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );
    let (status, _) = backend
        .call(Method::GET, "/v1/meta/series/zz1", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no addon knows these ids");
}

#[tokio::test]
async fn nothing_an_addon_says_about_a_title_is_lost() {
    let fake = with_catalog("one").await;
    let facts = json!({
        "id": "tt1", "type": "series", "name": "Show", "imdbRating": 9.5, "genre": "Crime, Drama",
        "cast": ["Bryan", "Aaron"], "director": "Vince", "writer": ["Vince", "Peter"],
        "awards": "Won 16 Emmys", "country": "United States", "status": "Ended", "moviedb_id": 1396,
        "poster": "https://a.example/missing_poster.png",
        "background": "https://image.tmdb.org/t/p/original/b.jpg",
        "videos": [
            {"id": "tt1:1:1", "season": 1, "episode": 1, "title": "Pilot", "rating": "9.0"},
            {"id": "tt1:1:2", "season": 1, "episode": 2, "title": "Next", "rating": "0"},
        ],
    });
    // The same with a list of links that says only one thing of all this.
    let mut linked = facts.clone();
    linked["id"] = json!("tt2");
    linked["links"] = json!([
        {"category": "Cast", "name": "Bryan", "url": "stremio:///search?search=Bryan"},
    ]);
    fake.set(
        "/meta/series/tt1.json",
        Answer::Json(json!({"meta": facts})),
    );
    fake.set(
        "/meta/series/tt2.json",
        Answer::Json(json!({"meta": linked})),
    );
    let list = json!({"metas": [facts, linked]});
    fake.set("/catalog/movie/top.json", Answer::Json(list));
    let backend = Backend::start().await;
    add(&backend, &fake).await;
    for (id, cast) in [
        ("tt1", json!(["Bryan", "Aaron"])),
        ("tt2", json!(["Bryan"])),
    ] {
        let meta = backend.get(&format!("/v1/meta/series/{id}")).await;
        assert_eq!(meta["rating"], 9.5, "{meta}");
        assert_eq!(meta["genres"], json!(["Crime", "Drama"]));
        assert_eq!(meta["cast"], cast);
        assert_eq!(meta["directors"], json!(["Vince"]));
        assert_eq!(meta["writers"], json!(["Vince", "Peter"]));
        assert_eq!(meta["awards"], "Won 16 Emmys");
        assert_eq!(meta["country"], "United States");
        assert_eq!(meta["ended"], true);
        assert_eq!(meta["tmdb_id"], 1396);
        assert_eq!(meta["episodes"][0]["rating"], 9.0);
        assert_eq!(meta["episodes"][1]["rating"], Value::Null, "nobody voted");
        assert_eq!(
            meta["poster"],
            Value::Null,
            "a picture that says no picture"
        );
        let background = "https://image.tmdb.org/t/p/w1920_and_h1080_bestv2/b.jpg";
        assert_eq!(meta["background"], background);
    }
    let home = backend.get("/v1/home").await;
    let items = home["rows"][0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        assert_eq!(item["title"]["rating"], 9.5, "{item}");
        assert_eq!(item["title"]["genres"], json!(["Crime", "Drama"]));
    }
}

#[tokio::test]
async fn a_broken_or_mute_addon_does_not_stop_the_others() {
    let (mute, broken, good) = (
        with_catalog("mute").await,
        with_catalog("broken").await,
        with_catalog("good").await,
    );
    let meta = json!({"meta": {"id": "tt1", "type": "movie", "name": "Found"}});
    mute.set("/meta/movie/tt1.json", Answer::Never);
    broken.set("/meta/movie/tt1.json", Answer::Text("<html>"));
    good.set("/meta/movie/tt1.json", Answer::Json(meta));
    let search = "/catalog/movie/top/search=found.json";
    for path in [search, "/catalog/movie/find/search=found.json"] {
        mute.set(path, Answer::Never);
        broken.set(path, Answer::Status(403));
    }
    good.set(
        search,
        Answer::Json(json!({"metas": [title("tt2", "Lost and found"), title("tt1", "Found")]})),
    );

    let backend = Backend::start().await;
    let mute_id = add(&backend, &mute).await;
    let broken_id = add(&backend, &broken).await;
    add(&backend, &good).await;

    let start = Instant::now();
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "Found");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );

    let start = Instant::now();
    let found = backend.get("/v1/search?q=found").await;
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    let names: Vec<_> = found["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(names, ["Found", "Lost and found"], "the exact name first");
    assert_eq!(
        found["problems"],
        json!([
            {"addon_id": mute_id, "code": "upstream_timeout"},
            {"addon_id": broken_id, "code": "upstream_error"},
        ])
    );
    let addons = backend.get("/v1/addons").await;
    assert_eq!(addons[1]["problem"], "upstream_error");
}

#[tokio::test]
async fn an_old_answer_is_given_at_once_then_replaced() {
    let fake = FakeAddon::start(manifest("one")).await;
    let named = |name: &str| json!({"meta": {"id": "tt1", "type": "movie", "name": name}});
    fake.set("/meta/movie/tt1.json", Answer::Json(named("Old")));
    let backend = Backend::start().await;
    add(&backend, &fake).await;
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "Old");
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "Old");
    assert_eq!(
        fake.asked("/meta/movie/tt1.json"),
        1,
        "fresh: not asked again"
    );

    let expire = async || {
        sqlx::query("UPDATE cache SET fresh_until = 0")
            .execute(backend.core.db.cache())
            .await
            .unwrap();
        backend.core.clear_memory();
    };
    expire().await;
    let mut events = backend.core.events.subscribe();
    fake.set(
        "/meta/movie/tt1.json",
        Answer::Slow(Duration::from_millis(300), named("New")),
    );
    let start = Instant::now();
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "Old");
    assert!(start.elapsed() < Duration::from_millis(250));
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    let event = serde_json::to_value(event).unwrap();
    assert_eq!(
        event,
        json!({"type": "content_updated", "path": "/v1/meta/movie/tt1"})
    );
    assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "New");

    // Without Internet, the old answer goes on.
    expire().await;
    fake.set("/meta/movie/tt1.json", Answer::Status(403));
    for _ in 0..3 {
        assert_eq!(backend.get("/v1/meta/movie/tt1").await["name"], "New");
    }
}

#[tokio::test]
async fn sport_has_its_own_place_and_locked_sources_are_not_tried() {
    let mut sport = manifest("sport.addon");
    sport["resources"] = json!(["catalog", "stream"]);
    sport["types"] = json!(["sport"]);
    sport["idPrefixes"] = json!(["match"]);
    sport["catalogs"] = json!([{"type": "sport", "id": "live", "name": "Live Now",
        "extra": [{"name": "search"}]}]);
    let fake = FakeAddon::start(sport).await;
    let game = json!({"id": "match:1", "type": "sport", "name": "A vs B", "releaseInfo": "LIVE"});
    let list = json!({ "metas": [game] });
    fake.set("/catalog/sport/live.json", Answer::Json(list.clone()));
    fake.set("/catalog/sport/live/search=vs.json", Answer::Json(list));
    let streams = json!({"streams": [
        {"name": "🔒 2160p", "title": "Upgrade", "url": "https://shop.example/"},
        {"name": "1080p", "url": "https://live.example/a.m3u8"},
    ]});
    fake.set("/stream/sport/match%3A1.json", Answer::Json(streams));
    let backend = Backend::start().await;
    let id = add(&backend, &fake).await;

    let page = backend.get(&format!("/v1/catalogs/{id}/sport/live")).await;
    assert_eq!(page["items"][0]["release_info"], "LIVE");
    let rows = backend.get("/v1/home/rows").await;
    let rows = rows.as_array().unwrap();
    assert!(rows.iter().all(|row| row["kind"] != "catalog"), "{rows:?}");
    let all = backend.get("/v1/search?q=vs").await;
    assert_eq!(all["items"], json!([]), "not among movies");
    let found = backend.get("/v1/search?q=vs&type=sport").await;
    assert_eq!(found["items"][0]["id"], "match:1");

    let sources = backend.get("/v1/sources/sport/match%3A1").await;
    let shelves = sources["shelves"].as_array().unwrap();
    let rows: Vec<&Value> = shelves
        .iter()
        .flat_map(|shelf| shelf["sources"].as_array().unwrap())
        .collect();
    let of = |height: u16| rows.iter().find(|row| row["height"] == height).unwrap();
    assert_eq!(of(2160)["problem"], "source_unsupported");
    assert_eq!(of(1080)["recommended"], true);
}
