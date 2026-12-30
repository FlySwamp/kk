//! Formula 1: the season, its sessions and circuits from OpenF1, the pictures of formula1.com.

use std::collections::HashMap;
use std::sync::Arc;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use url::Url;

use super::{
    Corner, Driver, MINUTE, Race, Session, Shape, SportEvent, Standing, Status, Track, country,
    date, named, number_or_text, text, time, unexpected,
};
use crate::error::{Code, Error, Result};
use crate::network::client::Call;
use crate::storage::cache::{DAY, HOUR, Keep};
use crate::{Core, now_ms};

const SEASON: Keep = Keep {
    fresh: DAY,
    stale: 30 * DAY,
};
const TRACK: Keep = Keep {
    fresh: DAY,
    stale: 90 * DAY,
};
const DRIVERS: Keep = Keep {
    fresh: DAY,
    stale: 30 * DAY,
};
/// Years looked back for the line of a circuit that has none yet for this one.
const OLDER_TRACKS: i32 = 3;
const TRACK_POINTS: usize = 220;
const BOX: f64 = 1000.0;
/// Kilometres of each circuit, by its number at OpenF1, which does not give them.
// shortcut: written by hand from formula1.com; a new or changed circuit has no length until added.
const LENGTHS: [(u64, f64); 24] = [
    (2, 5.891),
    (4, 4.381),
    (7, 7.004),
    (9, 5.513),
    (10, 5.278),
    (14, 4.309),
    (19, 4.326),
    (22, 3.337),
    (23, 4.361),
    (39, 5.793),
    (46, 5.807),
    (49, 5.451),
    (59, 5.338),
    (61, 4.927),
    (63, 5.412),
    (65, 4.304),
    (70, 5.281),
    (144, 6.003),
    (147, 4.653),
    (149, 6.175),
    (150, 5.419),
    (151, 5.412),
    (152, 6.201),
    (153, 5.414),
];
/// The page of formula1.com of a Grand Prix, by its name without "Grand Prix".
const PAGES: [(&str, &str); 26] = [
    ("Abu Dhabi", "united-arab-emirates"),
    ("Australian", "australia"),
    ("Austrian", "austria"),
    ("Azerbaijan", "azerbaijan"),
    ("Bahrain", "bahrain"),
    ("Belgian", "belgium"),
    ("British", "great-britain"),
    ("Canadian", "canada"),
    ("Chinese", "china"),
    ("Dutch", "netherlands"),
    ("Emilia Romagna", "emilia-romagna"),
    ("Hungarian", "hungary"),
    ("Italian", "italy"),
    ("Japanese", "japan"),
    ("Las Vegas", "las-vegas"),
    ("Mexican", "mexico"),
    ("Mexico City", "mexico"),
    ("Miami", "miami"),
    ("Monaco", "monaco"),
    ("Portuguese", "portugal"),
    ("Qatar", "qatar"),
    ("Saudi Arabian", "saudi-arabia"),
    ("Singapore", "singapore"),
    ("Spanish", "spain"),
    ("São Paulo", "brazil"),
    ("United States", "united-states"),
];

#[derive(Debug, Serialize, Deserialize)]
struct Season {
    year: i32,
    meetings: Vec<Meeting>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meeting {
    key: u64,
    name: String,
    country: Option<String>,
    circuit: String,
    circuit_key: u64,
    info: Option<String>,
    sessions: Vec<Session>,
}

impl Meeting {
    /// The tests before the season are not a round of it.
    fn is_round(&self) -> bool {
        self.name.contains("Grand Prix")
    }
}

/// What a circuit looks like, once it arrived.
enum Extra {
    Track(u64, Option<Track>),
    Picture(u64, Option<String>),
}

#[derive(Debug, Serialize, Deserialize)]
struct Order {
    live: bool,
    rows: Vec<Standing>,
}

impl Core {
    /// Every Grand Prix of the season that is not long over. Tracks and pictures that are not there
    /// by `deadline` come later.
    pub(super) async fn races(&self, deadline: Instant, now: i64) -> Result<Vec<SportEvent>> {
        let season = self.season(now).await?;
        let coming: Vec<(Option<u32>, &Meeting)> = rounds(&season.meetings)
            .filter(|(_, meeting)| meeting.sessions.iter().any(|s| s.ends_at > now - DAY))
            .collect();
        let mut works = Vec::new();
        for (_, meeting) in &coming {
            let (core, m, year) = (self.clone(), (*meeting).clone(), season.year);
            works.push(named("track", async move {
                Ok(Extra::Track(m.key, core.track(&m, year).await))
            }));
            let (core, m) = (self.clone(), (*meeting).clone());
            works.push(named("picture", async move {
                Ok(Extra::Picture(m.key, core.circuit_picture(&m, year).await))
            }));
        }
        let mut tracks = HashMap::new();
        let mut pictures = HashMap::new();
        for (_, _, extra) in self.by_deadline(deadline, works).await {
            match extra {
                Ok(Extra::Track(key, track)) => tracks.insert(key, track).is_some(),
                Ok(Extra::Picture(key, picture)) => pictures.insert(key, picture).is_some(),
                Err(_) => false,
            };
        }
        Ok(coming
            .into_iter()
            .filter_map(|(round, meeting)| {
                let track = tracks.remove(&meeting.key).flatten();
                let picture = pictures.remove(&meeting.key).flatten();
                race(meeting, round, track, picture, now)
            })
            .collect())
    }

