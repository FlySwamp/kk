//! Two players of each team, only with a picture of this season: a wrong one is worse than none.
//! Looked for behind, and kept a week.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Datelike, TimeZone, Utc};
use reqwest::Method;
use reqwest::header::LAST_MODIFIED;
use serde_json::Value;
use url::Url;

use super::{
    Directory, LEAGUES, Player, Team, addon, espn, number_or_text, path_of, text, unexpected,
};
use crate::error::{Code, Result};
use crate::events::Event;
use crate::network::client::Call;
use crate::storage::cache::{DAY, Keep, cache_key};
use crate::{Core, lock, now_ms};

const PLAYERS: Keep = Keep {
    fresh: 7 * DAY,
    stale: 30 * DAY,
};
const EACH: usize = 2;
/// Pictures looked at for one football team, at most.
const LOOKS: usize = 6;
/// Football teams found between two announcements.
const BATCH: usize = 8;
/// Refusals in a row before giving up until the next call.
const PATIENCE: u32 = 5;
const JOB: &str = "sport|players";

/// The statistics that name the stars of a league, by ESPN.
const RANKED: [(&str, &str); 4] = [
    ("basketball/nba", "offensive.avgPoints:desc"),
    ("football/nfl", "passing.passingYards:desc"),
    ("football/nfl", "receiving.receivingYards:desc"),
    ("baseball/mlb", "batting.homeRuns:desc"),
];

fn key(id: &str) -> String {
    cache_key(&format!("sport|players|{id}"))
}

impl Core {
    /// Puts the players known. `true` when they have to be looked for.
    pub(super) async fn put_players(&self, team: &mut Team) -> bool {
        match self.kept::<Vec<Player>>(&key(&team.id)).await {
            Some((players, fresh_until)) => {
                team.players = players.as_ref().clone();
                fresh_until <= now_ms()
            }
            None => true,
        }
    }

    async fn keep_players(&self, id: &str, players: Vec<Player>) {
        self.keep(&key(id), PLAYERS, &Arc::new(players)).await;
    }

    /// One search at a time, in the order given.
    pub(super) fn find_players(&self, teams: Vec<Team>, directory: Directory) {
        if teams.is_empty() || !lock(&self.refreshing).insert(JOB.to_owned()) {
            return;
        }
        let core = self.clone();
        tokio::spawn(async move {
            core.all_players(teams, &directory).await;
            lock(&core.refreshing).remove(JOB);
        });
    }

    async fn all_players(&self, mut teams: Vec<Team>, directory: &Directory) {
        let mut ids = std::collections::HashSet::new();
        teams.retain(|team| ids.insert(team.id.clone()));
        for league in LEAGUES.iter().map(|league| league.path) {
            if !RANKED.iter().any(|(path, _)| *path == league)
                || !teams.iter().any(|team| path_of(&team.id) == league)
            {
                continue;
            }
            match self.stars(league).await {
                Ok(mut stars) => {
                    let found = !stars.is_empty();
                    for team in teams.iter().filter(|team| path_of(&team.id) == league) {
                        stars.entry(team.id.clone()).or_default();
                    }
                    for (id, players) in stars {
                        self.keep_players(&id, players).await;
                    }
                    self.announce(found);
                }
                Err(error) => tracing::debug!(league, code = ?error.code, "no players"),
            }
        }
        let mut found = false;
        for team in teams
            .iter()
            .filter(|team| path_of(&team.id) == "hockey/nhl")
        {
            let Some(listed) = directory.team(&team.id) else {
                continue;
            };
            match self.skaters(&listed.code).await {
                Ok(players) => {
                    found |= !players.is_empty();
                    self.keep_players(&team.id, players).await;
                }
                Err(error) => tracing::debug!(code = ?error.code, "no players of hockey"),
            }
        }
        self.announce(found);
        let (mut batch, mut refused, mut found) = (0, 0, false);
        let mut football = teams
            .iter()
            .filter(|team| path_of(&team.id).starts_with("soccer/"));
        let mut next = football.next();
        while let Some(team) = next {
            match self.footballers(team).await {
                Ok(players) => {
                    tracing::debug!(team = team.name, players = players.len(), "footballers");
                    found |= !players.is_empty();
                    refused = 0;
                    self.keep_players(&team.id, players).await;
                }
                // The free key is used up: the same team again in a minute.
                Err(error)
                    if matches!(error.code, Code::UpstreamRateLimited | Code::UpstreamPaused) =>
                {
                    tracing::debug!(code = ?error.code, "TheSportsDB asks to wait");
                    refused += 1;
                    if refused > PATIENCE {
                        break;
                    }
                    self.announce(found);
                    found = false;
                    tokio::time::sleep(self.tuning.sport.sportsdb_pace * 30).await;
                    continue;
                }
                Err(error) => tracing::debug!(code = ?error.code, "no players of football"),
            }
            next = football.next();
            batch += 1;
            if batch == BATCH {
                self.announce(found);
                (batch, found) = (0, false);
            }
        }
        self.announce(found);
    }

