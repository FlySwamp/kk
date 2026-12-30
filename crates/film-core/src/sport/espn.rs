//! What ESPN says: teams, scoreboards of one day, UFC cards. An unofficial service: a hole in an
//! entry loses that entry, never the whole answer.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;

use super::{
    Bout, Directory, Fighter, League, MINUTE, Player, Shape, Side, SportEvent, Status, Team,
    country, number_or_text, text, time, unexpected,
};
use crate::error::Result;
use crate::storage::cache::{DAY, Keep};
use crate::{Core, now_ms};

/// Scores while a game is on.
const LIVE_SCORES: i64 = MINUTE / 3;
const PLANNED_SCORES: i64 = 5 * MINUTE;
const ROUTE: &str = "/v1/sport";
const PICTURES: &str = "https://a.espncdn.com/i/headshots/mma/players/stance";

/// A team, and the letters ESPN gives it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Listed {
    pub team: Team,
    pub code: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Board {
    pub logo: Option<String>,
    pub games: Vec<Game>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Game {
    id: String,
    starts_at: Option<i64>,
    status: Status,
    clock: Option<String>,
    place: Option<String>,
    home: Side,
    away: Side,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Card {
    pub id: String,
    name: String,
    pub starts_at: i64,
    status: Status,
    place: Option<String>,
    logo: Option<String>,
    bouts: Vec<Bout>,
}

impl Game {
    /// With our teams in place of theirs, when we know them.
    pub fn event(
        &self,
        league: &League,
        logo: Option<String>,
        directory: &Directory,
    ) -> SportEvent {
        let mut side = self.home.clone();
        let mut other = self.away.clone();
        for side in [&mut side, &mut other] {
            if let Some(listed) = directory.team(&side.team.id) {
                side.team = listed.team.clone();
            }
        }
        SportEvent {
            id: self.id.clone(),
            sport: league.sport.to_owned(),
            league: league.name.to_owned(),
            league_logo: logo,
            name: format!("{} vs {}", side.team.name, other.team.name),
            starts_at: self.starts_at,
            status: self.status,
            clock: self.clock.clone(),
            place: self.place.clone(),
            shape: Shape::Duel {
                home: side,
                away: other,
            },
            rank: 0.,
            mine: false,
            picture: None,
            watch: None,
        }
    }
}

impl Card {
    pub fn event(&self) -> SportEvent {
        let number = self.name.strip_prefix("UFC ");
        SportEvent {
            id: self.id.clone(),
            sport: "fight".to_owned(),
            league: "UFC".to_owned(),
            league_logo: self.logo.clone(),
            name: self.name.clone(),
            starts_at: Some(self.starts_at),
            status: self.status,
            clock: None,
            place: self.place.clone(),
            shape: Shape::Fight {
                card: self.bouts.clone(),
                numbered: number.is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit())),
            },
            rank: 0.,
            mine: false,
            picture: None,
            watch: None,
        }
    }
}

/// Asked again soon while something is on or about to be.
fn scores(busy: bool) -> Keep {
    Keep {
        fresh: if busy { LIVE_SCORES } else { PLANNED_SCORES },
        stale: DAY,
    }
}

fn busy(status: Status, starts_at: Option<i64>, now: i64) -> bool {
    status == Status::Live
        || (status == Status::Planned && starts_at.is_some_and(|at| at < now + 5 * MINUTE))
}

impl Core {
    pub(super) async fn board(
        &self,
        league: &'static League,
        date: &str,
        turns: Arc<Semaphore>,
    ) -> Result<Arc<Board>> {
        let key = format!("sport|board|{}|{date}", league.path);
        let path = format!("{}/scoreboard?dates={date}", league.path);
        let keep = |board: &Board| {
            let now = now_ms();
            scores(board.games.iter().any(|g| busy(g.status, g.starts_at, now)))
        };
        self.cached_by(&key, keep, ROUTE, async move |core| {
            // Never closed: a turn always comes.
            let _turn = turns.acquire().await;
            let answer = core.sport_json(&core.tuning.sport.espn, &path).await?;
            board(&answer, league)
        })
        .await
    }

    pub(super) async fn ufc_month(&self, month: &str) -> Result<Arc<Vec<Card>>> {
        let key = format!("sport|ufc|{month}");
        let path = format!("mma/ufc/scoreboard?dates={month}");
        let keep = |list: &Vec<Card>| {
            let now = now_ms();
            scores(list.iter().any(|c| busy(c.status, Some(c.starts_at), now)))
        };
        self.cached_by(&key, keep, ROUTE, async move |core| {
            let answer = core.sport_json(&core.tuning.sport.espn, &path).await?;
            cards(&answer)
        })
        .await
    }
}

/// The logo drawn on dark when there is one.
fn logo(logos: &Value) -> Option<String> {
    let logos = logos.as_array()?;
    let dark = logos.iter().find(|logo| {
        let kinds = logo["rel"].as_array();
        kinds.is_some_and(|kinds| kinds.iter().any(|kind| kind == "dark"))
    });
    text(&dark.or_else(|| logos.first())?["href"])
}