    /// This year's season, or next year's once this one is over.
    async fn season(&self, now: i64) -> Result<Arc<Season>> {
        let year: i32 = date(now, "%Y").parse().unwrap_or(2000);
        let season = self.season_of(year).await?;
        let over = |season: &Season| {
            let mut sessions = season.meetings.iter().flat_map(|m| &m.sessions);
            !sessions.any(|s| s.ends_at > now - DAY)
        };
        if over(&season)
            && let Ok(next) = self.season_of(year + 1).await
            && !next.meetings.is_empty()
        {
            return Ok(next);
        }
        Ok(season)
    }

    async fn season_of(&self, year: i32) -> Result<Arc<Season>> {
        let key = format!("sport|f1|season|{year}");
        self.cached(&key, SEASON, "/v1/sport", async move |core| {
            let openf1 = &core.tuning.sport.openf1;
            let meetings = core
                .sport_json(openf1, &format!("meetings?year={year}"))
                .await;
            // They answer "not found" for a year they know nothing about yet.
            let meetings = match meetings {
                Err(error) if error.code == Code::NotFound => Value::Array(Vec::new()),
                other => other?,
            };
            if meetings.as_array().is_some_and(Vec::is_empty) {
                return Ok(Season {
                    year,
                    meetings: Vec::new(),
                });
            }
            let sessions = core
                .sport_json(openf1, &format!("sessions?year={year}"))
                .await?;
            season(year, &meetings, &sessions)
        })
        .await
    }