    fn announce(&self, found: bool) {
        if found {
            self.events.send(Event::SportChanged);
        }
    }

    /// The two best of each team of a league, by team id.
    async fn stars(&self, league: &str) -> Result<HashMap<String, Vec<Player>>> {
        let mut teams: HashMap<String, Vec<Player>> = HashMap::new();
        for (path, sort) in RANKED.iter().filter(|(path, _)| *path == league) {
            let ask = format!("{path}/statistics/byathlete?limit=200&sort={sort}");
            let answer = self.sport_json(&self.tuning.sport.espn_stats, &ask).await?;
            for (number, player) in espn::athletes(&answer)? {
                let players = teams.entry(format!("espn:{path}:{number}")).or_default();
                if players.len() < EACH && players.iter().all(|p| p.name != player.name) {
                    players.push(player);
                }
            }
        }
        Ok(teams)
    }

    async fn skaters(&self, code: &str) -> Result<Vec<Player>> {
        // ESPN shortens some of the codes of the league.
        let code = match code {
            "NJ" => "NJD",
            "TB" => "TBL",
            "SJ" => "SJS",
            "LA" => "LAK",
            "UTAH" => "UTA",
            code => code,
        };
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Ok(Vec::new());
        }
        let ask = format!("club-stats/{code}/now");
        let answer = self.sport_json(&self.tuning.sport.nhl, &ask).await?;
        skaters(&answer, &season(now_ms()))
    }

    /// One question to TheSportsDB, after the pause its free key asks for.
    async fn sportsdb(&self, path: &str) -> Result<Value> {
        tokio::time::sleep(self.tuning.sport.sportsdb_pace).await;
        self.sport_json(&self.tuning.sport.sportsdb, path).await
    }

    async fn footballers(&self, team: &Team) -> Result<Vec<Player>> {
        let number = team.id.rsplit(':').next().unwrap_or_default();
        let mut theirs = None;
        let mut names = vec![&team.name, &team.short_name];
        names.dedup();
        for name in names {
            let query: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
            let found = self.sportsdb(&format!("searchteams.php?t={query}")).await?;
            theirs = their_team(&found, number, name);
            if theirs.is_some() {
                break;
            }
        }
        let Some(theirs) = theirs else {
            return Ok(Vec::new());
        };
        let ask = format!("lookup_all_players.php?id={theirs}");
        let answer = self.sportsdb(&ask).await?;
        let since = season_start(now_ms());
        let mut players = Vec::new();
        for (name, picture) in candidates(&answer).into_iter().take(LOOKS) {
            if self
                .put_online(&picture)
                .await
                .is_some_and(|at| at >= since)
            {
                players.push(Player { name, picture });
                if players.len() == EACH {
                    break;
                }
            }
        }
        Ok(players)
    }

    /// When a picture was last put online.
    async fn put_online(&self, picture: &str) -> Option<i64> {
        let mut call = Call::new(Method::HEAD, Url::parse(picture).ok()?);
        call.given_by = Some(self.tuning.sport.sportsdb.clone());
        call.limits.total = std::time::Duration::from_secs(10);
        let reply = self.net.send(call).await.ok()?.ok().ok()?;
        let written = reply.headers.get(LAST_MODIFIED)?.to_str().ok()?;
        let at = DateTime::parse_from_rfc2822(written).ok()?;
        Some(at.timestamp_millis())
    }
}

/// Seasons of the northern hemisphere start in the summer: `2026` from July 2026 to June 2027.
fn first_year(now: i64) -> i32 {
    let today = DateTime::from_timestamp_millis(now).unwrap_or_default();
    today.year() - i32::from(today.month() < 7)
}

