//! Sport, against services on this machine. A path that is not set answers 404: that source is down.
#![allow(clippy::unwrap_used)]

mod common;

use common::Backend;
use common::fake::{Answer, FakeAddon, manifest};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use url::Url;

fn now_plus(minutes: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::TimeDelta::minutes(minutes)
}

/// Every service of sport on one fake server. Nothing reaches the Internet.
async fn services() -> (FakeAddon, Backend) {
    let fake = FakeAddon::start(manifest("sport-services")).await;
    let base = |name: &str| Url::parse(&fake.url(&format!("/{name}/"))).unwrap();
    let sources = (
        base("espn"),
        base("stats"),
        base("openf1"),
        base("f1"),
        base("nhl"),
        base("sportsdb"),
    );
    let backend = Backend::start_with(move |core| {
        let (espn, stats, openf1, f1, nhl, sportsdb) = sources.clone();
        core.tuning.sport.espn = espn;
        core.tuning.sport.espn_stats = stats;
        core.tuning.sport.openf1 = openf1;
        core.tuning.sport.f1_media = f1;
        core.tuning.sport.nhl = nhl;
        core.tuning.sport.sportsdb = sportsdb;
        core.tuning.sport.sportsdb_pace = std::time::Duration::ZERO;
    })
    .await;
    (fake, backend)
}

/// One Premier League game in twenty minutes, on every day asked.
fn set_football(fake: &FakeAddon) {
    let team = |id: &str, name: &str, short: &str| {
        json!({"team": {"id": id, "displayName": name, "shortDisplayName": short,
            "color": "e20520", "alternateColor": "132257", "abbreviation": short,
            "logos": [{"href": format!("https://logo/{id}.png"), "rel": ["full", "default"]},
                      {"href": format!("https://logo/{id}-dark.png"), "rel": ["full", "dark"]}]}})
    };
    let teams = json!({"sports": [{"leagues": [{"teams": [
        team("359", "Arsenal", "Arsenal"),
        team("367", "Tottenham Hotspur", "Tottenham"),
    ]}]}]});
    fake.set("/espn/soccer/eng.1/teams", Answer::Json(teams));
    let side = |id: &str, place: &str, name: &str| {
        json!({"homeAway": place, "score": "0",
               "team": {"id": id, "displayName": name, "shortDisplayName": name}})
    };
    let board = json!({
        "leagues": [{"logos": [{"href": "https://logo/pl.png", "rel": ["full", "dark"]}]}],
        "events": [{
            "id": "401", "date": now_plus(20).format("%Y-%m-%dT%H:%MZ").to_string(),
            "status": {"type": {"state": "pre"}},
            "competitions": [{"venue": {"fullName": "Emirates"}, "competitors": [
                side("359", "home", "Arsenal"),
                side("367", "away", "Tottenham Hotspur"),
            ]}],
        }],
    });
    fake.set("/espn/soccer/eng.1/scoreboard", Answer::Json(board));
}

async fn add_sport_addon(backend: &Backend) -> FakeAddon {
    let mut about = manifest("matches");
    about["types"] = json!(["sport"]);
    about["resources"] = json!(["catalog", "stream"]);
    about["idPrefixes"] = json!(["match"]);
    about["catalogs"] = json!([{"type": "sport", "id": "all", "name": "All"}]);
    let addon = FakeAddon::start(about).await;
    let meta = |id: &str, name: &str, sport: &str, release: String| {
        json!({"type": "sport", "id": id, "name": name, "posterShape": "landscape",
               "poster": format!("https://img/{id}.jpg"), "releaseInfo": release,
               "links": [{"name": sport, "category": "genres", "url": "stremio:///x"}]})
    };
    let at = now_plus(30).format("%d %b %Y · %H:%M UTC").to_string();
    let metas = json!({"metas": [
        meta("match1", "Spurs vs Arsenal", "Football", at),
        meta("match2", "PDC World Championships", "Darts", "LIVE".to_owned()),
    ]});
    addon.set("/catalog/sport/all.json", Answer::Json(metas));
    let (status, body) = backend.add(&addon.link).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    addon
}

