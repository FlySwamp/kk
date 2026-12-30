//! What the sport addons play, and which of it is an event we know. A title that is not surely one
//! of them stays on its own: a team is never invented.

use super::{MINUTE, Shape, SportEvent, Status, Team};
use crate::catalog::content::Title;
use crate::storage::cache::HOUR;

/// Two sources rarely give the very same minute.
const SAME_TIME: i64 = 15 * MINUTE;
/// A card starts with its first bouts, and addons often give the hour of the main one.
const SAME_NIGHT: i64 = 12 * HOUR;
/// An addon says "live" a little before the start.
const SOON: i64 = 30 * MINUTE;
/// Other series that race for a Grand Prix.
const NOT_F1: [&str; 8] = [
    "motogp",
    "moto2",
    "moto3",
    "formula e",
    "f2",
    "f3",
    "indycar",
    "nascar",
];

/// Ways of writing a team that neither of the names of ESPN covers.
const ALIASES: [(&str, &str); 23] = [
    ("los angeles clippers", "la clippers"),
    ("man utd", "manchester united"),
    ("man united", "manchester united"),
    ("man city", "manchester city"),
    ("psg", "paris saint germain"),
    ("inter", "internazionale"),
    ("inter milan", "internazionale"),
    ("ac milan", "milan"),
    ("atletico", "atletico madrid"),
    ("spurs", "tottenham hotspur"),
    ("wolves", "wolverhampton wanderers"),
    ("nottm forest", "nottingham forest"),
    ("leeds", "leeds united"),
    ("newcastle", "newcastle united"),
    ("brighton", "brighton and hove albion"),
    ("west ham", "west ham united"),
    ("bayern", "bayern munich"),
    ("dortmund", "borussia dortmund"),
    ("gladbach", "borussia monchengladbach"),
    ("olympique marseille", "marseille"),
    ("olympique lyonnais", "lyon"),
    ("athletic bilbao", "athletic"),
    ("betis", "real betis"),
];

/// Lower case, without accents, punctuation, numbers alone, nor "FC".
pub(super) fn plain(name: &str) -> String {
    let mut flat = String::with_capacity(name.len());
    for c in name.to_lowercase().chars() {
        match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => flat.push('a'),
            'ç' | 'ć' | 'č' => flat.push('c'),
            'ď' | 'đ' => flat.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => flat.push('e'),
            'ğ' => flat.push('g'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => flat.push('i'),
            'ł' | 'ľ' => flat.push('l'),
            'ñ' | 'ń' | 'ň' => flat.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => flat.push('o'),
            'ř' | 'ŕ' => flat.push('r'),
            'š' | 'ś' | 'ş' | 'ș' => flat.push('s'),
            'ť' | 'ţ' | 'ț' => flat.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => flat.push('u'),
            'ý' | 'ÿ' => flat.push('y'),
            'ž' | 'ź' | 'ż' => flat.push('z'),
            'æ' => flat.push_str("ae"),
            'ß' => flat.push_str("ss"),
            '&' => flat.push_str(" and "),
            // Turns into two characters in lower case: the dot goes.
            '\u{307}' => {}
            c if c.is_alphanumeric() => flat.push(c),
            _ => flat.push(' '),
        }
    }
    let words = flat.split_whitespace().filter(|word| {
        !matches!(*word, "fc" | "cf" | "afc" | "club") && !word.bytes().all(|b| b.is_ascii_digit())
    });
    words.collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Airing {
    Live,
    At(i64),
    /// A replay, or the addon does not say.
    Anytime,
}

/// Addons write `LIVE`, or `28 Dec 2026 · 19:00 UTC`.
fn airing(title: &Title) -> Airing {
    let written = title.release_info.as_deref().unwrap_or_default().trim();
    if written.eq_ignore_ascii_case("live") {
        return Airing::Live;
    }
    chrono::NaiveDateTime::parse_from_str(written, "%d %b %Y · %H:%M UTC")
        .map(|time| time.and_utc().timestamp_millis())
        .ok()
        .or(title.released_at)
        .map_or(Airing::Anytime, Airing::At)
}

fn sport(title: &Title) -> &'static str {
    let genre = title.genres.first();
    genre
        .and_then(|genre| sport_named(genre))
        .unwrap_or("other")
}