    async fn track(&self, meeting: &Meeting, year: i32) -> Option<Track> {
        let info = Url::parse(meeting.info.as_deref()?).ok()?;
        let key = format!("sport|f1|track|{}|{year}", meeting.circuit_key);
        let found = self.cached(&key, TRACK, "/v1/sport", async move |core| {
            for back in 0..=OLDER_TRACKS {
                // `.../circuits/63/2027`
                let mut url = info.clone();
                if back > 0 {
                    url.path_segments_mut()
                        .map_err(|()| unexpected("OpenF1"))?
                        .pop()
                        .push(&(year - back).to_string());
                }
                let mut call = Call::get(url);
                call.given_by = Some(core.tuning.sport.openf1.clone());
                call.limits.max_bytes = 2 * 1024 * 1024;
                let reply = core.net.send(call).await?.ok();
                match reply.and_then(|reply| reply.json::<Value>()) {
                    Ok(answer) => {
                        if let Some(track) = outline(&answer) {
                            return Ok(Some(track));
                        }
                    }
                    Err(error) if error.code == Code::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(None)
        });
        found.await.ok()?.as_ref().clone()
    }

    /// Whether there is a picture at this address.
    async fn has_picture(&self, url: &Url) -> Result<bool> {
        let mut call = Call::new(Method::HEAD, url.clone());
        call.given_by = Some(self.tuning.sport.f1_media.clone());
        call.limits.total = std::time::Duration::from_secs(10);
        match self.net.send(call).await?.ok() {
            Ok(_) => Ok(true),
            Err(error) if error.code == Code::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn f1_image(&self, transform: &str, path: &str) -> Result<Url> {
        let path = format!("image/upload/{transform}/q_auto/v1740000001/{path}");
        let url = self.tuning.sport.f1_media.join(&path);
        url.map_err(|_| Error::invalid("address of a picture"))
    }

    async fn circuit_picture(&self, meeting: &Meeting, year: i32) -> Option<String> {
        let name = meeting.name.trim_end_matches(" Grand Prix");
        let page = PAGES.iter().find(|(known, _)| *known == name)?.1;
        let key = format!("sport|f1|picture|{page}|{year}");
        let found = self.cached(&key, TRACK, "/v1/sport", async move |core| {
            for year in [year, year - 1] {
                let path = format!("fom-website/static-assets/{year}/races/card/{page}.webp");
                let url = core.f1_image("t_16by9Centre/c_fill,w_1600", &path)?;
                if core.has_picture(&url).await? {
                    return Ok(Some(String::from(url)));
                }
            }
            Ok(None)
        });
        found.await.ok()?.as_ref().clone()
    }

    /// The session on now, or the last one: its number, year, start and end.
    async fn latest_session(&self) -> Result<(u64, i32, i64, i64)> {
        let openf1 = &self.tuning.sport.openf1;
        let answer = self
            .sport_json(openf1, "sessions?session_key=latest")
            .await?;
        let session = &answer[0];
        let read = || {
            Some((
                session["session_key"].as_u64()?,
                i32::try_from(session["year"].as_i64()?).ok()?,
                time(&session["date_start"])?,
                time(&session["date_end"])?,
            ))
        };
        read().ok_or_else(|| unexpected("OpenF1"))
    }

    /// The drivers of the current season.
    pub async fn f1_drivers(&self) -> Result<Vec<Driver>> {
        let fetch = async |core: Core| {
            let (session, year, ..) = core.latest_session().await?;
            let path = format!("drivers?session_key={session}");
            let answer = core.sport_json(&core.tuning.sport.openf1, &path).await?;
            let mut drivers = Vec::new();
            for entry in answer.as_array().ok_or_else(|| unexpected("OpenF1"))? {
                let Some(mut driver) = driver(entry) else {
                    continue;
                };
                if let Some(path) = portrait(entry, year) {
                    let url = core.f1_image("c_fill,w_720", &path)?;
                    // A picture that cannot be checked is left out.
                    if core.has_picture(&url).await.unwrap_or(false) {
                        driver.picture = Some(url.into());
                    }
                }
                drivers.push(driver);
            }
            drivers.sort_by(|a, b| (&a.team, a.number).cmp(&(&b.team, b.number)));
            Ok(drivers)
        };
        let drivers = self.cached("sport|f1|drivers", DRIVERS, "/v1/sport/f1/drivers", fetch);
        Ok(drivers.await?.as_ref().clone())
    }

    /// The order of the session on now, or of the last one.
    pub async fn f1_standing(&self) -> Result<Vec<Standing>> {
        let keep = |order: &Order| Keep {
            fresh: if order.live { MINUTE / 3 } else { 10 * MINUTE },
            stale: if order.live { HOUR } else { 7 * DAY },
        };
        let fetch = async |core: Core| {
            let openf1 = &core.tuning.sport.openf1;
            let (session, _, starts_at, ends_at) = core.latest_session().await?;
            let live = (starts_at..=ends_at).contains(&now_ms());
            let ask = |what: &str| format!("{what}?session_key={session}");
            let drivers = core.sport_json(openf1, &ask("drivers")).await?;
            let rows = if live {
                let positions = core.sport_json(openf1, &ask("position")).await?;
                // Only races have gaps.
                let gaps = core.sport_json(openf1, &ask("intervals")).await;
                standing(&drivers, &positions, &gaps.unwrap_or_default())?
            } else {
                let result = core.sport_json(openf1, &ask("session_result")).await?;
                standing(&drivers, &result, &result)?
            };
            Ok(Order { live, rows })
        };
        let order = self.cached_by("sport|f1|standing", keep, "/v1/sport/f1/standing", fetch);
        Ok(order.await?.rows.clone())
    }
}

fn season(year: i32, meetings: &Value, sessions: &Value) -> Result<Season> {
    let invalid = || unexpected("OpenF1");
    let meetings = meetings.as_array().ok_or_else(invalid)?;
    let sessions = sessions.as_array().ok_or_else(invalid)?;
    let cancelled = |value: &Value| value["is_cancelled"] == true;
    let mut found: Vec<Meeting> = meetings
        .iter()
        .filter(|value| !cancelled(value))
        .filter_map(|value| {
            let key = value["meeting_key"].as_u64()?;
            let mut list: Vec<Session> = sessions
                .iter()
                .filter(|s| s["meeting_key"].as_u64() == Some(key) && !cancelled(s))
                .filter_map(|s| {
                    Some(Session {
                        name: text(&s["session_name"])?,
                        starts_at: time(&s["date_start"])?,
                        ends_at: time(&s["date_end"])?,
                    })
                })
                .collect();
            list.sort_by_key(|s| s.starts_at);
            if list.is_empty() {
                return None;
            }
            Some(Meeting {
                key,
                name: text(&value["meeting_name"])?,
                country: text(&value["country_code"]).and_then(|code| country(&code)),
                circuit: text(&value["circuit_short_name"]).unwrap_or_default(),
                circuit_key: value["circuit_key"].as_u64().unwrap_or_default(),
                info: text(&value["circuit_info_url"]),
                sessions: list,
            })
        })
        .collect();
    found.sort_by_key(|m| m.sessions.first().map(|s| s.starts_at));
    Ok(Season {
        year,
        meetings: found,
    })
}

/// Each meeting with its number in the season.
fn rounds(meetings: &[Meeting]) -> impl Iterator<Item = (Option<u32>, &Meeting)> {
    meetings.iter().scan(0, |count, meeting| {
        let round = meeting.is_round().then(|| {
            *count += 1;
            *count
        });
        Some((round, meeting))
    })
}

/// The first whole number of laps over 305 km; 260 in Monaco.
fn laps(circuit_key: u64, length_km: f64) -> u32 {
    let distance = if circuit_key == 22 { 260.0 } else { 305.0 };
    (distance / length_km).ceil() as u32
}

fn race(
    meeting: &Meeting,
    round: Option<u32>,
    track: Option<Track>,
    picture: Option<String>,
    now: i64,
) -> Option<SportEvent> {
    let next = meeting.sessions.iter().find(|s| s.ends_at > now);
    let session = next.or_else(|| meeting.sessions.last())?;
    let status = match next {
        Some(s) if s.starts_at <= now => Status::Live,
        Some(_) => Status::Planned,
        None => Status::Over,
    };
    let length_km = LENGTHS
        .iter()
        .find(|(key, _)| *key == meeting.circuit_key)
        .map(|(_, length)| *length);
    Some(SportEvent {
        id: format!("f1:{}", meeting.key),
        sport: "motor_sports".to_owned(),
        league: "Formula 1".to_owned(),
        league_logo: None,
        name: meeting.name.clone(),
        starts_at: Some(session.starts_at),
        status,
        clock: (status == Status::Live).then(|| session.name.clone()),
        place: Some(meeting.circuit.clone()).filter(|c| !c.is_empty()),
        shape: Shape::Race(Race {
            round,
            circuit: meeting.circuit.clone(),
            country: meeting.country.clone(),
            length_km,
            laps: length_km
                .filter(|_| meeting.is_round())
                .map(|length| laps(meeting.circuit_key, length)),
            sprint: meeting.sessions.iter().any(|s| s.name == "Sprint"),
            sessions: meeting.sessions.clone(),
            track,
            picture,
        }),
        rank: 0.,
        mine: false,
        picture: None,
        watch: None,
    })
}

/// Turned as on their maps, y going down, the longest side filling the box.
fn outline(info: &Value) -> Option<Track> {
    let numbers = |name: &str| {
        let list = info[name].as_array()?;
        list.iter().map(Value::as_f64).collect::<Option<Vec<f64>>>()
    };
    let (xs, ys) = (numbers("x")?, numbers("y")?);
    if xs.len() < 3 || xs.len() != ys.len() {
        return None;
    }
    let angle = info["rotation"].as_f64().unwrap_or(0.0).to_radians();
    let turn = |x: f64, y: f64| {
        (
            x * angle.cos() - y * angle.sin(),
            -(x * angle.sin() + y * angle.cos()),
        )
    };
    let turned: Vec<(f64, f64)> = xs.iter().zip(&ys).map(|(x, y)| turn(*x, *y)).collect();
    let (mut left, mut top) = (f64::MAX, f64::MAX);
    let (mut right, mut bottom) = (f64::MIN, f64::MIN);
    for &(x, y) in &turned {
        (left, right) = (left.min(x), right.max(x));
        (top, bottom) = (top.min(y), bottom.max(y));
    }
    let size = (right - left).max(bottom - top);
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let place = |(x, y): (f64, f64)| {
        let fit = |v: f64| (v * BOX / size).round() as f32;
        [fit(x - left), fit(y - top)]
    };
    let every = (turned.len() / TRACK_POINTS).max(1);
    let corners = info["corners"].as_array().into_iter().flatten();
    Some(Track {
        points: turned.iter().step_by(every).copied().map(place).collect(),
        corners: corners
            .filter_map(|corner| {
                let at = &corner["trackPosition"];
                Some(Corner {
                    number: u32::try_from(corner["number"].as_u64()?).ok()?,
                    at: place(turn(at["x"].as_f64()?, at["y"].as_f64()?)),
                })
            })
            .collect(),
    })
}

fn driver(entry: &Value) -> Option<Driver> {
    let number = u32::try_from(entry["driver_number"].as_u64()?).ok()?;
    let first = text(&entry["first_name"]);
    let last = text(&entry["last_name"]);
    Some(Driver {
        number,
        name: match (first, last) {
            (Some(first), Some(last)) => format!("{first} {last}"),
            _ => text(&entry["full_name"])?,
        },
        team: text(&entry["team_name"]).unwrap_or_default(),
        color: color(entry),
        picture: None,
    })
}

fn color(entry: &Value) -> String {
    let hex = text(&entry["team_colour"])
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    format!("#{}", hex.as_deref().unwrap_or("808080").to_lowercase())
}

/// Where formula1.com keeps the picture of a driver in the shirt of `year`.
fn portrait(entry: &Value, year: i32) -> Option<String> {
    // Their headshot ends with the code of the driver: `.../lannor01.png.transform/...`.
    let headshot = entry["headshot_url"].as_str()?;
    let code = headshot.split(['/', '.']).find(|part| {
        let (letters, digits) = part.split_at_checked(6).unwrap_or_default();
        digits.len() == 2
            && letters.bytes().all(|b| b.is_ascii_lowercase())
            && digits.bytes().all(|b| b.is_ascii_digit())
    })?;
    let team: String = text(&entry["team_name"])?
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    Some(format!(
        "common/f1/{year}/{team}/{code}/{year}{team}{code}right.webp"
    ))
}

/// `+1.672` for a number of seconds, their words otherwise. Qualifying gives one for each part.
fn gap(value: &Value) -> Option<String> {
    match value {
        Value::Array(parts) => parts.iter().rev().find_map(gap),
        Value::Number(seconds) => {
            let seconds = seconds.as_f64().filter(|s| *s > 0.0)?;
            Some(format!("+{seconds:.3}"))
        }
        other => text(other),
    }
}

/// The last position and gap known of each driver.
fn standing(drivers: &Value, positions: &Value, gaps: &Value) -> Result<Vec<Standing>> {
    let positions = positions.as_array().ok_or_else(|| unexpected("OpenF1"))?;
    let drivers = drivers.as_array().ok_or_else(|| unexpected("OpenF1"))?;
    let number = |entry: &Value| number_or_text(&entry["driver_number"])?.parse::<u32>().ok();
    // They come in the order of time: the last one wins.
    let mut places = HashMap::new();
    for entry in positions {
        if let Some(number) = number(entry) {
            let position = entry["position"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok());
            places.insert(number, position);
        }
    }
    let behind: HashMap<u32, Option<String>> = gaps
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((number(entry)?, gap(&entry["gap_to_leader"]))))
        .collect();
    let mut rows: Vec<Standing> = drivers
        .iter()
        .filter_map(|entry| {
            let number = number(entry)?;
            let position = places.get(&number)?;
            Some(Standing {
                // Those who did not finish have none: they come last.
                position: position.unwrap_or(u32::MAX),
                number,
                code: text(&entry["name_acronym"]).unwrap_or_default(),
                color: color(entry),
                gap: behind.get(&number).cloned().flatten(),
            })
        })
        .collect();
    rows.sort_by_key(|row| (row.position, row.number));
    for (n, row) in rows.iter_mut().enumerate() {
        if row.position == u32::MAX {
            row.position = u32::try_from(n + 1).unwrap_or(u32::MAX);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_weekend_shows_its_next_session_and_its_round() {
        let meetings = json!([
            {"meeting_key": 1, "meeting_name": "Pre-Season Testing", "circuit_key": 63},
            {"meeting_key": 2, "meeting_name": "Monaco Grand Prix", "circuit_key": 22,
             "country_code": "MON", "circuit_short_name": "Monte Carlo"},
            {"meeting_key": 3, "meeting_name": "Lost Grand Prix", "is_cancelled": true},
        ]);
        let session = |meeting: u32, name: &str, day: u32| {
            json!({"meeting_key": meeting, "session_name": name,
                   "date_start": format!("2027-06-{day:02}T12:00:00+00:00"),
                   "date_end": format!("2027-06-{day:02}T14:00:00+00:00")})
        };
        let sessions = json!([
            session(2, "Race", 6),
            session(2, "Sprint", 5),
            session(1, "Day 1", 1),
            session(3, "Race", 7),
        ]);
        let season = season(2027, &meetings, &sessions).unwrap();
        let numbered: Vec<_> = rounds(&season.meetings).map(|(round, _)| round).collect();
        assert_eq!(numbered, [None, Some(1)]);
        let monaco = &season.meetings[1];
        let during = monaco.sessions[0].starts_at + 1;
        let event = race(monaco, Some(1), None, None, during).unwrap();
        assert_eq!(
            (event.status, event.clock.as_deref()),
            (Status::Live, Some("Sprint"))
        );
        let Shape::Race(found) = event.shape else {
            panic!("a race")
        };
        assert_eq!((found.sprint, found.laps), (true, Some(78)));
        assert_eq!(found.country.as_deref(), Some("mc"));
        assert_eq!(laps(63, 5.412), 57);
        assert!(super::season(2027, &json!({}), &sessions).is_err());
    }

    #[test]
    fn a_circuit_fits_its_box_and_a_damaged_one_is_none() {
        let info = json!({"x": [0, 2000, 2000, 0], "y": [0, 0, 1000, 1000], "rotation": 0,
            "corners": [{"number": 1, "trackPosition": {"x": 2000, "y": 1000}}]});
        let track = outline(&info).unwrap();
        assert_eq!(
            track.points,
            [[0., 500.], [1000., 500.], [1000., 0.], [0., 0.]]
        );
        assert_eq!(track.corners[0].at, [1000., 0.]);
        for broken in [
            json!({}),
            json!({"x": [1, "a", 3], "y": [1, 2, 3]}),
            json!({"x": [1, 2, 3], "y": [1, 2]}),
            json!({"x": [1, 1, 1], "y": [1, 1, 1]}),
        ] {
            assert_eq!(outline(&broken), None, "{broken}");
        }
    }

    #[test]
    fn drivers_are_ordered_by_their_last_position() {
        let drivers = json!([
            {"driver_number": 1, "name_acronym": "NOR", "team_colour": "F47600",
             "team_name": "Red Bull Racing",
             "headshot_url": "https://x/L/LANNOR01_Lando_Norris/lannor01.png.transform/1col/image.png"},
            {"driver_number": 3, "name_acronym": "VER"},
            {"driver_number": 4, "name_acronym": "DNF"},
        ]);
        let result = json!([
            {"driver_number": 1, "position": 2, "gap_to_leader": 1.672},
            {"driver_number": 3, "position": 1, "gap_to_leader": 0},
            {"driver_number": 4, "position": null, "gap_to_leader": "+1 LAP"},
        ]);
        let rows = standing(&drivers, &result, &result).unwrap();
        let read: Vec<_> = rows
            .iter()
            .map(|r| (r.position, r.code.as_str(), r.gap.as_deref()))
            .collect();
        assert_eq!(
            read,
            [
                (1, "VER", None),
                (2, "NOR", Some("+1.672")),
                (3, "DNF", Some("+1 LAP"))
            ]
        );
        assert_eq!(gap(&json!([90.1, 89.5, null])), Some("+89.500".into()));
        assert_eq!(
            portrait(&drivers[0], 2026).as_deref(),
            Some("common/f1/2026/redbullracing/lannor01/2026redbullracinglannor01right.webp")
        );
        assert!(standing(&drivers, &json!({"detail": "x"}), &result).is_err());
    }
}