#[tokio::test]
async fn a_source_down_or_damaged_does_not_take_the_day_with_it() {
    let (fake, backend) = services().await;
    set_football(&fake);
    fake.set(
        "/espn/hockey/nhl/scoreboard",
        Answer::Text("{\"events\": ["),
    );
    fake.set("/openf1/meetings", Answer::Status(500));
    let addon = add_sport_addon(&backend).await;

    let day = backend.get("/v1/sport").await;
    let problems = day["problems"].as_array().unwrap();
    for source in ["NHL:", "NBA:", "UFC:", "Formula 1:"] {
        assert!(
            problems
                .iter()
                .any(|p| p.as_str().unwrap().starts_with(source)),
            "{source} in {problems:?}"
        );
    }
    assert!(
        !problems
            .iter()
            .any(|p| p.as_str().unwrap().starts_with("Premier"))
    );
    let events = day["events"].as_array().unwrap();
    let ids: Vec<_> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["addon:match2", "espn:soccer/eng.1:401"], "{day}");
    assert_eq!(
        (&events[0]["shape"]["shape"], &events[0]["status"]),
        (&json!("show"), &json!("live"))
    );
    let game = &events[1];
    assert_eq!(game["shape"]["shape"], "duel");
    assert_eq!(game["watch"]["id"], "match1");
    assert_eq!(game["picture"], "https://img/match1.jpg");
    assert_eq!(game["league_logo"], "https://logo/pl.png");
    assert_eq!(game["place"], "Emirates");
    let home = &game["shape"]["home"];
    assert_eq!(home["team"]["logo"], "https://logo/359-dark.png");
    assert_eq!(home["team"]["colors"], json!(["#e20520", "#132257"]));
    assert_eq!(home["score"], Value::Null);
    assert_eq!(game["mine"], false);
    let printed = day.to_string();
    assert!(!printed.contains(&addon.key) && !printed.contains(&fake.key));

    // The answer is kept: the same day again asks nothing.
    let before = fake.asked("/espn/soccer/eng.1/scoreboard");
    backend.get("/v1/sport").await;
    assert_eq!(fake.asked("/espn/soccer/eng.1/scoreboard"), before);
}