fn color(value: &Value) -> Option<String> {
    let hex = text(value)?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_lowercase()))
}

fn team(value: &Value, league: &League) -> Option<Listed> {
    let number = number_or_text(&value["id"])?;
    let name = text(&value["displayName"])?;
    Some(Listed {
        team: Team {
            id: format!("espn:{}:{number}", league.path),
            short_name: text(&value["shortDisplayName"]).unwrap_or_else(|| name.clone()),
            name,
            colors: [&value["color"], &value["alternateColor"]]
                .into_iter()
                .filter_map(color)
                .collect(),
            logo: logo(&value["logos"])
                .or_else(|| text(&value["logoDark"]))
                .or_else(|| text(&value["logo"])),
            sport: league.sport.to_owned(),
            league: league.name.to_owned(),
            players: Vec::new(),
        },
        code: text(&value["abbreviation"]).unwrap_or_default(),
    })
}

pub(super) fn teams(answer: &Value, league: &League) -> Result<Vec<Listed>> {
    let list = answer["sports"][0]["leagues"][0]["teams"]
        .as_array()
        .ok_or_else(|| unexpected("ESPN"))?;
    Ok(list
        .iter()
        .filter_map(|entry| team(&entry["team"], league))
        .collect())
}

fn status(value: &Value) -> Status {
    match value["type"]["state"].as_str() {
        Some("in") => Status::Live,
        Some("post") => Status::Over,
        _ => Status::Planned,
    }
}

/// What a scoreboard writes next to the score of a game that is on.
fn clock(sport: &str, value: &Value) -> Option<String> {
    let kind = value["type"]["name"].as_str().unwrap_or_default();
    let words = text(&value["type"]["shortDetail"]);
    // Between two parts, and for baseball, which has no clock, their words say it best.
    if sport == "baseball" || kind.contains("HALFTIME") || kind.contains("END_PERIOD") {
        return words;
    }
    let Some(clock) = text(&value["displayClock"]) else {
        return words;
    };
    if matches!(sport, "football" | "rugby") {
        return Some(clock);
    }
    let period = value["period"].as_u64().unwrap_or_default();
    let (letter, regular) = if sport == "hockey" {
        ("P", 3)
    } else {
        ("Q", 4)
    };
    match period {
        0 => words,
        n if n > regular => Some(format!("OT {clock}")),
        n => Some(format!("{letter}{n} {clock}")),
    }
}

fn board(answer: &Value, league: &League) -> Result<Board> {
    let events = answer["events"]
        .as_array()
        .ok_or_else(|| unexpected("ESPN"))?;
    let game = |event: &Value| {
        let game = &event["competitions"][0];
        let status = status(&event["status"]);
        let side = |place: &str| {
            let entry = game["competitors"]
                .as_array()?
                .iter()
                .find(|entry| entry["homeAway"] == place)?;
            Some(Side {
                team: team(&entry["team"], league)?.team,
                score: text(&entry["score"]).filter(|_| status != Status::Planned),
            })
        };
        Some(Game {
            id: format!("espn:{}:{}", league.path, number_or_text(&event["id"])?),
            starts_at: time(&event["date"]),
            status,
            clock: (status == Status::Live)
                .then(|| clock(league.sport, &event["status"]))
                .flatten(),
            place: text(&game["venue"]["fullName"]),
            home: side("home")?,
            away: side("away")?,
        })
    };
    Ok(Board {
        logo: logo(&answer["leagues"][0]["logos"]),
        games: events.iter().filter_map(game).collect(),
    })
}

fn fighter(entry: &Value) -> Option<Fighter> {
    let id = number_or_text(&entry["id"])?;
    // It goes into the address of a picture.
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let athlete = &entry["athlete"];
    let name = text(&athlete["displayName"]).filter(|name| name != "TBA")?;
    // `https://a.espncdn.com/i/teamlogos/countries/500/cro.png`
    let flag = athlete["flag"]["href"].as_str().unwrap_or_default();
    let code = flag
        .rsplit('/')
        .next()
        .and_then(|file| file.split_once('.'));
    Some(Fighter {
        left: format!("{PICTURES}/left/{id}.png"),
        right: format!("{PICTURES}/right/{id}.png"),
        record: text(&entry["records"][0]["summary"]),
        country: code.and_then(|(code, _)| country(code)),
        name,
        id,
    })
}

fn bout(value: &Value) -> Option<Bout> {
    let mut entries: Vec<&Value> = value["competitors"].as_array()?.iter().collect();
    // The first of the two is the one ESPN calls the first: it stands on the left.
    entries.sort_by_key(|entry| entry["order"].as_u64());
    let [left, right] = entries.as_slice() else {
        return None;
    };
    Some(Bout {
        weight_class: text(&value["type"]["abbreviation"]),
        rounds: value["format"]["regulation"]["periods"]
            .as_u64()
            .and_then(|rounds| u32::try_from(rounds).ok()),
        fighters: [fighter(left)?, fighter(right)?],
    })
}

