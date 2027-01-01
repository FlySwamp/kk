//! Sport: the large poster of the day, then rows of what is on and what comes.

mod guide;
mod poster;
pub mod reminders;
pub mod teams;
pub mod tile;

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDateTime, TimeDelta, Utc};
use film_core::catalog::content::{SPORT, Title};
use film_core::error::{Code, Error, Result};
use film_core::events::Event;
use film_core::sport::{Driver, Shape, SportDay, SportEvent, Status, Team};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use self::guide::Guide;
use self::poster::Subject;
pub use self::reminders::init;
use crate::engine::{Loaded, ask, on_change, tell};
use crate::glass::{Clock, Glass, glass, still};
use crate::icons::{Icon, icon};
use crate::look;
use crate::pages::Section;
use crate::pictures::{Tones, picture};
use crate::player::Ask;
use crate::prefs::{self, prefs};
use crate::shell::{self, Back, Route};
use crate::ui::{self, BAR, EDGE, Hover, Scroll, TOP, pt, pts};

/// Scores and clocks move: the day is asked again while it is on screen.
const AGAIN: Duration = Duration::from_secs(30);
/// How long a circuit takes to draw itself, after a short wait.
const INK: (f32, f32) = (0.15, 1.7);
/// The addon may be that late to say "live". After that, the match is over.
const LATE: TimeDelta = TimeDelta::minutes(30);
const DAY: i64 = 24 * 60 * 60 * 1000;
/// Of a followed team, in points.
const CREST: f32 = 72.;
/// Under a driver.
const DRIVER_WORDS: f32 = 50.;

// ---- times

fn local(ms: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&Local)
}

/// `20:45`
pub fn hour(ms: i64) -> String {
    local(ms).format("%H:%M").to_string()
}

/// `Fri 12 Mar`
pub fn plain_day(ms: i64) -> String {
    local(ms).format("%a %-d %b").to_string()
}

/// `Today`, `Tomorrow`, `Saturday`, `28 Dec`.
fn day_from(today: DateTime<Local>, then: DateTime<Local>) -> String {
    match (then.date_naive() - today.date_naive()).num_days() {
        0 => "Today".to_owned(),
        1 => "Tomorrow".to_owned(),
        2..=6 => then.format("%A").to_string(),
        _ => then.format("%-d %b").to_string(),
    }
}

pub fn day_of(ms: i64) -> String {
    day_from(Local::now(), local(ms))
}

/// `Today, 20:45`
pub fn when(ms: i64) -> String {
    format!("{}, {}", day_of(ms), hour(ms))
}

/// `12 Mar – 14 Mar`
pub fn span(first: i64, last: i64) -> String {
    let one = |ms| local(ms).format("%-d %b").to_string();
    format!("{} – {}", one(first), one(last))
}

// ---- what an addon plays, found by a search

#[derive(Debug, Clone, Copy, PartialEq)]
enum Airing {
    Live,
    At(DateTime<Local>),
    /// It began, and the addon has nothing to play any more.
    Over,
    /// A replay, or the addon does not say.
    Anytime,
}

/// Addons write `LIVE`, or `28 Dec 2026 · 19:00 UTC`.
fn airing(title: &Title) -> Airing {
    let text = title.release_info.as_deref().unwrap_or_default().trim();
    if text.eq_ignore_ascii_case("live") {
        return Airing::Live;
    }
    let written = NaiveDateTime::parse_from_str(text, "%d %b %Y · %H:%M UTC").ok();
    let known = title.released_at.and_then(DateTime::from_timestamp_millis);
    let start: Option<DateTime<Utc>> = written.map(|time| time.and_utc()).or(known);
    match start {
        Some(start) if start + LATE <= Utc::now() => Airing::Over,
        Some(start) if start <= Utc::now() => Airing::Live,
        Some(start) => Airing::At(start.with_timezone(&Local)),
        None => Airing::Anytime,
    }
}

/// Plays it when it is on, else says when it starts.
pub fn watch(title: &Title, window: &mut Window, cx: &mut App) {
    let live = match airing(title) {
        Airing::At(start) => {
            let at = when(start.timestamp_millis());
            return shell::say(cx, format!("{} starts {at}", title.name));
        }
        Airing::Over => return shell::say(cx, format!("{} is over.", title.name)),
        airing => airing == Airing::Live,
    };
    play(title, live, window, cx);
}

fn play(title: &Title, live: bool, window: &mut Window, cx: &mut App) {
    let wanted = Ask {
        kind: title.r#type.clone(),
        title_id: title.id.clone(),
        video_id: title.id.clone(),
        source_id: None,
        live,
        name: title.name.clone(),
    };
    shell::play(wanted, window, cx);
}

// ---- what the rows hold

/// What the large poster shows.
#[derive(Clone)]
pub enum Pick {
    /// The best of the day.
    Best,
    Event(String),
    /// Its next match, or the team alone.
    Team(Arc<Team>),
}

#[derive(Debug, PartialEq)]
enum Content {
    /// By place in the day.
    Events(Vec<usize>),
    Drivers,
    /// The followed teams, by place in the day, then the `+`.
    Teams(Vec<usize>),
}

#[derive(Debug, PartialEq)]
struct Line {
    key: String,
    name: String,
    logo: Option<String>,
    content: Content,
}

impl Line {
    fn new(name: impl Into<String>, content: Content) -> Self {
        let name = name.into();
        Self {
            key: name.clone(),
            name,
            logo: None,
            content,
        }
    }
}