#[tokio::test]
async fn followed_teams_are_kept_in_order_and_saved() {
    let (fake, backend) = services().await;
    set_football(&fake);
    let call = async |method: Method, path: &str| backend.call(method, path, Value::Null).await.0;
    for team in ["367", "359", "367"] {
        let path = format!("/v1/sport/teams/espn:soccer%2Feng.1:{team}");
        assert_eq!(call(Method::PUT, &path).await, StatusCode::NO_CONTENT);
    }
    let bad = "/v1/sport/teams/nobody";
    assert_eq!(call(Method::PUT, bad).await, StatusCode::BAD_REQUEST);

    let day = backend.get("/v1/sport").await;
    let followed: Vec<_> = day["followed"].as_array().unwrap().iter().collect();
    assert_eq!(followed[0]["name"], "Tottenham Hotspur");
    assert_eq!(followed[1]["id"], "espn:soccer/eng.1:359");
    assert_eq!(day["events"][0]["mine"], true);

    let teams = backend.get("/v1/sport/teams?search=totten").await;
    assert_eq!(teams.as_array().unwrap().len(), 1, "{teams}");
    let competitions = backend.get("/v1/sport/competitions").await;
    assert_eq!(competitions[0]["id"], "espn:soccer/eng.1");
    assert_eq!(competitions[0]["logo"], "https://logo/pl.png");

    let (status, backup) = backend.call(Method::POST, "/v1/backup", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{backup}");
    let first = "/v1/sport/teams/espn:soccer%2Feng.1:367";
    assert_eq!(call(Method::DELETE, first).await, StatusCode::NO_CONTENT);
    assert_eq!(
        backend.get("/v1/sport").await["followed"][0]["name"],
        "Arsenal"
    );
    let (status, answer) = backend.call(Method::POST, "/v1/restore", backup).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let day = backend.get("/v1/sport").await;
    assert_eq!(day["followed"][0]["name"], "Tottenham Hotspur");
}

#[tokio::test]
async fn only_the_sports_and_leagues_that_are_wanted_are_shown() {
    let (fake, backend) = services().await;
    set_football(&fake);
    let _addon = add_sport_addon(&backend).await;
    let mut events = backend.core.events.subscribe();
    let day = async |on: &[&str], off: &[&str]| -> (Vec<String>, Vec<Value>) {
        let change = json!({"sport.on": on, "sport.off": off});
        let (status, body) = backend.call(Method::PATCH, "/v1/settings", change).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let day = backend.get("/v1/sport").await;
        let ids = day["events"].as_array().unwrap().iter();
        let ids = ids.map(|e| e["id"].as_str().unwrap().to_owned());
        (ids.collect(), day["sports"].as_array().unwrap().clone())
    };
    let shown = async |off: &[&str]| day(&[], off).await.0;
    let (darts, game) = ("addon:match2", "espn:soccer/eng.1:401");
    assert_eq!(shown(&[]).await, [darts, game]);
    let sports = day(&[], &["fight"]).await.1;
    assert!(
        sports.contains(&json!("darts")),
        "the addon plays it: {sports:?}"
    );
    for none in ["fight", "tennis", "rugby"] {
        assert!(!sports.contains(&json!(none)), "nothing to show: {none}");
    }
    let sports = day(&["rugby/180659"], &["darts"]).await.1;
    assert!(sports.contains(&json!("rugby")) && !sports.contains(&json!("darts")));
    assert_eq!(shown(&["darts"]).await, [game]);
    assert!(shown(&["football", "darts"]).await.is_empty());
    // The match of the addon goes with its league, unless a followed team plays.
    assert_eq!(shown(&["soccer/eng.1"]).await, [darts]);
    let first = backend.get("/v1/sport/competitions").await;
    assert_eq!(first[0]["name"], "LaLiga");
    let arsenal = "espn:soccer/eng.1:359";
    backend.core.follow_team(arsenal, true).await.unwrap();
    assert_eq!(shown(&["soccer/eng.1"]).await, [darts, game]);
    // The only list of this addon says nothing about its sports.
    assert_eq!(backend.core.sports_played().await.unwrap(), None);
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        told |= event == film_core::events::Event::SportChanged;
    }
    assert!(told, "the pages of sport must know");
}

#[tokio::test]
async fn drivers_and_standing_of_the_last_session() {
    let (fake, backend) = services().await;
    let session = json!([{"session_key": 7, "year": 2026,
        "date_start": "2026-12-06T13:00:00+00:00", "date_end": "2026-12-06T15:00:00+00:00"}]);
    fake.set("/openf1/sessions", Answer::Json(session));
    let drivers = json!([{"driver_number": 1, "first_name": "Lando", "last_name": "Norris",
        "name_acronym": "NOR", "team_name": "McLaren", "team_colour": "F47600",
        "headshot_url": "https://x/lannor01.png.transform/1col/image.png"}]);
    fake.set("/openf1/drivers", Answer::Json(drivers));
    let result = json!([{"driver_number": 1, "position": 1, "gap_to_leader": 0}]);
    fake.set("/openf1/session_result", Answer::Json(result));
    let picture = "/f1/image/upload/c_fill,w_720/q_auto/v1740000001/common/f1/2026/mclaren/lannor01/2026mclarenlannor01right.webp";
    fake.set(picture, Answer::Text("picture"));

    let drivers = backend.get("/v1/sport/f1/drivers").await;
    assert_eq!(drivers[0]["name"], "Lando Norris");
    assert_eq!(drivers[0]["color"], "#f47600");
    assert_eq!(drivers[0]["picture"], fake.url(picture));
    let standing = backend.get("/v1/sport/f1/standing").await;
    assert_eq!(
        standing,
        json!([{"position": 1, "number": 1, "code": "NOR", "color": "#f47600", "gap": null}])
    );
}
