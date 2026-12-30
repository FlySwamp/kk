//! Sport: what is on and what comes, from ESPN, OpenF1 and the sport addons. Every source may fail
//! alone, and the others are still given.

mod addon;
mod espn;
mod f1;
mod players;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};
use url::Url;
use utoipa::ToSchema;

use crate::catalog::content::{Browse, Catalog, SPORT, Title};
use crate::error::{Code, Error, Result};
use crate::events::Event;
use crate::network::client::Call;
use crate::network::gather::gather;
use crate::storage::cache::{DAY, HOUR, Keep};
use crate::user::settings;
use crate::{Core, lock, now_ms};

use self::espn::{Board, Card, Listed};

pub(crate) const MINUTE: i64 = HOUR / 60;
/// Of a whole day: what is not there by then comes with the next call.
const WAIT: Duration = Duration::from_millis(3800);
/// Scoreboards asked at once: they are a hundred, and the service is not ours.
const AT_ONCE: usize = 12;
/// Days shown, from today, the nearest first: what is late is what matters least.
const DAYS: [i64; 10] = [0, 1, -1, 2, 3, 4, 5, 6, 7, 8];
const UFC_MONTHS: u32 = 3;
const CATALOG_PAGES: usize = 5;
const MAX_FOLLOWED: i64 = 200;
const TEAMS: Keep = Keep {
    fresh: 7 * DAY,
    stale: 90 * DAY,
};

struct League {
    /// As ESPN writes it in its addresses.
    path: &'static str,
    name: &'static str,
    sport: &'static str,
    /// How much it matters, to rank its games.
    weight: f64,
    /// Asked without waiting for the user to choose it.
    usual: bool,
}

const fn league(
    path: &'static str,
    name: &'static str,
    sport: &'static str,
    weight: f64,
) -> League {
    League {
        path,
        name,
        sport,
        weight,
        usual: true,
    }
}

/// Only for those who ask for it.
const fn more(path: &'static str, name: &'static str, sport: &'static str, weight: f64) -> League {
    League {
        usual: false,
        ..league(path, name, sport, weight)
    }
}

/// Every sport, the ones with their own place in a bar first.
pub const SPORTS: [&str; 16] = [
    "football",
    "motor_sports",
    "fight",
    "hockey",
    "basketball",
    "american_football",
    "baseball",
    "tennis",
    "rugby",
    "golf",
    "cricket",
    "darts",
    "volleyball",
    "afl",
    "billiards",
    "other",
];

/// A team found in several is shown as a member of the first one.
const LEAGUES: [League; 45] = [
    league("soccer/eng.1", "Premier League", "football", 40.),
    league("soccer/esp.1", "LaLiga", "football", 34.),
    league("soccer/ita.1", "Serie A", "football", 32.),
    league("soccer/fra.1", "Ligue 1", "football", 34.),
    league("soccer/ger.1", "Bundesliga", "football", 32.),
    league(CHAMPIONS, "Champions League", "football", 60.),
    league("soccer/uefa.europa", "Europa League", "football", 12.),
    league("soccer/fifa.world", "World Cup", "football", 90.),
    league(
        "soccer/caf.nations",
        "Africa Cup of Nations",
        "football",
        50.,
    ),
    league("hockey/nhl", "NHL", "hockey", 26.),
    league("basketball/nba", "NBA", "basketball", 26.),
    league("football/nfl", "NFL", "american_football", 38.),
    league("baseball/mlb", "MLB", "baseball", 12.),
    more(
        "soccer/uefa.europa.conf",
        "Conference League",
        "football",
        10.,
    ),
    more("soccer/uefa.nations", "Nations League", "football", 30.),
    more("soccer/uefa.euro", "Euro", "football", 80.),
    more("soccer/conmebol.america", "Copa América", "football", 50.),
    more("soccer/fifa.cwc", "Club World Cup", "football", 40.),
    more("soccer/fifa.friendly", "Friendlies", "football", 10.),
    more("soccer/eng.2", "Championship", "football", 14.),
    more("soccer/eng.fa", "FA Cup", "football", 24.),
    more("soccer/eng.league_cup", "Carabao Cup", "football", 18.),
    more("soccer/eng.w.1", "Women’s Super League", "football", 12.),
    more("soccer/esp.copa_del_rey", "Copa del Rey", "football", 24.),
    more("soccer/ita.coppa_italia", "Coppa Italia", "football", 18.),
    more("soccer/ger.dfb_pokal", "DFB-Pokal", "football", 18.),
    more(
        "soccer/fra.coupe_de_france",
        "Coupe de France",
        "football",
        18.,
    ),
    more("soccer/fra.2", "Ligue 2", "football", 12.),
    more("soccer/por.1", "Primeira Liga", "football", 18.),
    more("soccer/ned.1", "Eredivisie", "football", 18.),
    more("soccer/bel.1", "Belgian Pro League", "football", 12.),
    more("soccer/tur.1", "Süper Lig", "football", 16.),
    more("soccer/sco.1", "Scottish Premiership", "football", 12.),
    more("soccer/ksa.1", "Saudi Pro League", "football", 16.),
    more(
        "soccer/caf.champions",
        "CAF Champions League",
        "football",
        16.,
    ),
    more("soccer/usa.1", "MLS", "football", 16.),
    more("soccer/mex.1", "Liga MX", "football", 14.),
    more("soccer/bra.1", "Brasileirão", "football", 16.),
    more("soccer/arg.1", "Liga Argentina", "football", 14.),
    more(
        "soccer/conmebol.libertadores",
        "Libertadores",
        "football",
        24.,
    ),
    more("basketball/wnba", "WNBA", "basketball", 14.),
    more("rugby/180659", "Six Nations", "rugby", 40.),
    more("rugby/271937", "Champions Cup", "rugby", 24.),
    more("rugby/270557", "United Rugby Championship", "rugby", 14.),
    more("rugby/267979", "Premiership", "rugby", 14.),
];
/// What `settings::SPORT_ON` and `settings::SPORT_OFF` accept: every sport, and every league by its path.
pub const CHOICES: [&str; SPORTS.len() + LEAGUES.len()] = {
    let mut all = [""; SPORTS.len() + LEAGUES.len()];
    let mut n = 0;
    while n < all.len() {
        all[n] = match n < SPORTS.len() {
            true => SPORTS[n],
            false => LEAGUES[n - SPORTS.len()].path,
        };
        n += 1;
    }
    all
};
const CHAMPIONS: &str = "soccer/uefa.champions";