pub fn sport_name(sport: &str) -> &'static str {
    match sport {
        "football" => "Football",
        "motor_sports" => "F1",
        "fight" => "Fights",
        "hockey" => "Hockey",
        "basketball" => "Basketball",
        "american_football" => "NFL",
        "baseball" => "Baseball",
        "tennis" => "Tennis",
        "rugby" => "Rugby",
        "golf" => "Golf",
        "cricket" => "Cricket",
        "darts" => "Darts",
        "volleyball" => "Volleyball",
        "afl" => "AFL",
        "billiards" => "Billiards",
        _ => "Other sports",
    }
}

/// Sports whose teams can be followed.
fn has_teams(sport: &str) -> bool {
    [
        "football",
        "hockey",
        "basketball",
        "american_football",
        "baseball",
    ]
    .contains(&sport)
}

/// `soccer:359`: a club is the same in all its competitions.
pub fn club(id: &str) -> Option<(&str, &str)> {
    let (path, number) = id.strip_prefix("espn:")?.split_once(':')?;
    Some((path.split('/').next()?, number))
}

fn plays(event: &SportEvent, id: &str) -> bool {
    match &event.shape {
        Shape::Duel { home, away } => [home, away]
            .iter()
            .any(|side| club(&side.team.id) == club(id)),
        _ => false,
    }
}

fn is_of(event: &SportEvent, sport: Option<&str>) -> bool {
    sport.is_none_or(|sport| event.sport == sport)
}

/// The places of the events of this filter that are not over, live first, then by start.
fn coming(day: &SportDay, filter: Option<&str>) -> Vec<usize> {
    day.events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.status != Status::Over && is_of(e, filter))
        .map(|(n, _)| n)
        .collect()
}

/// The poster of the day: the one that deserves it the most.
fn best(day: &SportDay, filter: Option<&str>) -> Option<usize> {
    let all = coming(day, filter);
    let worth = |n: &&usize| match &day.events[**n].shape {
        Shape::Show => false,
        Shape::Race(race) => race.round.is_some(),
        _ => true,
    };
    let top = |a: &&usize, b: &&usize| day.events[**a].rank.total_cmp(&day.events[**b].rank);
    let found = all.iter().filter(worth).max_by(top);
    found.or_else(|| all.iter().max_by(top)).copied()
}

fn by_rank(day: &SportDay, mut places: Vec<usize>) -> Vec<usize> {
    places.sort_by(|a, b| day.events[*b].rank.total_cmp(&day.events[*a].rank));
    places
}

/// The rows of a filter, made once when the day comes.
fn lines(day: &SportDay, filter: Option<&str>, hero: Option<usize>, now: i64) -> Vec<Line> {
    let at = |n: usize| &day.events[n];
    let all = coming(day, filter);
    let (live, rest): (Vec<usize>, Vec<usize>) =
        all.into_iter().partition(|n| at(*n).status == Status::Live);
    let mut lines = Vec::new();
    let mut add = |name: &str, places: Vec<usize>| {
        if !places.is_empty() {
            lines.push(Line::new(name, Content::Events(places)));
        }
    };
    let few = |places: Vec<usize>, count: usize| places.into_iter().take(count).collect();
    match filter {
        None => {
            let worth = |n: &usize| !matches!(at(*n).shape, Shape::Show) || at(*n).rank > 60.;
            let on = live.iter().copied().filter(worth).collect();
            add("Live now", few(by_rank(day, on), 8));
            let soon = rest.iter().copied().filter(|n| {
                let close = at(*n).starts_at.is_some_and(|s| s - now < 8 * DAY);
                close && Some(*n) != hero && !matches!(at(*n).shape, Shape::Show)
            });
            let mut seen: Vec<(&str, usize)> = Vec::new();
            let miss: Vec<usize> = by_rank(day, soon.collect())
                .into_iter()
                .filter(|n| {
                    let league = at(*n).league.as_str();
                    match seen.iter_mut().find(|(name, _)| *name == league) {
                        Some((_, count)) => {
                            *count += 1;
                            *count <= 2
                        }
                        None => {
                            seen.push((league, 1));
                            true
                        }
                    }
                })
                .take(8)
                .collect();
            let mine = rest.iter().copied();
            let mine = mine.filter(|n| at(*n).mine && !miss.contains(n)).collect();
            add("Don’t miss", miss);
            add("My teams", few(mine, 8));
            let races = rest
                .iter()
                .copied()
                .filter(|n| matches!(&at(*n).shape, Shape::Race(race) if race.round.is_some()));
            let numbered = rest
                .iter()
                .copied()
                .filter(|n| matches!(at(*n).shape, Shape::Fight { numbered: true, .. }));
            let mut big: Vec<usize> = races.take(4).chain(numbered).collect();
            big.sort_by_key(|n| at(*n).starts_at);
            add("Big dates", few(big, 6));
        }
        Some("motor_sports") => {
            add("Live now", live);
            let mut season: Vec<usize> = (0..day.events.len())
                .filter(|n| matches!(at(*n).shape, Shape::Race(_)))
                .collect();
            season.sort_by_key(|n| at(*n).starts_at);
            let year = season.last().and_then(|n| at(*n).starts_at);
            let year = year.map(|ms| local(ms).format("%Y").to_string());
            let name = format!("Season {}", year.unwrap_or_default());
            add(name.trim_end(), season);
            lines.push(Line::new("Drivers", Content::Drivers));
        }
        Some("fight") => {
            add("Live now", live);
            let (ufc, other): (Vec<usize>, Vec<usize>) = rest
                .into_iter()
                .partition(|n| matches!(at(*n).shape, Shape::Fight { .. }));
            add("UFC", few(ufc, 14));
            add("Boxing, MMA and wrestling", few(other, 14));
        }
        Some(_) => {
            add("Live now", live);
            let mut leagues: Vec<(&str, Vec<usize>)> = Vec::new();
            for n in rest {
                let league = at(n).league.as_str();
                match leagues.iter_mut().find(|(name, _)| *name == league) {
                    Some((_, places)) => places.push(n),
                    None => leagues.push((league, vec![n])),
                }
            }
            let first = |places: &[usize]| places.iter().map(|n| at(*n).rank).fold(0., f64::max);
            leagues.sort_by(|a, b| first(&b.1).total_cmp(&first(&a.1)));
            for (league, places) in leagues {
                let logo = places.iter().find_map(|n| at(*n).league_logo.clone());
                let name = match league.is_empty() {
                    true => "Other".to_owned(),
                    false => league.to_owned(),
                };
                lines.push(Line {
                    logo,
                    ..Line::new(name, Content::Events(few(places, 16)))
                });
            }
        }
    }
    if filter.is_none_or(has_teams) {
        let teams: Vec<usize> = (0..day.followed.len())
            .filter(|n| filter.is_none_or(|sport| day.followed[*n].sport == sport))
            .collect();
        let name = if filter.is_some() && !teams.is_empty() {
            "My teams"
        } else {
            "Follow a team"
        };
        lines.push(Line {
            key: "teams".to_owned(),
            ..Line::new(name, Content::Teams(teams))
        });
    }
    lines
}