/// Of a genre, or of the list of an addon: `Fight (UFC, Boxing)`.
pub(super) fn sport_named(name: &str) -> Option<&'static str> {
    let name = name.split('(').next().unwrap_or(name);
    Some(match plain(name).as_str() {
        "football" | "soccer" => "football",
        "basketball" => "basketball",
        "american football" => "american_football",
        "hockey" | "ice hockey" => "hockey",
        "baseball" => "baseball",
        "motor sports" | "motorsport" | "motorsports" => "motor_sports",
        "fight" | "fighting" | "mma" | "boxing" | "wrestling" => "fight",
        "tennis" => "tennis",
        "rugby" => "rugby",
        "golf" => "golf",
        "darts" => "darts",
        "cricket" => "cricket",
        "volleyball" => "volleyball",
        "afl" => "afl",
        "billiards" | "snooker" => "billiards",
        "other" => "other",
        _ => return None,
    })
}

/// How the addons write leagues that have another name here: one league is never two rows, and
/// turning it off turns off both.
const LEAGUE_NAMES: [(&str, &str); 20] = [
    ("La Liga", "LaLiga"),
    ("German Bundesliga", "Bundesliga"),
    ("UEFA Champions League", "Champions League"),
    ("UEFA Europa League", "Europa League"),
    ("UEFA Conference League", "Conference League"),
    ("UEFA Nations League", "Nations League"),
    ("International Friendlies", "Friendlies"),
    ("EFL Championship", "Championship"),
    ("EFL Cup", "Carabao Cup"),
    ("English FA Cup", "FA Cup"),
    ("Womens Super League", "Women’s Super League"),
    ("France Ligue 2", "Ligue 2"),
    ("Portugal Primeira Liga", "Primeira Liga"),
    ("Netherlands Eredivisie", "Eredivisie"),
    ("Turkish Super Lig", "Süper Lig"),
    ("Argentina Primera Division", "Liga Argentina"),
    ("Brazilian Serie A", "Brasileirão"),
    ("Copa Libertadores", "Libertadores"),
    ("European Rugby Champions Cup", "Champions Cup"),
    ("English Prem Rugby", "Premiership"),
];

fn league(title: &Title) -> String {
    let written = title.genres.get(1).filter(|genre| !is_code(genre));
    let written = written.map(String::as_str).unwrap_or_default();
    let ours = LEAGUE_NAMES.iter().find(|(theirs, _)| *theirs == written);
    ours.map_or(written, |(_, ours)| ours).to_owned()
}

/// `Premier League: Hull City vs Leeds United` gives the two names.
fn sides(name: &str) -> Option<(String, String)> {
    let name = name.rsplit(": ").next()?;
    let lower = name.to_ascii_lowercase();
    let (at, mark) = [" vs ", " vs. ", " v "]
        .into_iter()
        .find_map(|mark| Some((lower.find(mark)?, mark)))?;
    let second = name.get(at + mark.len()..)?.split(" - ").next()?;
    Some((plain(name.get(..at)?), plain(second)))
}

fn is_team(written: &str, team: &Team) -> bool {
    let full = plain(&team.name);
    written == full
        || written == plain(&team.short_name)
        || ALIASES
            .iter()
            .any(|(short, long)| *short == written && *long == full)
}

/// Whole words only.
fn says(name: &str, words: &str) -> bool {
    !words.is_empty() && format!(" {name} ").contains(&format!(" {words} "))
}

/// How far the title is from the event, when it can be the same one.
fn distance(airing: Airing, event: &SportEvent, now: i64, slack: i64) -> Option<i64> {
    let start = event.starts_at?;
    match airing {
        Airing::At(at) => {
            let apart = at.abs_diff(start).try_into().unwrap_or(i64::MAX);
            (apart <= slack).then_some(apart)
        }
        Airing::Live => match event.status {
            Status::Live => Some(0),
            Status::Planned if start - now <= SOON => Some(start.abs_diff(now) as i64),
            _ => None,
        },
        Airing::Anytime => None,
    }
}