/// Where the data comes from. Tests change the addresses.
#[derive(Debug, Clone)]
pub struct Sources {
    pub espn: Url,
    /// Of ESPN too: the statistics of the players.
    pub espn_stats: Url,
    pub openf1: Url,
    pub f1_media: Url,
    pub nhl: Url,
    pub sportsdb: Url,
    /// Between two questions to TheSportsDB, whose free key allows 30 a minute.
    pub sportsdb_pace: Duration,
}

impl Default for Sources {
    #[allow(clippy::expect_used)] // constants, read once at startup
    fn default() -> Self {
        let url = |text| Url::parse(text).expect("constant address");
        Self {
            espn: url("https://site.api.espn.com/apis/site/v2/sports/"),
            espn_stats: url("https://site.web.api.espn.com/apis/common/v3/sports/"),
            openf1: url("https://api.openf1.org/v1/"),
            f1_media: url("https://media.formula1.com/"),
            nhl: url("https://api-web.nhle.com/v1/"),
            sportsdb: url("https://www.thesportsdb.com/api/v1/json/123/"),
            sportsdb_pace: Duration::from_millis(2100),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Planned,
    Live,
    Over,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Team {
    /// `espn:soccer/eng.1:359`
    pub id: String,
    pub name: String,
    pub short_name: String,
    /// `#rrggbb`, the primary one first.
    pub colors: Vec<String>,
    /// Made to be drawn on a dark ground.
    pub logo: Option<String>,
    pub sport: String,
    pub league: String,
    /// Two at most, each with a picture of this season. Empty when there is none.
    pub players: Vec<Player>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Player {
    pub name: String,
    pub picture: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Side {
    pub team: Team,
    /// Absent before the start.
    pub score: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Fighter {
    pub id: String,
    pub name: String,
    /// Wins, losses, draws: `22-4-0`.
    pub record: Option<String>,
    /// Two letters, lower case.
    pub country: Option<String>,
    /// Full-body picture facing right, to stand on the left.
    pub left: String,
    /// Full-body picture facing left, to stand on the right.
    pub right: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Bout {
    pub weight_class: Option<String>,
    pub rounds: Option<u32>,
    pub fighters: [Fighter; 2],
}

/// A practice, a qualifying, a race.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Session {
    pub name: String,
    pub starts_at: i64,
    pub ends_at: i64,
}

/// The line of a circuit, scaled into a box of 1000, y going down.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Track {
    pub points: Vec<[f32; 2]>,
    pub corners: Vec<Corner>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Corner {
    pub number: u32,
    pub at: [f32; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Race {
    /// Absent for the tests before the season.
    pub round: Option<u32>,
    pub circuit: String,
    /// Two letters, lower case.
    pub country: Option<String>,
    pub length_km: Option<f64>,
    pub laps: Option<u32>,
    pub sprint: bool,
    pub sessions: Vec<Session>,
    pub track: Option<Track>,
    pub picture: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "shape", rename_all = "snake_case")]
#[schema(as = SportShape)]
#[allow(clippy::large_enum_variant)] // most events are duels: boxing them would gain nothing
pub enum Shape {
    Duel {
        home: Side,
        away: Side,
    },
    Fight {
        /// The main event first.
        card: Vec<Bout>,
        numbered: bool,
    },
    Race(Race),
    /// Anything else: a name, a sport, an hour.
    Show,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SportEvent {
    pub id: String,
    /// `football`, `basketball`, `american_football`, `hockey`, `baseball`, `motor_sports`,
    /// `fight`, `tennis`, `rugby`, `golf`, `darts`, `cricket`, `volleyball` or `other`.
    pub sport: String,
    pub league: String,
    pub league_logo: Option<String>,
    pub name: String,
    pub starts_at: Option<i64>,
    pub status: Status,
    /// While live: `63'`, `P2 12:41`, `Q3 4:10`, or the name of the session of a Grand Prix.
    pub clock: Option<String>,
    pub place: Option<String>,
    pub shape: Shape,
    /// The higher, the more it deserves to be shown first.
    pub rank: f64,
    /// A followed team plays.
    pub mine: bool,
    /// The one of the sport addon.
    pub picture: Option<String>,
    /// What the sport addon plays for it.
    pub watch: Option<Title>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SportDay {
    /// Live first, then by start.
    pub events: Vec<SportEvent>,
    /// In the order they were followed.
    pub followed: Vec<Team>,
    /// Those to offer, in the order of `SPORTS`: neither turned off nor empty.
    pub sports: Vec<String>,
    /// Sources that could not answer, with the reason.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Competition {
    pub id: String,
    pub name: String,
    pub logo: Option<String>,
    pub sport: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Driver {
    pub number: u32,
    pub name: String,
    pub team: String,
    pub color: String,
    pub picture: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Standing {
    pub position: u32,
    pub number: u32,
    pub code: String,
    pub color: String,
    /// To the leader: `+1.672`, `+1 LAP`.
    pub gap: Option<String>,
}

/// A league that can be turned on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeagueChoice {
    /// Its place in `CHOICES`.
    pub id: &'static str,
    pub name: &'static str,
    /// On until the user says otherwise. So is every league that an addon plays.
    pub usual: bool,
}

/// The leagues of a sport whose games KK knows by itself.
pub fn leagues_of(sport: &str) -> impl Iterator<Item = LeagueChoice> {
    let all = LEAGUES.iter().filter(move |league| league.sport == sport);
    all.map(|league| LeagueChoice {
        id: league.path,
        name: league.name,
        usual: league.usual,
    })
}

/// Whether KK knows events of this sport by itself. The others only come from the addons.
pub fn is_known(sport: &str) -> bool {
    matches!(sport, "motor_sports" | "fight") || leagues_of(sport).next().is_some()
}

/// What the user turned on and off. The addons bring the videos, and only this hides something:
/// a sport or a league that an addon begins to give shows by itself.
struct Wanted {
    on: Vec<String>,
    off: Vec<String>,
}

impl Wanted {
    fn off(&self, id: &str) -> bool {
        self.off.iter().any(|one| one == id)
    }

    /// A league to ask to ESPN.
    fn asks(&self, league: &League) -> bool {
        let on = league.usual || self.on.iter().any(|one| one == league.path);
        on && !self.off(league.path) && !self.off(league.sport)
    }

    fn shows(&self, event: &SportEvent) -> bool {
        let same =
            |league: &&League| (league.name, league.sport) == (&*event.league, &*event.sport);
        !self.off(&event.sport)
            && (event.mine
                || LEAGUES.iter().find(same).is_none_or(|league| {
                    self.asks(league) || (event.watch.is_some() && !self.off(league.path))
                }))
    }
}

/// One source of a day.
enum Part {
    Board(&'static League, Arc<Board>),
    Teams(usize, Arc<Vec<Listed>>),
    Cards(Arc<Vec<Card>>),
    Races(Vec<SportEvent>),
    Titles(Vec<Title>),
}

type Work<T> = BoxFuture<'static, (String, Result<T>)>;

/// Every team, once.
#[derive(Default)]
struct Directory {
    teams: HashMap<String, Listed>,
    champions: HashSet<String>,
}

impl Directory {
    /// `lists` by place in `LEAGUES`.
    fn new(mut lists: Vec<(usize, Arc<Vec<Listed>>)>) -> Self {
        lists.sort_by_key(|(n, _)| *n);
        let mut directory = Self::default();
        for (n, list) in lists {
            for listed in list.iter() {
                let Some(club) = club(&listed.team.id) else {
                    continue;
                };
                if LEAGUES[n].path == CHAMPIONS {
                    directory.champions.insert(club.clone());
                }
                directory
                    .teams
                    .entry(club)
                    .or_insert_with(|| listed.clone());
            }
        }
        directory
    }

    fn team(&self, id: &str) -> Option<&Listed> {
        self.teams.get(&club(id)?)
    }
}

/// `espn:hockey/nhl:30` is of `hockey/nhl`.
fn path_of(id: &str) -> &str {
    let rest = id.strip_prefix("espn:").unwrap_or_default();
    rest.split_once(':').map_or("", |(path, _)| path)
}

/// `soccer:359`: a club is the same in all its competitions.
fn club(id: &str) -> Option<String> {
    let (path, number) = id.strip_prefix("espn:")?.split_once(':')?;
    Some(format!("{}:{number}", path.split('/').next()?))
}

fn known_team(id: &str) -> bool {
    let parts = id.strip_prefix("espn:").and_then(|id| id.split_once(':'));
    parts.is_some_and(|(path, number)| {
        LEAGUES.iter().any(|league| league.path == path)
            && !number.is_empty()
            && number.len() < 20
            && number.bytes().all(|b| b.is_ascii_digit())
    })
}

impl Core {
    /// Everything that is on, and what comes in the next days. Never fails because a source does.
    pub async fn sport_day(&self) -> Result<Arc<SportDay>> {
        let asked = Instant::now();
        let gate = self.gates.get("sport");
        let _alone = gate.lock().await;
        // Built while this call waited for its turn: it is the answer to this one too.
        if let Some((built, day)) = lock(&self.memory.sport).clone()
            && built >= asked
        {
            return Ok(day);
        }
        let followed = self.followed_ids().await?;
        let wanted = self.wanted_sports().await?;
        // A usual league that is not wanted is asked all the same: it says which of the titles of the
        // addons are its games.
        let asked_leagues: Vec<(usize, &'static League)> = LEAGUES
            .iter()
            .enumerate()
            .filter(|(_, league)| {
                !wanted.off(league.sport)
                    && (league.usual
                        || wanted.asks(league)
                        || followed.iter().any(|id| path_of(id) == league.path))
            })
            .collect();
        let deadline = Instant::now() + WAIT;
        let now = now_ms();
        let mut problems = Vec::new();
        let works = self
            .sport_works(&asked_leagues, &wanted, deadline, now, &mut problems)
            .await;
        let mut lists = Vec::new();
        let mut boards = Vec::new();
        let mut cards = Vec::new();
        let mut events = Vec::new();
        let mut titles = Vec::new();
        for (place, source, result) in self.by_deadline(deadline, works).await {
            match result {
                Ok(Part::Teams(n, list)) => lists.push((n, list)),
                Ok(Part::Board(league, board)) => boards.push((place, league, board)),
                Ok(Part::Cards(list)) => cards.push((place, list)),
                Ok(Part::Races(races)) => events.extend(races),
                Ok(Part::Titles(list)) => titles.push((place, list)),
                Err(error) => {
                    let code = serde_json::to_value(error.code).unwrap_or_default();
                    let problem = format!("{source}: {}", code.as_str().unwrap_or("error"));
                    if !problems.contains(&problem) {
                        problems.push(problem);
                    }
                }
            }
        }
        let directory = Directory::new(lists);
        // In the order asked, whatever the order of the answers: today's news win.
        boards.sort_by_key(|(place, ..)| *place);
        cards.sort_by_key(|(place, _)| *place);
        titles.sort_by_key(|(place, _)| *place);
        let mut seen = HashSet::new();
        for (_, league, board) in boards {
            for game in &board.games {
                let event = game.event(league, board.logo.clone(), &directory);
                if seen.insert(event.id.clone()) {
                    events.push(event);
                }
            }
        }
        for (_, list) in cards {
            for card in list.iter() {
                // The months asked begin with the current one, whose first cards are long over.
                if card.starts_at > now - DAY && seen.insert(card.id.clone()) {
                    events.push(card.event());
                }
            }
        }
        let titles = titles.into_iter().flat_map(|(_, list)| list).collect();
        addon::join(&mut events, titles, now);

        let clubs: HashSet<_> = followed.iter().filter_map(|id| club(id)).collect();
        let mut faceless = Vec::new();
        for event in &mut events {
            if let Shape::Duel { home, away } = &mut event.shape {
                for side in [home, away] {
                    event.mine |= club(&side.team.id).is_some_and(|club| clubs.contains(&club));
                    if self.put_players(&mut side.team).await && event.status != Status::Over {
                        faceless.push(side.team.clone());
                    }
                }
            }
            event.rank = rank(event, now, &directory.champions);
        }
        events.retain(|event| wanted.shows(event));
        let offered = |sport: &&str| {
            let known = matches!(*sport, "motor_sports" | "fight")
                || LEAGUES.iter().any(|l| l.sport == *sport && wanted.asks(l));
            !wanted.off(sport) && (known || events.iter().any(|event| event.sport == *sport))
        };
        let sports = SPORTS.into_iter().filter(offered).map(str::to_owned);
        let sports = sports.collect();
        let mut teams = Vec::new();
        for id in &followed {
            if let Some(listed) = directory.team(id) {
                let mut team = listed.team.clone();
                if self.put_players(&mut team).await {
                    faceless.insert(0, team.clone());
                }
                teams.push(team);
            }
        }
        events.sort_by(|a, b| {
            let key = |e: &SportEvent| (e.status != Status::Live, e.starts_at.unwrap_or(i64::MAX));
            key(a).cmp(&key(b)).then(b.rank.total_cmp(&a.rank))
        });
        let day = Arc::new(SportDay {
            events,
            followed: teams,
            sports,
            problems,
        });
        *lock(&self.memory.sport) = Some((Instant::now(), day.clone()));
        let ms = asked.elapsed().as_millis() as u64;
        tracing::debug!(events = day.events.len(), ms, "sport day built");
        self.find_players(faceless, directory);
        Ok(day)
    }

    async fn sport_works(
        &self,
        leagues: &[(usize, &'static League)],
        wanted: &Wanted,
        deadline: Instant,
        now: i64,
        problems: &mut Vec<String>,
    ) -> Vec<Work<Part>> {
        let mut works: Vec<Work<Part>> = Vec::new();
        for &(n, league) in leagues {
            let core = self.clone();
            works.push(named(league.name, async move {
                Ok(Part::Teams(n, core.league_teams(league).await?))
            }));
        }
        let turns = Arc::new(Semaphore::new(AT_ONCE));
        for offset in DAYS {
            let date = date(now + offset * DAY, "%Y%m%d");
            for &(_, league) in leagues {
                let (core, turns, date) = (self.clone(), turns.clone(), date.clone());
                works.push(named(league.name, async move {
                    let board = core.board(league, &date, turns).await?;
                    Ok(Part::Board(league, board))
                }));
            }
        }
        let mut month = date(now, "%Y%m");
        let months = if wanted.off("fight") { 0 } else { UFC_MONTHS };
        for _ in 0..months {
            let (core, asked) = (self.clone(), month.clone());
            works.push(named("UFC", async move {
                Ok(Part::Cards(core.ufc_month(&asked).await?))
            }));
            month = next_month(&month);
        }
        if !wanted.off("motor_sports") {
            let core = self.clone();
            // A little before the others, to be given even when a circuit is late.
            let sooner = deadline - Duration::from_millis(300);
            works.push(named("Formula 1", async move {
                Ok(Part::Races(core.races(sooner, now).await?))
            }));
        }
        match self.catalogs().await {
            Ok(catalogs) => {
                let sport = catalogs
                    .into_iter()
                    .filter(|one| one.r#type == SPORT && !one.only_search);
                for catalog in sport {
                    let core = self.clone();
                    let name = catalog.addon_name.clone();
                    works.push(named(&name, async move {
                        Ok(Part::Titles(core.all_titles(&catalog).await?))
                    }));
                }
            }
            Err(error) => problems.push(format!("addons: {error}")),
        }
        works
    }

    /// Each work on its own task: what is not ready at `deadline` goes on, and `sport_changed` says
    /// when it is there. Gives the place of each work with its answer.
    async fn by_deadline<T: Send + 'static>(
        &self,
        deadline: Instant,
        works: Vec<Work<T>>,
    ) -> Vec<(usize, String, Result<T>)> {
        let mut pending: FuturesUnordered<_> = works
            .into_iter()
            .enumerate()
            .map(|(place, work)| tokio::spawn(work).map(move |done| (place, done)))
            .collect();
        let mut ready = Vec::new();
        while let Ok(Some((place, done))) = timeout_at(deadline, pending.next()).await {
            if let Ok((source, result)) = done {
                ready.push((place, source, result));
            }
        }
        if !pending.is_empty() {
            let events = self.events.clone();
            tokio::spawn(async move {
                let mut came = false;
                while let Some((_, done)) = pending.next().await {
                    came |= matches!(done, Ok((_, Ok(_))));
                }
                if came {
                    events.send(Event::SportChanged);
                }
            });
        }
        ready
    }

    async fn all_titles(&self, catalog: &Catalog) -> Result<Vec<Title>> {
        let mut titles: Vec<Title> = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = None;
        for _ in 0..CATALOG_PAGES {
            let browse = Browse {
                cursor,
                ..Browse::default()
            };
            let page = self
                .browse(&catalog.addon_id, SPORT, &catalog.id, &browse)
                .await?;
            let before = titles.len();
            titles.extend(page.items.into_iter().filter(|t| seen.insert(t.id.clone())));
            cursor = page.next_cursor;
            // Some addons begin again after the last page.
            if cursor.is_none() || titles.len() == before {
                break;
            }
        }
        Ok(titles)
    }

    /// One JSON answer of a service of sport.
    async fn sport_json(&self, base: &Url, path: &str) -> Result<Value> {
        let url = base
            .join(path)
            .map_err(|_| Error::invalid("address of a sport service"))?;
        let mut call = Call::get(url);
        call.limits.attempt = Duration::from_secs(6);
        call.limits.total = Duration::from_secs(10);
        call.limits.max_bytes = 8 * 1024 * 1024;
        self.net.send(call).await?.ok()?.json()
    }

    async fn league_teams(&self, league: &'static League) -> Result<Arc<Vec<Listed>>> {
        let key = format!("sport|teams|{}", league.path);
        self.cached(&key, TEAMS, "/v1/sport/teams", async move |core| {
            let path = format!("{}/teams?limit=1000", league.path);
            let answer = core.sport_json(&core.tuning.sport.espn, &path).await?;
            espn::teams(&answer, league)
        })
        .await
    }

    async fn wanted_sports(&self) -> Result<Wanted> {
        let settings = self.settings().await?;
        Ok(Wanted {
            on: settings.list(settings::SPORT_ON),
            off: settings.list(settings::SPORT_OFF),
        })
    }

    /// The sports that the sport addons have a list for. `None` without an addon that says it.
    pub async fn sports_played(&self) -> Result<Option<Vec<&'static str>>> {
        let catalogs = self.catalogs().await?.into_iter();
        let names = catalogs
            .filter(|one| one.r#type == SPORT)
            .map(|one| one.name);
        let played: Vec<_> = names.filter_map(|name| addon::sport_named(&name)).collect();
        Ok(Some(played).filter(|played| !played.is_empty()))
    }

    /// Those with teams that the user wants to see, and their place in `LEAGUES`.
    async fn shown_leagues(&self) -> Result<Vec<(usize, &'static League)>> {
        let wanted = self.wanted_sports().await?;
        let all = LEAGUES.iter().enumerate();
        Ok(all.filter(|(_, league)| wanted.asks(league)).collect())
    }

    async fn every_team(&self) -> Result<(Directory, Vec<(usize, Arc<Vec<Listed>>)>)> {
        let leagues = self.shown_leagues().await?;
        let requests = leagues
            .iter()
            .map(|(_, league)| self.league_teams(league).boxed());
        let max = Duration::from_secs(8);
        let mut lists = Vec::new();
        let mut failed = None;
        let answers = gather(requests.collect(), max, max).await;
        for ((n, _), result) in leagues.into_iter().zip(answers) {
            match result {
                Ok(list) => lists.push((n, list)),
                Err(error) => failed = Some(error),
            }
        }
        match failed {
            Some(error) if lists.is_empty() => Err(error),
            _ => Ok((Directory::new(lists.clone()), lists)),
        }
    }

    /// Teams by name, of one competition or of all of them.
    pub async fn sport_teams(
        &self,
        competition: Option<&str>,
        search: Option<&str>,
    ) -> Result<Vec<Team>> {
        let wanted = competition
            .map(|id| {
                LEAGUES
                    .iter()
                    .position(|league| id.strip_prefix("espn:") == Some(league.path))
                    .ok_or_else(|| Error::not_found("competition"))
            })
            .transpose()?;
        let search = search.map(addon::plain).filter(|text| !text.is_empty());
        let (directory, lists) = self.every_team().await?;
        let ids: Vec<&str> = lists
            .iter()
            .filter(|(n, _)| wanted.is_none_or(|wanted| wanted == *n))
            .flat_map(|(_, list)| list.iter().map(|listed| listed.team.id.as_str()))
            .collect();
        if ids.is_empty() && wanted.is_some() {
            return Err(Error::new(
                Code::UpstreamUnreachable,
                "the teams of this competition could not be read",
            ));
        }
        let mut seen = HashSet::new();
        let mut teams = Vec::new();
        for listed in ids.into_iter().filter_map(|id| directory.team(id)) {
            let found = search.as_ref().is_none_or(|text| {
                addon::plain(&listed.team.name).contains(text)
                    || addon::plain(&listed.team.short_name).contains(text)
            });
            if found && seen.insert(listed.team.id.clone()) {
                let mut team = listed.team.clone();
                self.put_players(&mut team).await;
                teams.push(team);
            }
        }
        teams.sort_by_key(|team| addon::plain(&team.name));
        Ok(teams)
    }

    pub async fn sport_competitions(&self) -> Result<Vec<Competition>> {
        let today = date(now_ms(), "%Y%m%d");
        let turns = Arc::new(Semaphore::new(AT_ONCE));
        let leagues = self.shown_leagues().await?;
        let requests = leagues
            .iter()
            .map(|(_, league)| self.board(league, &today, turns.clone()).boxed());
        let max = Duration::from_secs(4);
        let boards = gather(requests.collect(), max, max).await;
        Ok(leagues
            .iter()
            .zip(boards)
            .map(|((_, league), board)| Competition {
                id: format!("espn:{}", league.path),
                name: league.name.to_owned(),
                logo: board.ok().and_then(|board| board.logo.clone()),
                sport: league.sport.to_owned(),
            })
            .collect())
    }

    async fn followed_ids(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT team_id FROM followed_teams WHERE profile_id = 1 ORDER BY position, team_id",
        )
        .fetch_all(self.db.reader())
        .await?)
    }

    /// Follows a team or stops following it.
    pub async fn follow_team(&self, id: &str, on: bool) -> Result<()> {
        if on {
            if !known_team(id) {
                return Err(Error::invalid("id is not the one of a team"));
            }
            sqlx::query(
                "INSERT OR IGNORE INTO followed_teams (team_id, position)
                 SELECT ?, coalesce(max(position), 0) + 1 FROM followed_teams
                 HAVING count(*) < ?",
            )
            .bind(id)
            .bind(MAX_FOLLOWED)
            .execute(self.db.writer())
            .await?;
        } else {
            sqlx::query("DELETE FROM followed_teams WHERE profile_id = 1 AND team_id = ?")
                .bind(id)
                .execute(self.db.writer())
                .await?;
        }
        self.events.send(Event::SportChanged);
        Ok(())
    }
}

fn named<T>(source: &str, work: impl Future<Output = Result<T>> + Send + 'static) -> Work<T>
where
    T: Send + 'static,
{
    let source = source.to_owned();
    async move { (source, work.await) }.boxed()
}

/// What is live, what is followed, what matters, what is close. What is over is never put forward.
fn rank(event: &SportEvent, now: i64, champions: &HashSet<String>) -> f64 {
    if event.status == Status::Over {
        return 0.;
    }
    let mut leagues = LEAGUES.iter();
    let league = leagues.find(|one| one.name == event.league && one.sport == event.sport);
    let mut extra = 0.;
    let weight = match &event.shape {
        Shape::Race(race) => {
            let session = race
                .sessions
                .iter()
                .find(|s| Some(s.starts_at) == event.starts_at);
            match session.map(|s| s.name.as_str()) {
                Some("Race") => 90.,
                Some("Sprint") => 70.,
                Some("Qualifying") => 66.,
                _ if race.round.is_some() => 40.,
                _ => 8.,
            }
        }
        Shape::Fight { numbered, .. } => {
            if *numbered {
                80.
            } else {
                52.
            }
        }
        Shape::Show => 2.,
        Shape::Duel { home, away } => {
            let big = |side: &Side| club(&side.team.id).is_some_and(|c| champions.contains(&c));
            if big(home) && big(away) {
                extra += 26.;
            }
            if !home.team.players.is_empty() && !away.team.players.is_empty() {
                extra += 14.;
            }
            league.map_or(12., |league| league.weight)
        }
    };
    if event.status == Status::Live {
        extra += if weight > 20. || event.mine {
            120.
        } else {
            20.
        };
    }
    if event.mine {
        extra += 70.;
    }
    let hours = event
        .starts_at
        .map_or(0., |start| (start - now) as f64 / HOUR as f64);
    let far = match hours {
        h if h < 0. => 0.,
        h if h < 36. => h * 0.8,
        h => 29. + h / 8.,
    };
    weight + extra - far
}

fn date(ms: i64, format: &str) -> String {
    let at = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    at.format(format).to_string()
}

/// `202612` gives `202701`.
fn next_month(month: &str) -> String {
    let number: u32 = month.parse().unwrap_or_default();
    let next = if number % 100 >= 12 {
        (number / 100 + 1) * 100 + 1
    } else {
        number + 1
    };
    next.to_string()
}

/// A time of ESPN or OpenF1: `2027-01-16T22:00Z`, `2027-02-24T04:00:00+00:00`.
fn time(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|at| at.timestamp_millis())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%MZ")
                .map(|at| at.and_utc().timestamp_millis())
        })
        .ok()
}

/// A text that says something.
fn text(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Ids are sometimes numbers and sometimes texts.
fn number_or_text(value: &Value) -> Option<String> {
    value
        .as_u64()
        .map(|number| number.to_string())
        .or_else(|| text(value))
}

fn unexpected(who: &str) -> Error {
    Error::new(
        Code::UpstreamInvalid,
        format!("{who} answered something else"),
    )
}

/// The two-letter code of the three letters of a sports federation.
fn country(code: &str) -> Option<String> {
    const CODES: &str = "afg:af alb:al alg:dz ang:ao arg:ar arm:am aus:au aut:at aze:az bel:be \
        bhr:bh bih:ba blr:by bol:bo bra:br brn:bh bul:bg can:ca chi:cl chn:cn civ:ci cmr:cm cod:cd \
        col:co crc:cr cro:hr cub:cu cyp:cy cze:cz den:dk deu:de dom:do ecu:ec egy:eg eng:gb esa:sv \
        esp:es est:ee fin:fi fra:fr gbr:gb geo:ge ger:de gha:gh gre:gr gua:gt guy:gy hai:ht hkg:hk \
        hon:hn hun:hu ina:id ind:in irl:ie iri:ir irn:ir irq:iq isl:is isr:il ita:it jam:jm jor:jo \
        jpn:jp kaz:kz ken:ke kgz:kg kor:kr ksa:sa kuw:kw lat:lv lbn:lb ltu:lt lux:lu mar:ma mas:my \
        mda:md mex:mx mgl:mn mkd:mk mne:me mon:mc mya:mm ned:nl nca:ni ngr:ng nir:gb nor:no nzl:nz \
        pak:pk pan:pa par:py per:pe phi:ph pol:pl por:pt pse:ps pur:pr qat:qa rou:ro rsa:za rus:ru \
        sco:gb sen:sn sgp:sg slo:si srb:rs sui:ch sur:sr svk:sk swe:se syr:sy tha:th tjk:tj tpe:tw \
        tri:tt tun:tn tur:tr uae:ae uga:ug ukr:ua uru:uy usa:us uzb:uz ven:ve vie:vn wal:gb";
    let code = code.to_lowercase();
    CODES.split_whitespace().find_map(|pair| {
        let (three, two) = pair.split_once(':')?;
        (three == code).then(|| two.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(shape: Shape, league: &str, starts_at: i64, status: Status) -> SportEvent {
        SportEvent {
            id: "x".into(),
            sport: "football".into(),
            league: league.into(),
            league_logo: None,
            name: "x".into(),
            starts_at: Some(starts_at),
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

    fn duel(number: u32) -> Shape {
        let side = |number| Side {
            team: Team {
                id: format!("espn:soccer/eng.1:{number}"),
                name: String::new(),
                short_name: String::new(),
                colors: Vec::new(),
                logo: None,
                sport: "football".into(),
                league: "Premier League".into(),
                players: Vec::new(),
            },
            score: None,
        };
        Shape::Duel {
            home: side(number),
            away: side(number + 1),
        }
    }

    #[test]
    fn what_is_live_followed_big_and_close_ranks_first() {
        let none = HashSet::new();
        let now = 1_000 * DAY;
        let at = |league, hours: i64, status| {
            rank(
                &event(duel(1), league, now + hours * HOUR, status),
                now,
                &none,
            )
        };
        let planned = Status::Planned;
        assert_eq!(at("Premier League", 10, planned), 40. - 8.);
        assert_eq!(at("Premier League", 48, planned), 40. - 35.);
        assert_eq!(at("Premier League", -1, Status::Live), 160.);
        assert_eq!(at("Europa League", -1, Status::Live), 32.);
        let mut followed = event(duel(1), "Europa League", now, Status::Live);
        followed.mine = true;
        assert_eq!(rank(&followed, now, &none), 12. + 120. + 70.);
        let both = HashSet::from(["soccer:1".to_owned(), "soccer:2".to_owned()]);
        let cup = event(duel(1), "Champions League", now, planned);
        assert_eq!(rank(&cup, now, &both), 60. + 26.);
        assert_eq!(at("Champions League", -3, Status::Over), 0.);
        let show = event(Shape::Show, "", now, planned);
        assert_eq!(rank(&show, now, &none), 2.);
    }

    #[test]
    fn each_league_has_its_sport_and_its_own_name() {
        let names: HashSet<_> = LEAGUES.iter().map(|league| league.name).collect();
        assert_eq!(names.len(), LEAGUES.len(), "a name tells its league");
        assert!(LEAGUES.iter().all(|league| SPORTS.contains(&league.sport)));
        assert!(CHOICES.contains(&"other") && CHOICES.contains(&"rugby/180659"));
        assert_eq!(LEAGUES.iter().filter(|league| league.usual).count(), 13);
        assert_eq!(leagues_of("basketball").count(), 2);
    }

    #[test]
    fn teams_countries_and_months() {
        assert!(known_team("espn:soccer/eng.1:359"));
        for bad in [
            "espn:soccer/eng.1:",
            "espn:soccer/x:1",
            "359",
            "espn:soccer/eng.1:a",
        ] {
            assert!(!known_team(bad), "{bad}");
        }
        assert_eq!(
            club("espn:soccer/uefa.champions:359").as_deref(),
            Some("soccer:359")
        );
        assert_eq!(country("CRO").as_deref(), Some("hr"));
        assert_eq!(country("xyz"), None);
        assert_eq!(next_month("202612"), "202701");
        assert_eq!(next_month("202701"), "202702");
        let written = time(&Value::from("2027-01-16T22:00Z"));
        assert_eq!(written, time(&Value::from("2027-01-16T22:00:00+00:00")));
        assert!(written.is_some());
    }
}