// ---- the page

#[derive(Clone, PartialEq)]
enum Panel {
    Card(String),
    Track(String),
}

pub struct Sport {
    filter: Option<SharedString>,
    day: Loaded<Arc<SportDay>>,
    lines: Rc<Vec<Line>>,
    best: Option<usize>,
    pick: Pick,
    drivers: Rc<Vec<Driver>>,
    panel: Option<Panel>,
    panel_scroll: Entity<Scroll>,
    panel_focus: FocusHandle,
    /// An addon plays the matches. `true` until it is known.
    played: bool,
    /// How to get one, once it is on screen.
    guide: Option<Entity<Guide>>,
    /// The scene on screen, the one it comes over, and how far it came.
    shown: Option<String>,
    before: Option<String>,
    come: SpringState,
    clock: Clock,
    /// Since when the circuit of the poster draws itself.
    drawing_since: Instant,
    scroll: Entity<Scroll>,
    asking: Task<()>,
    asking_drivers: Task<()>,
    asking_addons: Task<()>,
    _again: Task<()>,
    _changes: Subscription,
}

impl Sport {
    pub fn new(filter: Option<SharedString>, pick: Pick, cx: &mut Context<Self>) -> Self {
        let changes = on_change(cx, |this, event, cx| match event {
            Event::AddonsChanged | Event::Resync => {
                this.load(cx);
                this.load_addons(cx);
            }
            Event::SportChanged => this.load(cx),
            // The list kept was old, a newer one came.
            Event::ContentUpdated { path } if path.contains("/sport") => this.load(cx),
            _ => {}
        });
        let again = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGAIN).await;
                if this.update(cx, |this, cx| this.load(cx)).is_err() {
                    return;
                }
            }
        });
        let mut sport = Self {
            filter,
            day: Loaded::Waiting,
            lines: Rc::default(),
            best: None,
            pick,
            drivers: Rc::default(),
            panel: None,
            panel_scroll: cx.new(|_| Scroll::default()),
            panel_focus: cx.focus_handle(),
            played: true,
            guide: None,
            shown: None,
            before: None,
            come: still(0.),
            clock: Clock::default(),
            drawing_since: Instant::now(),
            scroll: cx.new(|_| Scroll::default()),
            asking: Task::ready(()),
            asking_drivers: Task::ready(()),
            asking_addons: Task::ready(()),
            _again: again,
            _changes: changes,
        };
        sport.load(cx);
        sport.load_addons(cx);
        sport
    }

    fn load_addons(&mut self, cx: &mut Context<Self>) {
        self.asking_addons = ask(
            cx,
            |core| async move { core.addons().await },
            |this, addons, _| {
                let Ok(addons) = addons else { return };
                let plays = |types: &[String]| types.iter().any(|one| one == SPORT);
                this.played = addons.iter().any(|a| a.enabled && plays(&a.types));
                if this.played {
                    this.guide = None;
                }
            },
        );
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asking = ask(
            cx,
            |core| async move { core.sport_day().await },
            Self::loaded,
        );
        if self.filter.as_deref() == Some("motor_sports") {
            self.asking_drivers = ask(
                cx,
                |core| async move { core.f1_drivers().await },
                |this, drivers, _| {
                    if let Ok(drivers) = drivers {
                        this.drivers = Rc::new(drivers);
                    }
                },
            );
        }
    }

    fn loaded(&mut self, day: Result<Arc<SportDay>>, _: &mut Context<Self>) {
        // Nothing at all, and sources that did not answer: it is broken, not empty.
        let day = day.and_then(
            |day| match day.events.is_empty() && !day.problems.is_empty() {
                true => Err(Error::new(
                    Code::UpstreamUnreachable,
                    "no source of sport answered",
                )),
                false => Ok(day),
            },
        );
        self.day.settle(day);
        let Some(day) = self.day.ready() else {
            return;
        };
        let filter = self.filter.as_deref();
        self.best = best(day, filter);
        let now = Utc::now().timestamp_millis();
        self.lines = Rc::new(lines(day, filter, self.best, now));
    }

    fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        self.pick = pick;
        self.scroll.update(cx, |scroll, _| scroll.go(0.));
        cx.notify();
    }

    fn event(&self, id: &str) -> Option<&SportEvent> {
        self.day.ready()?.events.iter().find(|e| e.id == id)
    }

    /// The key of the scene of the large poster, and what it shows.
    fn subject(&self) -> Option<(String, Subject<'_>)> {
        let day = self.day.ready()?;
        let event = match &self.pick {
            Pick::Best => None,
            Pick::Event(id) => self.event(id),
            Pick::Team(team) => {
                let next = day
                    .events
                    .iter()
                    .find(|e| e.status != Status::Over && plays(e, &team.id));
                match next {
                    Some(event) => Some(event),
                    None => return Some((format!("t:{}", team.id), Subject::Team(team))),
                }
            }
        };
        let event = event.or_else(|| self.best.map(|n| &day.events[n]))?;
        Some((format!("e:{}", event.id), Subject::Event(event)))
    }

    fn scene_of(&self, key: &str) -> Option<Subject<'_>> {
        if let Some(id) = key.strip_prefix("e:") {
            return self.event(id).map(Subject::Event);
        }
        let id = key.strip_prefix("t:")?;
        let followed = self.day.ready()?.followed.iter().find(|t| t.id == id);
        match (followed, &self.pick) {
            (Some(team), _) => Some(Subject::Team(team)),
            (None, Pick::Team(team)) if team.id == id => Some(Subject::Team(team)),
            _ => None,
        }
    }

    fn follows(&self, id: &str) -> bool {
        let followed = self.day.ready().map(|day| &day.followed);
        followed.is_some_and(|all| all.iter().any(|team| club(&team.id) == club(id)))
    }

    // ---- the large poster

    /// The scene behind the page, and what darkens it. It stays while the rows pass over it.
    fn behind(&mut self, offset: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let key = self.subject().map(|(key, subject)| {
            let deep = subject.deep();
            look::follow(Some(Tones { deep, accent: deep }), cx);
            key
        });
        if key.is_none() {
            look::follow(None, cx);
        }
        if key != self.shown {
            self.before = self.shown.take();
            self.shown = key;
            self.come = still(0.);
            self.clock.stop();
            self.drawing_since = Instant::now();
        }
        let spring = look::motion(0.6, cx);
        let calm = cx.reduce_motion();
        if calm || spring.is_settled(self.come, 1., 0.003) {
            self.come = still(1.);
            self.clock.stop();
        } else {
            let past = self.clock.tick(window.refresh_interval(cx));
            self.come = spring.step(self.come, 1., past);
            window.request_animation_frame();
        }
        let come = self.come.position.clamp(0., 1.);
        let passed_ink = self.drawing_since.elapsed().as_secs_f32() - INK.0;
        let ink = match calm {
            true => 1.,
            false => (passed_ink / INK.1).clamp(0., 1.),
        };
        let ink = ink * ink * (3. - 2. * ink);
        let race = self.subject().is_some_and(|(_, subject)| {
            matches!(subject, Subject::Event(e) if matches!(e.shape, Shape::Race(_)))
        });
        if race && ink < 1. {
            window.request_animation_frame();
        }
        let old = self.before.as_deref().filter(|_| come < 1.);
        let old = old.and_then(|key| self.scene_of(key));
        let old = old.map(|subject| poster::scene(subject, 1., 1., window, cx));
        let new = self.shown.as_deref().and_then(|key| self.scene_of(key));
        let new = new.map(|subject| poster::scene(subject, come, ink, window, cx).opacity(come));
        let page = look::page(cx);
        let gone = page.opacity(0.);
        let passed = (offset / f32::from(pts(420., window))).clamp(0., 1.) * 0.92;
        div()
            .absolute()
            .inset_0()
            .size_full()
            .overflow_hidden()
            .children(old)
            .children(new)
            .child(ui::veil(0., (page, 0.14), (gone, 0.56)))
            .child(ui::veil(0., (page.opacity(0.6), 0.2), (gone, 0.42)))
            .child(ui::veil(180., (black().opacity(0.45), 0.), (gone, 0.16)))
            .child(div().absolute().inset_0().bg(page.opacity(passed)))
    }

    fn buttons(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut buttons: Vec<AnyElement> = Vec::new();
        let Some((_, subject)) = self.subject() else {
            return buttons;
        };
        let team = match &self.pick {
            Pick::Team(team) => Some(team.clone()),
            _ => None,
        };
        if let Subject::Event(event) = subject {
            let starts = event.starts_at.filter(|_| event.status == Status::Planned);
            if event.status == Status::Live {
                match &event.watch {
                    Some(title) => {
                        let title = title.clone();
                        let button = ui::go("watch", Icon::PlayFull, "Watch live", cx)
                            .on_click(move |_, window, cx| play(&title, true, window, cx));
                        buttons.push(button.into_any_element());
                    }
                    None if !self.played => {
                        let button = ui::go("how-to-watch", Icon::PlayFull, "Watch live", cx);
                        let button = button.on_click(cx.listener(|this, _, window, cx| {
                            // Under the large poster: nearly at the top of the window.
                            let to = f32::from(pts(hero_height(window) - TOP, window));
                            this.scroll.update(cx, |scroll, _| scroll.go(to));
                            cx.notify();
                        }));
                        buttons.push(button.into_any_element());
                    }
                    None => buttons.push(
                        ui::faint("No addon has it yet.")
                            .h(pt(48.))
                            .flex()
                            .items_center()
                            .text_size(pt(16.))
                            .into_any_element(),
                    ),
                }
            } else if starts.is_some() {
                let set = reminders::is_set(&event.id, cx);
                let (drawing, name) = match set {
                    true => (Icon::Check, "Reminder set"),
                    false => (Icon::Bell, "Remind me"),
                };
                let id = event.id.clone();
                let button = ui::go("remind", drawing, name, cx)
                    .tooltip(ui::tip("KK tells you when it starts, while it is open."))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(event) = this.event(&id) {
                            let event = event.clone();
                            reminders::toggle(&event, reminder_name(&event), cx);
                        }
                    }));
                buttons.push(button.into_any_element());
            }
            let id = event.id.clone();
            match &event.shape {
                Shape::Fight { card, .. } if !card.is_empty() => {
                    let name = format!("All {} fights", card.len());
                    let button = ui::pill("all-fights", name, window, cx).on_click(cx.listener(
                        move |this, _, window, cx| this.open(Panel::Card(id.clone()), window, cx),
                    ));
                    buttons.push(button.into_any_element());
                }
                Shape::Race(race) => {
                    if race.track.is_some() {
                        let button = ui::pill("track", "Track", window, cx).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open(Panel::Track(id.clone()), window, cx)
                            },
                        ));
                        buttons.push(button.into_any_element());
                    }
                    if self.filter.is_none() {
                        let button =
                            ui::pill("season", "Season", window, cx).on_click(|_, window, cx| {
                                let f1 = Some(SharedString::from("motor_sports"));
                                shell::go(Route::Sport(f1), window, cx);
                            });
                        buttons.push(button.into_any_element());
                    }
                }
                _ => {}
            }
        }
        if let Some(team) = team {
            let on = self.follows(&team.id);
            let (drawing, name) = match on {
                true => (Icon::Check, "Following"),
                false => (Icon::Plus, "Follow"),
            };
            let id = team.id.clone();
            let click = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let id = id.clone();
                tell(
                    cx,
                    move |core| async move { core.follow_team(&id, !on).await },
                );
            };
            let button = match subject {
                Subject::Team(_) => ui::go("follow", drawing, name, cx).on_click(click),
                Subject::Event(_) => ui::pill("follow", name, window, cx).on_click(click),
            };
            buttons.push(button.into_any_element());
        }
        buttons
    }

    fn hero(&mut self, height: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let hero = div().relative().flex_none().w_full().h(pt(height));
        let buttons = self.buttons(window, cx);
        let hide = prefs(cx).on(prefs::HIDE_SCORES);
        let Some((key, subject)) = self.subject() else {
            return hero;
        };
        let id = SharedString::from(format!("sport-words-{key}"));
        let come = ui::eased(id, 0., 1., 0.42, window, cx).clamp(0., 1.);
        let words = poster::words(subject, hide, buttons, window, cx);
        hero.child(
            div()
                .absolute()
                .left(pt(EDGE))
                .bottom(pt(44. - 12. * (1. - come)))
                .opacity(come)
                .child(words),
        )
    }

    // ---- the rows

    fn height(&self, line: &Line, cx: &App) -> f32 {
        ui::row_height(match line.content {
            Content::Events(_) => tile::shape(cx).1,
            Content::Drivers => ui::poster(cx).0 * 1.5 + DRIVER_WORDS,
            Content::Teams(_) => CREST,
        })
    }

    fn draw(&self, line: &Line, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let filter = self.filter.clone().unwrap_or_default();
        let id = SharedString::from(format!("sport-{filter}-{}", line.key));
        let rail = ElementId::from(id.clone());
        let page = cx.weak_entity();
        let day = self.day.ready().cloned();
        let rail = match (&line.content, day) {
            (Content::Events(places), Some(day)) => {
                let hide = prefs(cx).on(prefs::HIDE_SCORES);
                let tile = |n: usize, window: &mut Window, cx: &mut App| {
                    let event = &day.events[places[n]];
                    let (page, event_id) = (page.clone(), event.id.clone());
                    let open = move |_: &mut Window, cx: &mut App| {
                        let id = event_id.clone();
                        let _ = page.update(cx, |this, cx| this.pick(Pick::Event(id), cx));
                    };
                    let own = SharedString::from(format!("{id}-{}", event.id));
                    tile::tile(own, event, hide, open, window, cx).into_any_element()
                };
                ui::rail(
                    rail,
                    places.len(),
                    tile::shape(cx),
                    tile::WORDS,
                    tile,
                    window,
                    cx,
                )
            }
            (Content::Teams(places), Some(day)) => {
                let count = places.len() + 1;
                let team = |n: usize, window: &mut Window, cx: &mut App| {
                    let Some(team) = places.get(n).map(|place| &day.followed[*place]) else {
                        return all_teams(window, cx).into_any_element();
                    };
                    let (page, picked) = (page.clone(), Arc::new(team.clone()));
                    let own = SharedString::from(format!("{id}-{}", team.id));
                    crest(own, team, window, cx)
                        .on_click(move |_, _, cx| {
                            let team = picked.clone();
                            let _ = page.update(cx, |this, cx| this.pick(Pick::Team(team), cx));
                        })
                        .into_any_element()
                };
                ui::rail(rail, count, (CREST, CREST), 0., team, window, cx)
            }
            _ => {
                let width = ui::poster(cx).0;
                let drivers = self.drivers.clone();
                let one = |n: usize, window: &mut Window, cx: &mut App| {
                    driver(&drivers[n], width, window, cx).into_any_element()
                };
                let shape = (width, width * 1.5 + DRIVER_WORDS);
                ui::rail(rail, drivers.len(), shape, DRIVER_WORDS, one, window, cx)
            }
        };
        let more = matches!(line.content, Content::Teams(_)).then_some(Route::Teams);
        let logo = line.logo.as_deref();
        let logo = logo.and_then(|url| picture(url, pts(40., window), window, cx));
        row(id, &line.name, logo, more, rail, cx)
    }

    fn rows(&self, before: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let one = f32::from(pts(1., window));
        let guide = self.guide.clone();
        let before = before + if guide.is_some() { guide::HEIGHT } else { 0. };
        let top = self.scroll.read(cx).offset() / one - before;
        let bottom = top + f32::from(window.viewport_size().height) / one;
        let lines = self.lines.clone();
        let mut at = 0.;
        let mut shown = Vec::new();
        for line in lines.iter() {
            if matches!(line.content, Content::Drivers) && self.drivers.is_empty() {
                continue;
            }
            let height = self.height(line, cx);
            if at + height > top - 200. && at < bottom + 300. {
                let row = self.draw(line, window, cx);
                shown.push(row.absolute().top(pt(at)).left_0());
            }
            at += height;
        }
        let none = !lines
            .iter()
            .any(|line| matches!(line.content, Content::Events(_)));
        let nothing = (none && self.day.ready().is_some()).then(|| {
            let sport = self.filter.as_deref().map(sport_name);
            let text = match sport {
                Some(sport) => format!("Nothing planned in {sport} this week."),
                None => "Nothing planned this week.".to_owned(),
            };
            div()
                .px(pt(EDGE))
                .pb(pt(24.))
                .flex()
                .items_center()
                .gap(pt(16.))
                .child(ui::faint(text).text_size(pt(16.)))
                .child(
                    ui::small("choose-sports", "Choose sports and leagues", cx).on_click(
                        |_, window, cx| shell::go(Route::Settings(Section::Sport), window, cx),
                    ),
                )
        });
        div()
            .flex_none()
            .w_full()
            .pb(pt(56.))
            .children(guide)
            .children(nothing)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(pt(at))
                    .children(shown),
            )
    }

    // ---- the panel at the right

    fn open(&mut self, panel: Panel, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = Some(panel);
        self.panel_scroll.update(cx, |scroll, _| scroll.reset());
        self.panel_focus.focus(window, cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.panel = None;
        cx.notify();
    }

    fn panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, body) = match self.panel.as_ref()? {
            Panel::Card(id) => {
                let event = self.event(id)?;
                (event.name.clone(), card(event)?)
            }
            Panel::Track(id) => {
                let event = self.event(id)?;
                let Shape::Race(race) = &event.shape else {
                    return None;
                };
                (race.circuit.clone(), circuit(race)?)
            }
        };
        let close = ui::tool("close-panel", Icon::Close, "Close", 20., cx)
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        let content = ui::scrolling("sport-panel", &self.panel_scroll, window, cx)
            .size_full()
            .px(pt(12.))
            .pb(pt(14.))
            .child(body);
        let panel = div()
            .id("panel")
            .occlude()
            .absolute()
            .right(pt(20.))
            .top(pt(BAR + 58.))
            .bottom(pt(20.))
            .w(pt(400.))
            .max_w(relative(0.9))
            .flex()
            .flex_col()
            .track_focus(&self.panel_focus)
            .on_action(cx.listener(|this, _: &Back, _, cx| this.close(cx)))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(glass(pts(26., window), Glass::Panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(pt(8.))
                    .pl(pt(22.))
                    .pr(pt(10.))
                    .pt(pt(12.))
                    .pb(pt(8.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(pt(20.))
                            .font_weight(FontWeight::BOLD)
                            .child(title),
                    )
                    .child(close),
            )
            .child(div().flex_1().min_h_0().child(content));
        Some(panel.into_any_element())
    }
}