/// What a title says, read once: it is compared to every event.
struct Read {
    sport: &'static str,
    name: String,
    sides: Option<(String, String)>,
    airing: Airing,
}

impl Read {
    fn of(title: &Title) -> Self {
        Self {
            sport: sport(title),
            name: plain(&title.name),
            sides: sides(&title.name),
            airing: airing(title),
        }
    }
}

/// The hour is looked at first: it is cheap, and leaves few events to compare by name.
fn matches(event: &SportEvent, read: &Read, now: i64) -> Option<i64> {
    if read.sport != "other" && read.sport != event.sport {
        return None;
    }
    let name = &read.name;
    match &event.shape {
        Shape::Duel { home, away } => {
            let apart = distance(read.airing, event, now, SAME_TIME)?;
            let (a, b) = read.sides.as_ref()?;
            let both = (is_team(a, &home.team) && is_team(b, &away.team))
                || (is_team(a, &away.team) && is_team(b, &home.team));
            both.then_some(apart)
        }
        Shape::Fight { card, numbered } => {
            if read.sport != "fight" {
                return None;
            }
            // `UFC 336`
            if *numbered && says(name, &plain(event.name.split(':').next()?)) {
                return Some(0);
            }
            let apart = distance(read.airing, event, now, SAME_NIGHT)?;
            let surname = card.first()?.fighters.iter().any(|fighter| {
                let full = plain(&fighter.name);
                full.rsplit(' ').next().is_some_and(|last| says(name, last))
            });
            surname.then_some(apart)
        }
        Shape::Race(race) => {
            // `starts_at` is the one of the session on now or next: the only one to play.
            let apart = distance(read.airing, event, now, SAME_TIME)?;
            let ours = ["grand prix", "f1", "formula 1", "formula one"];
            if !ours.iter().any(|word| says(name, word))
                || NOT_F1.iter().any(|word| says(name, word))
            {
                return None;
            }
            let meeting = plain(event.name.trim_end_matches("Grand Prix"));
            let there = says(name, &meeting) || says(name, &plain(&race.circuit));
            there.then_some(apart)
        }
        Shape::Show => None,
    }
}

fn show(title: Title, now: i64) -> Option<SportEvent> {
    let (starts_at, status) = match airing(&title) {
        Airing::Live => (None, Status::Live),
        Airing::At(at) if at > now => (Some(at), Status::Planned),
        // It began, and the addon has nothing to play any more.
        Airing::At(at) if at + SOON <= now => return None,
        Airing::At(at) => (Some(at), Status::Live),
        Airing::Anytime => (None, Status::Over),
    };
    Some(SportEvent {
        id: format!("addon:{}", title.id),
        sport: sport(&title).to_owned(),
        league: league(&title),
        league_logo: None,
        name: title.name.clone(),
        starts_at,
        status,
        clock: None,
        place: None,
        shape: Shape::Show,
        rank: 0.,
        mine: false,
        picture: picture(&title),
        watch: Some(title),
    })
}

/// TV channels have a code where matches have their league: `US-NHL-34N343ETWORK`.
fn is_code(genre: &str) -> bool {
    genre.contains('-') && !genre.contains(|c: char| c.is_whitespace() || c.is_lowercase())
}

fn picture(title: &Title) -> Option<String> {
    title.poster.clone().or_else(|| title.background.clone())
}