fn cards(answer: &Value) -> Result<Vec<Card>> {
    let events = answer["events"]
        .as_array()
        .ok_or_else(|| unexpected("ESPN"))?;
    let logo = logo(&answer["leagues"][0]["logos"]);
    let card = |event: &Value| {
        let competitions = event["competitions"].as_array()?;
        // ESPN ends with the main event.
        let bouts: Vec<Bout> = competitions.iter().rev().filter_map(bout).collect();
        if bouts.is_empty() {
            return None;
        }
        Some(Card {
            id: format!("espn:mma/ufc:{}", number_or_text(&event["id"])?),
            name: text(&event["name"])?,
            starts_at: time(&event["date"])?,
            status: status(&event["status"]),
            place: text(&competitions.first()?["venue"]["fullName"]),
            logo: logo.clone(),
            bouts,
        })
    };
    Ok(events.iter().filter_map(card).collect())
}

/// The players of a list of statistics, best first, with the number of their team.
pub(super) fn athletes(answer: &Value) -> Result<Vec<(String, Player)>> {
    let list = answer["athletes"]
        .as_array()
        .ok_or_else(|| unexpected("ESPN"))?;
    Ok(list
        .iter()
        .filter_map(|entry| {
            let athlete = &entry["athlete"];
            let player = Player {
                name: text(&athlete["displayName"])?,
                picture: text(&athlete["headshot"]["href"])?,
            };
            Some((number_or_text(&athlete["teamId"])?, player))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::sport::LEAGUES;

    #[test]
    fn the_clock_says_it_as_each_sport_does() {
        let at = |kind: &str, clock: &str, period: u32| {
            json!({"type": {"name": kind, "shortDetail": "HT"}, "displayClock": clock,
                   "period": period})
        };
        let on = |sport, value| clock(sport, &value);
        assert_eq!(on("football", at("IN", "63'", 2)).as_deref(), Some("63'"));
        assert_eq!(
            on("hockey", at("IN", "12:41", 2)).as_deref(),
            Some("P2 12:41")
        );
        assert_eq!(
            on("basketball", at("IN", "4:10", 3)).as_deref(),
            Some("Q3 4:10")
        );
        assert_eq!(
            on("american_football", at("IN", "2:00", 5)).as_deref(),
            Some("OT 2:00")
        );
        assert_eq!(
            on("football", at("STATUS_HALFTIME", "45'", 1)).as_deref(),
            Some("HT")
        );
        assert_eq!(on("baseball", at("IN", "0:00", 5)).as_deref(), Some("HT"));
    }

    #[test]
    fn a_damaged_answer_is_refused_and_a_damaged_entry_left_out() {
        let league = &LEAGUES[0];
        for broken in [json!({}), json!({"events": 3}), json!([1]), json!("x")] {
            assert!(board(&broken, league).is_err(), "{broken}");
            assert!(cards(&broken).is_err(), "{broken}");
            assert!(teams(&broken, league).is_err(), "{broken}");
            assert!(athletes(&broken).is_err(), "{broken}");
        }
        let team = |id: &str, place: &str| {
            json!({"homeAway": place, "score": "1",
                   "team": {"id": id, "displayName": id, "color": "zzz"}})
        };
        let games = json!({"events": [
            {"id": "1"},
            null,
            {"id": "2", "date": "nonsense", "competitions": [{"competitors": [team("7", "home")]}]},
            {"id": "3", "date": "2027-01-01T20:00Z", "status": {"type": {"state": "pre"}},
             "competitions": [{"competitors": [team("7", "away"), team("8", "home")]}]},
        ]});
        let read = board(&games, league).unwrap();
        assert_eq!(read.games.len(), 1);
        assert_eq!(read.games[0].home.team.id, "espn:soccer/eng.1:8");
        assert_eq!(read.games[0].home.score, None, "not started");
        assert!(read.games[0].home.team.colors.is_empty());
    }

    #[test]
    fn a_card_starts_with_its_main_event() {
        let fighter = |id: &str, order: u32| {
            json!({"id": id, "order": order, "records": [{"summary": "1-0-0"}],
                   "athlete": {"displayName": format!("Name {id}"),
                               "flag": {"href": "https://x/countries/500/bra.png"}}})
        };
        let bout = |a: &str, b: &str| {
            json!({"competitors": [fighter(a, 2), fighter(b, 1)],
                   "format": {"regulation": {"periods": 5}}})
        };
        let answer = json!({"events": [{"id": "9", "name": "UFC 336: A vs. B",
            "date": "2027-01-30T21:00Z",
            "competitions": [bout("1", "2"), bout("3", "4")]}]});
        let read = cards(&answer).unwrap();
        let [main, first] = read[0].bouts.as_slice() else {
            panic!("two bouts")
        };
        assert_eq!((main.fighters[0].id.as_str(), main.rounds), ("4", Some(5)));
        assert_eq!(main.fighters[1].country.as_deref(), Some("br"));
        assert_eq!(first.fighters[0].id, "2");
        assert!(matches!(
            read[0].event().shape,
            Shape::Fight { numbered: true, .. }
        ));
    }
}