/// `Arsenal – Lyon`
fn reminder_name(event: &SportEvent) -> String {
    match &event.shape {
        Shape::Duel { home, away } => {
            format!("{} – {}", home.team.short_name, away.team.short_name)
        }
        _ => event.name.clone(),
    }
}

/// Every bout of a night, the main event first.
fn card(event: &SportEvent) -> Option<Div> {
    let Shape::Fight { card, .. } = &event.shape else {
        return None;
    };
    let bouts = card.iter().enumerate().map(|(n, bout)| {
        let place = match n {
            0 => Some("Main event"),
            1 => Some("Co-main event"),
            _ => None,
        };
        let kind: Vec<&str> = place
            .into_iter()
            .chain(bout.weight_class.as_deref())
            .collect();
        let fighters = bout.fighters.iter().map(|fighter| {
            let flag = fighter.country.as_deref();
            let flag = flag.and_then(|c| crate::icons::nation(c, 20.));
            div()
                .flex()
                .items_center()
                .gap(pt(10.))
                .h(pt(30.))
                .child(div().flex_none().w(pt(20.)).children(flag))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::BOLD)
                        .child(fighter.name.clone()),
                )
                .children(fighter.record.clone().map(ui::faint))
        });
        div()
            .px(pt(10.))
            .py(pt(12.))
            .when(n > 0, |bout| bout.border_t_1().border_color(look::line()))
            .children(
                (!kind.is_empty())
                    .then(|| ui::faint(kind.join(", ")).text_size(pt(13.)).pb(pt(4.))),
            )
            .children(fighters)
    });
    Some(div().children(bouts))
}