fn season_start(now: i64) -> i64 {
    let start = Utc.with_ymd_and_hms(first_year(now), 7, 1, 0, 0, 0);
    start.single().map_or(i64::MAX, |at| at.timestamp_millis())
}

/// `20262027`
fn season(now: i64) -> String {
    let year = first_year(now);
    format!("{year}{}", year + 1)
}

/// The two skaters with the most points, if the numbers are those of this season.
fn skaters(answer: &Value, season: &str) -> Result<Vec<Player>> {
    let list = answer["skaters"]
        .as_array()
        .ok_or_else(|| unexpected("NHL"))?;
    if number_or_text(&answer["season"]).as_deref() != Some(season) {
        return Ok(Vec::new());
    }
    let mut skaters: Vec<&Value> = list.iter().collect();
    skaters.sort_by_key(|skater| std::cmp::Reverse(skater["points"].as_u64()));
    Ok(skaters
        .into_iter()
        .filter_map(|skater| {
            let first = text(&skater["firstName"]["default"])?;
            let last = text(&skater["lastName"]["default"])?;
            Some(Player {
                name: format!("{first} {last}"),
                picture: text(&skater["headshot"])?,
            })
        })
        .take(EACH)
        .collect())
}

/// Their number for a team of men's football: the one they tie to ESPN's, or the same name.
fn their_team(found: &Value, espn: &str, name: &str) -> Option<String> {
    let teams = found["teams"].as_array()?;
    let football = |team: &&Value| team["strSport"] == "Soccer" && team["strGender"] != "Female";
    let tied = teams
        .iter()
        .filter(football)
        .find(|team| number_or_text(&team["idESPN"]).as_deref() == Some(espn));
    let named = || {
        teams.iter().filter(football).find(|team| {
            // A team they tie to another one of ESPN is another one.
            let untied = number_or_text(&team["idESPN"]).is_none_or(|id| id == "0");
            let theirs = team["strTeam"].as_str().unwrap_or_default();
            untied && addon::plain(theirs) == addon::plain(name)
        })
    };
    let id = number_or_text(&tied.or_else(named)?["idTeam"])?;
    id.bytes().all(|b| b.is_ascii_digit()).then_some(id)
}

/// Players with a cut-out picture, those who score first.
fn candidates(answer: &Value) -> Vec<(String, String)> {
    let mut players: Vec<&Value> = answer["player"].as_array().into_iter().flatten().collect();
    players.sort_by_key(|player| {
        let position = player["strPosition"].as_str().unwrap_or_default();
        let scores = ["Forward", "Wing", "Striker", "Attack"];
        !scores.iter().any(|word| position.contains(word))
    });
    players
        .into_iter()
        .filter_map(|player| Some((text(&player["strPlayer"])?, text(&player["strCutout"])?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_this_season_and_only_the_right_team() {
        // 2026-12-28
        let now = 1_798_416_000_000;
        assert_eq!(season(now), "20262027");
        assert_eq!(season_start(now), 1_782_864_000_000);
        let skater = |name: &str, points: u32| {
            json!({"firstName": {"default": name}, "lastName": {"default": "X"},
                   "headshot": format!("https://x/{name}.png"), "points": points})
        };
        let answer = json!({"season": "20262027",
            "skaters": [skater("c", 1), skater("a", 9), skater("b", 5)]});
        let best: Vec<_> = skaters(&answer, &season(now)).unwrap();
        let names: Vec<_> = best.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a X", "b X"]);
        assert!(skaters(&answer, "20272028").unwrap().is_empty());
        assert!(skaters(&json!({}), "20262027").is_err());

        let team = |id: &str, espn: &str, name: &str| json!({"idTeam": id, "idESPN": espn, "strTeam": name, "strSport": "Soccer"});
        let found = json!({"teams": [team("1", "", "Arsenal"), team("2", "359", "Arsenal FC")]});
        assert_eq!(their_team(&found, "359", "Arsenal").as_deref(), Some("2"));
        assert_eq!(their_team(&found, "1", "Arsenal").as_deref(), Some("1"));
        let other = json!({"teams": [team("3", "77", "Arsenal")]});
        assert_eq!(their_team(&other, "359", "Arsenal"), None);
        assert_eq!(their_team(&json!({"teams": null}), "359", "Arsenal"), None);
    }
}