/// Gives each event what plays it, and adds what is only known to the addons.
pub(super) fn join(events: &mut Vec<SportEvent>, titles: Vec<Title>, now: i64) {
    let known = events.len();
    let mut seen = std::collections::HashSet::new();
    for title in titles {
        if !seen.insert(title.id.clone()) {
            continue;
        }
        let read = Read::of(&title);
        let found = events[..known]
            .iter()
            .enumerate()
            .filter_map(|(n, event)| Some((matches(event, &read, now)?, event.watch.is_some(), n)))
            .min_by_key(|(apart, taken, _)| (*taken, *apart));
        match found {
            // A second stream of an event that has one: the event is not listed twice.
            Some((_, true, _)) => {}
            Some((_, false, n)) => {
                events[n].picture = picture(&title);
                events[n].watch = Some(title);
            }
            None => events.extend(show(title, now)),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::sport::{Bout, Fighter, Race, Side};
    use crate::storage::cache::DAY;

    // 2027-01-01 20:00 UTC
    const START: i64 = 1_798_833_600_000;

    fn written(at: i64) -> String {
        chrono::DateTime::from_timestamp_millis(at)
            .unwrap()
            .format("%d %b %Y · %H:%M UTC")
            .to_string()
    }

    fn title(id: &str, name: &str, sport: &str, release: &str) -> Title {
        serde_json::from_value(json!({
            "type": "sport", "id": id, "name": name, "poster_shape": "landscape",
            "poster": format!("https://x/{id}.jpg"), "release_info": release, "genres": [sport],
        }))
        .unwrap()
    }

    fn event(shape: Shape, sport: &str, name: &str, at: i64, status: Status) -> SportEvent {
        SportEvent {
            id: format!("{name}@{at}"),
            sport: sport.into(),
            league: String::new(),
            league_logo: None,
            name: name.into(),
            starts_at: Some(at),
            status,
            clock: None,
            place: None,
            shape,
            rank: 0.,
            mine: false,
            picture: None,
            watch: None,
        }
    }

    fn game(home: (&str, &str), away: (&str, &str), at: i64, status: Status) -> SportEvent {
        let side = |(name, short): (&str, &str)| Side {
            team: Team {
                id: name.into(),
                name: name.into(),
                short_name: short.into(),
                colors: Vec::new(),
                logo: None,
                sport: "football".into(),
                league: String::new(),
                players: Vec::new(),
            },
            score: None,
        };
        let shape = Shape::Duel {
            home: side(home),
            away: side(away),
        };
        event(shape, "football", "game", at, status)
    }

    fn joined(events: &[SportEvent]) -> Vec<Option<&str>> {
        events
            .iter()
            .map(|e| e.watch.as_ref().map(|t| t.id.as_str()))
            .collect()
    }

    #[test]
    fn the_names_of_an_addon_become_ours() {
        for (_, ours) in LEAGUE_NAMES {
            assert!(
                crate::sport::LEAGUES.iter().any(|l| l.name == ours),
                "{ours}"
            );
        }
        let mut one = title("a", "Betis vs Getafe", "Football", "LIVE");
        one.genres.push("La Liga".into());
        assert_eq!(league(&one), "LaLiga");
        assert_eq!(sport_named("Fight (UFC, Boxing)"), Some("fight"));
        assert_eq!(sport_named("Live Now"), None);
        assert_eq!(sport(&title("b", "Quidditch", "Magic", "LIVE")), "other");
    }

    #[test]
    fn the_code_of_a_channel_is_not_a_league() {
        assert!(is_code("NOW-SKY-S3443PORTS-NEWS-HQ"));
        for league in ["WWE", "Liiga", "NCAA Basketball", "Ligue-1 Uber"] {
            assert!(!is_code(league), "{league}");
        }
    }

    #[test]
    fn names_are_compared_without_accents_nor_the_word_club() {
        assert_eq!(plain("1. FC Köln"), "koln");
        assert_eq!(plain("Brighton & Hove Albion"), "brighton and hove albion");
        assert_eq!(plain("AFC Bournemouth"), "bournemouth");
        assert_eq!(plain("Atlético Madrid"), "atletico madrid");
        assert_eq!(plain("São Paulo"), "sao paulo");
        assert_eq!(plain("İstanbul"), "istanbul");
    }

    #[test]
    fn a_game_is_joined_by_its_teams_and_its_hour() {
        let now = START - DAY;
        let saturday = game(
            ("Manchester United", "Man United"),
            ("Atlético Madrid", "Atlético"),
            START,
            Status::Planned,
        );
        let mut events = vec![saturday.clone()];
        // Short names, no accent, the other way round, a quarter of an hour apart.
        let near = written(START + 15 * MINUTE);
        let name = "Friendly: Atletico Madrid vs Man Utd";
        join(&mut events, vec![title("a", name, "Football", &near)], now);
        assert_eq!(joined(&events), [Some("a")]);
        assert_eq!(events[0].picture.as_deref(), Some("https://x/a.jpg"));

        // Too late, another sport, or one unknown team: on their own.
        let late = written(START + 16 * MINUTE);
        let mut events = vec![saturday.clone()];
        let titles = vec![
            title("late", "Man United vs Atletico", "Football", &late),
            title("ice", "Man United vs Atletico", "Hockey", &written(START)),
            title(
                "other",
                "Man United vs Arsenal",
                "Football",
                &written(START),
            ),
        ];
        join(&mut events, titles, now);
        assert_eq!(
            joined(&events),
            [None, Some("late"), Some("ice"), Some("other")]
        );
        assert!(events[1..].iter().all(|e| e.shape == Shape::Show));
    }

    #[test]
    fn the_same_teams_on_two_days_keep_each_their_stream() {
        let now = START;
        let teams = (("Boston Celtics", "Celtics"), ("Miami Heat", "Heat"));
        let mut events = vec![
            game(teams.0, teams.1, START, Status::Live),
            game(teams.0, teams.1, START + DAY, Status::Planned),
        ];
        let name = "Miami Heat vs Boston Celtics";
        let titles = vec![
            title("tomorrow", name, "Football", &written(START + DAY)),
            title("now", name, "Football", "LIVE"),
            // A second stream of the game on: not a second game.
            title("also", name, "Football", "LIVE"),
        ];
        join(&mut events, titles, now);
        assert_eq!(joined(&events), [Some("now"), Some("tomorrow")]);

        // "LIVE" an hour before the start is not this game.
        let mut events = vec![game(teams.0, teams.1, START + HOUR, Status::Planned)];
        join(&mut events, vec![title("x", name, "Football", "LIVE")], now);
        assert_eq!(joined(&events), [None, Some("x")]);
    }

    #[test]
    fn a_card_and_a_grand_prix_are_joined() {
        let fighter = |name: &str| Fighter {
            id: "1".into(),
            name: name.into(),
            record: None,
            country: None,
            left: String::new(),
            right: String::new(),
        };
        let card = Shape::Fight {
            card: vec![Bout {
                weight_class: None,
                rounds: None,
                fighters: [fighter("Joshua Van"), fighter("Manel Kape")],
            }],
            numbered: true,
        };
        let race = Shape::Race(Race {
            round: Some(3),
            circuit: "Melbourne".into(),
            country: None,
            length_km: None,
            laps: None,
            sprint: false,
            sessions: Vec::new(),
            track: None,
            picture: None,
        });
        let events = || {
            vec![
                event(
                    card.clone(),
                    "fight",
                    "UFC 336: Van vs. Kape",
                    START,
                    Status::Planned,
                ),
                event(
                    race.clone(),
                    "motor_sports",
                    "Australian Grand Prix",
                    START,
                    Status::Planned,
                ),
            ]
        };
        let now = START - DAY;
        let hour = written(START + 3 * HOUR);
        let mut by_name = events();
        let titles = vec![
            title("card", "UFC 336 Main Card", "Fight", &hour),
            title(
                "gp",
                "Australian Grand Prix - Race",
                "Motor Sports",
                &written(START),
            ),
            title(
                "moto",
                "MotoGP Australian Grand Prix",
                "Motor Sports",
                &written(START),
            ),
        ];
        join(&mut by_name, titles, now);
        assert_eq!(joined(&by_name), [Some("card"), Some("gp"), Some("moto")]);
        assert_eq!(by_name[2].shape, Shape::Show);
        let mut by_surname = events();
        join(
            &mut by_surname,
            vec![title("kape", "Van vs Kape", "Fight", &hour)],
            now,
        );
        assert_eq!(joined(&by_surname), [Some("kape"), None]);
    }

    #[test]
    fn what_began_and_is_not_live_is_left_out() {
        let mut events = Vec::new();
        let titles = vec![
            title("gone", "Ski", "Other", &written(START - HOUR)),
            title("on", "Darts", "Darts", "LIVE"),
            title("replay", "Old match", "Football", "2024"),
        ];
        join(&mut events, titles, START);
        let kept: Vec<_> = events.iter().map(|e| (e.id.as_str(), e.status)).collect();
        assert_eq!(
            kept,
            [("addon:on", Status::Live), ("addon:replay", Status::Over)]
        );
    }
}