/// The track with the numbers of its corners, and what is known of it.
fn circuit(race: &film_core::sport::Race) -> Option<Div> {
    let track = race.track.as_ref()?;
    let line = track.points.clone();
    // The same box and scale as the line.
    let (right, bottom) = line
        .iter()
        .fold((1f32, 1f32), |(x, y), p| (x.max(p[0]), y.max(p[1])));
    let (wide, high) = (348f32, 230f32);
    let scale = (wide / (right + 60.)).min(high / (bottom + 60.));
    let corners = track.corners.iter().map(move |corner| {
        let x = (wide - right * scale) / 2. + corner.at[0] * scale;
        let y = (high - bottom * scale) / 2. + corner.at[1] * scale;
        div()
            .absolute()
            .left(pt(x - 9.))
            .top(pt(y - 9.))
            .size(pt(18.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(rgb(0xe10600))
            .text_size(pt(10.))
            .font_weight(FontWeight::BOLD)
            .child(corner.number.to_string())
    });
    let drawing = canvas(
        |_, _, _| {},
        move |at, (), window, _| {
            let width = at.size.width * 0.018;
            if let Some((path, _)) = tile::track_path(&line, 1., at, width, true) {
                window.paint_path(path, white());
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();
    let km = race.length_km;
    let distance = km
        .zip(race.laps)
        .map(|(km, laps)| format!("{} km", (km * f64::from(laps)).round()));
    let turns = track.corners.len();
    let facts = [
        ("Length", km.map(|km| format!("{km} km"))),
        ("Laps", race.laps.map(|laps| laps.to_string())),
        ("Race distance", distance),
        ("Turns", (turns > 0).then(|| turns.to_string())),
    ];
    let facts = facts.into_iter().filter_map(|(name, value)| {
        Some(
            div()
                .flex()
                .justify_between()
                .gap(pt(12.))
                .px(pt(10.))
                .py(pt(10.))
                .border_t_1()
                .border_color(look::line())
                .child(ui::faint(name))
                .child(div().font_weight(FontWeight::BOLD).child(value?)),
        )
    });
    Some(
        div()
            .child(
                div()
                    .relative()
                    .mx_auto()
                    .mb(pt(14.))
                    .w(pt(wide))
                    .h(pt(high))
                    .child(drawing)
                    .children(corners),
            )
            .children(facts),
    )
}

/// The name of a row, with the logo of its league, then its tiles.
fn row(
    id: SharedString,
    name: &str,
    logo: Option<Arc<RenderImage>>,
    more: Option<Route>,
    rail: impl IntoElement,
    cx: &App,
) -> Div {
    let logo = logo.map(|shown| {
        let real = shown.size(0);
        let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
        let high = 24f32.min(40. / ratio);
        img(shown)
            .flex_none()
            .mr(pt(8.))
            .w(pt(high * ratio))
            .h(pt(high))
    });
    let title = div()
        .id(SharedString::from(format!("{id}-name")))
        .ml(pt(EDGE))
        .h(pt(26.))
        .max_w(relative(0.8))
        .flex()
        .items_center()
        .self_start()
        .gap(pt(4.))
        .children(logo)
        .child(ui::subheading(name.to_owned(), cx).truncate());
    let title = match more {
        Some(more) => title
            .role(Role::Link)
            .aria_label(format!("{name}, all teams"))
            .tab_index(0)
            .rounded(pt(8.))
            .cursor_pointer()
            .focus_visible(ui::ring(cx))
            .child(icon(Icon::Right, pt(20.)).opacity(0.5))
            .on_click(move |_, window, cx| shell::go(more.clone(), window, cx)),
        None => title,
    };
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .child(title)
        .child(div().mt(pt(-4.)).w_full().child(rail))
}

/// A square of a followed team, or the `+`.
fn square(
    id: SharedString,
    name: impl Into<SharedString>,
    content: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let hover = window.use_keyed_state((ElementId::from(id.clone()), "hover"), cx, |_, _| {
        Hover::default()
    });
    let face = ui::growing(
        &hover,
        (CREST, CREST),
        0.1,
        |frame| {
            frame
                .rounded(pt(20.))
                .flex()
                .items_center()
                .justify_center()
                .child(content)
        },
        cx,
    );
    let name = name.into();
    ui::bare(id, name.clone(), cx)
        .rounded(pt(20.))
        .hover(|style| style)
        .child(face)
        .tooltip(ui::tip(name))
}

fn crest(id: SharedString, team: &Team, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let shown = team.logo.as_deref();
    let shown = shown.and_then(|url| picture(url, pts(46., window), window, cx));
    let shown = shown.map(|shown| {
        canvas(
            |_, _, _| {},
            move |at, (), window, _| tile::contain(at, &shown, window),
        )
        .size(pt(46.))
    });
    square(id, team.name.clone(), div().children(shown), window, cx)
}

fn all_teams(window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let plus = icon(Icon::Plus, pt(26.)).text_color(look::dim());
    square("all-teams".into(), "All teams", plus, window, cx)
        .on_click(|_, window, cx| shell::go(Route::Teams, window, cx))
}

/// A tall picture cut at the bottom only: the head is at its top.
fn head_first(shown: Arc<RenderImage>, corner: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |at, (), window, _| {
            let real = shown.size(0);
            let ratio = real.width.0 as f32 / (real.height.0 as f32).max(1.);
            let width = (at.size.width * 1.04).max(at.size.height * ratio);
            let whole = size(width, width / ratio);
            let origin = point(at.center().x - width / 2., at.origin.y);
            let whole = Bounds::new(origin, whole);
            // One that cannot be drawn leaves its place empty.
            let _ = window.paint_image(at, whole, Corners::all(corner), shown.clone(), 0, false);
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// A driver: the picture on the colour of the team, the number large.
fn driver(one: &Driver, width: f32, window: &mut Window, cx: &mut App) -> Div {
    let own = u32::from_str_radix(one.color.trim_start_matches('#'), 16);
    let own = rgb(own.unwrap_or(0x2b3140));
    let shown = one.picture.as_deref();
    let shown = shown.and_then(|url| picture(url, pts(width * 1.2, window), window, cx));
    let corner = pts(ui::corners(cx), window);
    let white = tile::color([255; 3]);
    let black = tile::color([0; 3]);
    let face = div()
        .relative()
        .w(pt(width))
        .h(pt(width * 1.5))
        .rounded(pt(ui::corners(cx)))
        .bg(linear_gradient(
            165.,
            linear_color_stop(tile::mix(white, own, 0.16), 0.),
            linear_color_stop(tile::mix(black, own, 0.6), 1.),
        ))
        .children(shown.map(|shown| head_first(shown, corner)))
        .child(ui::shade(0.45, 0.6, cx))
        .child(
            div()
                .absolute()
                .left(pt(12.))
                .bottom(pt(8.))
                .font_family(look::WIDE)
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_size(pt(34.))
                .line_height(relative(1.1))
                .child(one.number.to_string()),
        )
        .child(ui::rim(cx));
    div()
        .w(pt(width))
        .child(face)
        .child(
            div()
                .mt(pt(11.))
                .text_size(pt(14.))
                .line_height(relative(1.3))
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(one.name.clone()),
        )
        .child(
            ui::faint(one.team.clone())
                .text_size(pt(13.))
                .line_height(relative(1.3))
                .truncate(),
        )
}

/// In a small window, its buttons are still on screen, and the first row begins.
fn hero_height(window: &Window) -> f32 {
    let room = window.viewport_size().height / pts(1., window);
    640f32.min((room - 90.).max(440.))
}

impl Render for Sport {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let offset = self.scroll.read(cx).offset();
        let page = div().size_full().relative();
        let this = cx.weak_entity();
        let again = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.day = Loaded::Waiting;
                this.load(cx);
                cx.notify();
            });
        };
        let height = hero_height(window);
        if !self.played && self.guide.is_none() {
            self.guide = Some(cx.new(|cx| Guide::new(window, cx)));
        }
        match &self.day {
            Loaded::Failed(error) => {
                look::follow(None, cx);
                let failed = ui::failed(error, again, cx);
                return page.child(div().pt(pt(TOP)).px(pt(EDGE)).child(failed));
            }
            Loaded::Waiting => {
                look::follow(None, cx);
                let shelves = (0..3).map(|_| ui::blank_shelf(cx));
                return page
                    .overflow_hidden()
                    .child(div().h(pt(height)))
                    .children(shelves);
            }
            Loaded::Ready(_) => {}
        }
        let height = if self.subject().is_some() {
            height
        } else {
            TOP
        };
        let behind = self.behind(offset, window, cx);
        let hero = self.hero(height, window, cx);
        let rows = self.rows(height, window, cx);
        let panel = self.panel(window, cx);
        page.child(behind)
            .child(
                ui::scrolling("sport", &self.scroll, window, cx)
                    .size_full()
                    .child(hero)
                    .child(rows),
            )
            .child(ui::top_edge(offset, window, cx))
            .children(panel)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn title(release_info: &str) -> Title {
        let title = serde_json::json!({
            "type": "sport", "id": "x", "name": "CA : TSN 1", "poster_shape": "landscape",
            "release_info": release_info, "genres": [],
        });
        serde_json::from_value(title).unwrap()
    }

    #[test]
    fn a_match_is_live_or_starts_at_the_hour_of_the_user() {
        let written = |time: DateTime<Utc>| time.format("%d %b %Y · %H:%M UTC").to_string();
        assert_eq!(airing(&title("LIVE")), Airing::Live);
        assert_eq!(airing(&title("2024")), Airing::Anytime);
        let begun = Utc::now() - TimeDelta::minutes(5);
        assert_eq!(airing(&title(&written(begun))), Airing::Live);
        let ended = Utc::now() - TimeDelta::hours(3);
        assert_eq!(airing(&title(&written(ended))), Airing::Over);
        let later = Utc::now() + TimeDelta::days(3);
        let Airing::At(start) = airing(&title(&written(later))) else {
            unreachable!()
        };
        assert_eq!(start.timestamp() / 60, later.timestamp() / 60);
    }

    #[test]
    fn a_day_is_said_as_people_say_it() {
        let today = local(1_800_000_000_000);
        let after = |days| day_from(today, today + TimeDelta::days(days));
        assert_eq!(after(0), "Today");
        assert_eq!(after(1), "Tomorrow");
        assert_eq!(
            after(3),
            (today + TimeDelta::days(3)).format("%A").to_string()
        );
        assert_eq!(
            after(9),
            (today + TimeDelta::days(9)).format("%-d %b").to_string()
        );
    }

    fn event(id: &str, sport: &str, league: &str, status: Status, rank: f64) -> SportEvent {
        serde_json::from_value(serde_json::json!({
            "id": id, "sport": sport, "league": league, "league_logo": null, "name": id,
            "starts_at": 1000, "status": status, "clock": null, "place": null,
            "shape": {"shape": "show"}, "rank": rank, "mine": false, "picture": null,
            "watch": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_sport_has_one_row_for_each_league_the_best_first() {
        let day = SportDay {
            events: vec![
                event("live", "darts", "A", Status::Live, 3.),
                event("low", "darts", "A", Status::Planned, 1.),
                event("high", "darts", "B", Status::Planned, 2.),
                event("done", "darts", "B", Status::Over, 0.),
                event("other", "golf", "C", Status::Planned, 9.),
            ],
            followed: Vec::new(),
            sports: Vec::new(),
            problems: Vec::new(),
        };
        let rows = lines(&day, Some("darts"), None, 0);
        let rows: Vec<_> = rows.iter().map(|l| (l.name.as_str(), &l.content)).collect();
        let places = |all: &[usize]| Content::Events(all.to_vec());
        assert_eq!(
            rows,
            [
                ("Live now", &places(&[0])),
                ("B", &places(&[2])),
                ("A", &places(&[1])),
            ]
        );
        assert_eq!(best(&day, Some("darts")), Some(0));
        assert_eq!(best(&day, Some("rugby")), None);
    }
}
