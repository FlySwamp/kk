//! One page for everything: what the user watches, how it looks, the addons, this PC.

mod addons;
mod computer;
mod look;
mod rows;
mod services;
mod sport;

use std::collections::BTreeMap;
use std::sync::Arc;

use film_core::catalog::home::HomePage;
use film_core::events::Event;
use film_core::user::settings::{self, Kind, Setting, Unit};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::{Value, json};

use super::Section;
use crate::engine::{Loaded, ask, on_change, tell};
use crate::glass::{Choices, Slider, Switch};
use crate::icons::{Icon, icon};
use crate::look as theme;
use crate::prefs::{self, Prefs, prefs};
use crate::shell::{self, Route};
use crate::ui::{self, EDGE, Line, Scroll, TOP, pt, pts};
use crate::words;

type Listed = &'static [(Section, &'static str, Icon)];

/// The list on the left.
const GROUPS: [(&str, Listed); 4] = [
    (
        "Look",
        &[
            (Section::Look, "Appearance", Icon::Brush),
            (Section::Home, "Home page", Icon::Home),
        ],
    ),
    (
        "Watching",
        &[
            (Section::Player, "Player", Icon::PlayBox),
            (Section::Subtitles, "Subtitles", Icon::Subtitles),
            (Section::Sound, "Sound", Icon::Volume),
            (Section::Picture, "Picture", Icon::Tune),
        ],
    ),
    (
        "Finding videos",
        &[
            (Section::Quality, "Quality", Icon::Gem),
            (Section::Addons, "Addons", Icon::Puzzle),
            (Section::Debrid, "Debrid", Icon::Bolt),
            (Section::Sport, "Sport", Icon::Cup),
        ],
    ),
    (
        "This PC",
        &[
            (Section::App, "App", Icon::Window),
            (Section::Shortcuts, "Shortcuts", Icon::Keys),
            (Section::About, "About", Icon::Info),
        ],
    ),
];

/// Each group of each section, and its lines: a setting, or something `special` draws.
const LAYOUT: &[(Section, &str, &[&str])] = &[
    (Section::Look, "Themes", &["themes"]),
    (
        Section::Look,
        "Color",
        &["color", prefs::ACCENT_AUTO, prefs::PAGE_COLOR, prefs::GLASS],
    ),
    (
        Section::Look,
        "Text",
        &[prefs::FONT, prefs::TEXT_SIZE, prefs::TITLES],
    ),
    (Section::Look, "Motion", &[prefs::SPEED, prefs::BOUNCE]),
    (Section::Home, "Rows", &["rows"]),
    (
        Section::Home,
        "",
        &[
            prefs::HOME_ROWS,
            settings::CONTINUE_ORDER,
            settings::UNRELEASED,
        ],
    ),
    (
        Section::Home,
        "Big poster",
        &[
            prefs::HERO_HEIGHT,
            prefs::HERO_ALIGN,
            prefs::HERO_LOGO,
            prefs::HERO_SUMMARY,
            prefs::HERO_STRIP,
        ],
    ),
    (
        Section::Home,
        "Posters",
        &[
            prefs::SHAPE,
            prefs::POSTER_WIDTH,
            prefs::CORNERS,
            prefs::SPACE,
            prefs::NAMES,
            prefs::HOVER,
            prefs::PROGRESS,
            prefs::HIDE_UNSEEN,
        ],
    ),
    (
        Section::Player,
        "Playback",
        &[settings::RESUME, prefs::JUMP, prefs::HOLD_SPEED],
    ),
    (
        Section::Player,
        "Skip",
        &[
            settings::SKIP_RECAP,
            settings::SKIP_INTRO,
            settings::SKIP_CREDITS,
        ],
    ),
    (
        Section::Player,
        "Next episode",
        &[
            settings::AUTOPLAY,
            settings::NEXT_SHOWN,
            settings::COUNTDOWN,
            settings::SAME_VERSION,
            settings::PREPARE,
        ],
    ),
    (
        Section::Player,
        "On screen",
        &[prefs::TIME_LEFT, prefs::PAUSE_INFO, prefs::AHEAD],
    ),
    (
        Section::Subtitles,
        "Language",
        &[
            settings::SUBTITLES,
            settings::SUBTITLE_LANGUAGES,
            settings::ONLY_MY_SUBTITLES,
        ],
    ),
    (
        Section::Subtitles,
        "Style",
        &[
            prefs::SUB_SIZE,
            prefs::SUB_COLOR,
            prefs::SUB_BACKGROUND,
            prefs::SUB_HEIGHT,
            prefs::SUB_FONT,
        ],
    ),
    (
        Section::Subtitles,
        "Text",
        &[
            settings::FIX_TIMING,
            settings::HIDE_SOUNDS,
            prefs::SUB_STYLE,
        ],
    ),
    (
        Section::Sound,
        "Voices",
        &[settings::AUDIO, settings::ANIME_AUDIO],
    ),
    (
        Section::Sound,
        "Output",
        &[
            prefs::SPEAKERS,
            prefs::NIGHT,
            prefs::VOLUME,
            prefs::AMPLIFIER,
        ],
    ),
    (
        Section::Picture,
        "Screen",
        &[prefs::PICTURE, prefs::FILM_LIGHT, prefs::SCREEN_HDR],
    ),
    (
        Section::Picture,
        "Advanced",
        &[
            prefs::GRAPHICS_CARD,
            prefs::SMOOTH,
            prefs::COLOR_BANDS,
            prefs::SHARPEN,
            prefs::TRUE_HDR,
        ],
    ),
    (
        Section::Quality,
        "Limits",
        &[
            settings::MAX_HEIGHT,
            settings::HDR,
            settings::MAX_MOVIE,
            settings::MAX_EPISODE,
        ],
    ),
    (
        Section::Quality,
        "KK's choice",
        &[
            settings::PICK_FIRST,
            settings::READY_FIRST,
            settings::HIDE_CINEMA,
            prefs::FILE_NAMES,
        ],
    ),
    (
        Section::Quality,
        "If a file fails",
        &[settings::TRIES, settings::GIVE_UP, settings::REMEMBER],
    ),
    (
        Section::Quality,
        "Torrents",
        &[settings::TORRENTS, settings::GIVE_BACK],
    ),
    (Section::Sport, "Matches", &[prefs::HIDE_SCORES, "teams"]),
    (Section::Sport, "Sports and leagues", &["sports"]),
    (
        Section::App,
        "General",
        &[settings::TEXT_LANGUAGE, settings::ANNOUNCE_EPISODES],
    ),
    (Section::App, "Backup", &["save", "load"]),
    (Section::App, "Bring your library", &["stremio", "nuvio"]),
    (
        Section::App,
        "Storage",
        &[
            "videos",
            settings::KEEP_VIDEOS,
            "disk",
            "pictures",
            "history",
        ],
    ),
];

/// The name of a line, and a few words under it only when something would be lost without them.
fn text(id: &str) -> (&'static str, &'static str) {
    let name = match id {
        "load" => return ("Load a backup", "Replaces everything"),
        "disk" => return ("Kept on", "Moving erases them"),
        settings::TORRENTS => return ("Play from people", "They see your IP address"),
        prefs::SCREEN_HDR => return ("HDR", "On for HDR films"),
        prefs::GRAPHICS_CARD => return ("Fast video", "Off if the picture breaks"),
        prefs::TRUE_HDR => return ("HDR colors everywhere", "NVIDIA, screen in HDR"),
        prefs::SHARPEN => return ("Sharper picture", "NVIDIA"),
        prefs::AMPLIFIER => return ("Sound for an amplifier", "Dolby and DTS"),
        "themes" => "Themes",
        "color" => "Color",
        "rows" => "Rows on Home",
        "teams" => "My teams",
        "save" => "Save a backup",
        "stremio" => "Import from Stremio",
        "nuvio" => "Import from Nuvio",
        "videos" => "Videos",
        settings::KEEP_VIDEOS => "Keep at most",
        "pictures" => "Pictures",
        "history" => "Watch history",
        prefs::ACCENT_AUTO => "Color from the picture",
        prefs::PAGE_COLOR => "Page color",
        prefs::GLASS => "Glass",
        prefs::FONT => "Font",
        prefs::TEXT_SIZE => "Text size",
        prefs::TITLES => "Title weight",
        prefs::SPEED => "Speed",
        prefs::BOUNCE => "Bounce",
        prefs::HOME_ROWS => "Rows shown",
        settings::CONTINUE_ORDER => "Order of Continue watching",
        settings::UNRELEASED => "Titles not out yet",
        prefs::HERO_HEIGHT => "Height",
        prefs::HERO_ALIGN => "Text",
        prefs::HERO_LOGO => "Logo",
        prefs::HERO_SUMMARY => "Summary",
        prefs::HERO_STRIP => "Small posters",
        prefs::SHAPE => "Shape",
        prefs::POSTER_WIDTH => "Size",
        prefs::CORNERS => "Corners",
        prefs::SPACE => "Space",
        prefs::NAMES => "Names",
        prefs::HOVER => "Under the mouse",
        prefs::PROGRESS => "Progress line",
        prefs::HIDE_UNSEEN => "Hide spoilers",
        settings::RESUME => "Resume",
        prefs::JUMP => "Arrow keys",
        prefs::HOLD_SPEED => "Mouse held",
        settings::SKIP_RECAP => "Recap",
        settings::SKIP_INTRO => "Intro",
        settings::SKIP_CREDITS => "Credits",
        settings::AUTOPLAY => "Autoplay",
        settings::NEXT_SHOWN => "Offered",
        settings::COUNTDOWN => "Countdown",
        settings::SAME_VERSION => "Keep the same version",
        settings::PREPARE => "Get ready in advance",
        prefs::TIME_LEFT => "Time left",
        prefs::PAUSE_INFO => "Details when paused",
        prefs::AHEAD => "Load ahead",
        settings::SUBTITLES => "Show subtitles",
        settings::SUBTITLE_LANGUAGES => "Languages",
        settings::ONLY_MY_SUBTITLES => "Only these languages",
        prefs::SUB_SIZE => "Size",
        prefs::SUB_COLOR => "Color",
        prefs::SUB_BACKGROUND => "Background",
        prefs::SUB_HEIGHT => "Height",
        prefs::SUB_FONT => "Font",
        settings::FIX_TIMING => "Fix the timing",
        settings::HIDE_SOUNDS => "Hide sound descriptions",
        prefs::SUB_STYLE => "Keep anime styles",
        settings::AUDIO => "Languages",
        settings::ANIME_AUDIO => "Anime languages",
        prefs::SPEAKERS => "Speakers",
        prefs::NIGHT => "Night mode",
        prefs::VOLUME => "Volume",
        prefs::PICTURE => "Size",
        prefs::FILM_LIGHT => "Light around the film",
        prefs::SMOOTH => "Smoother movement",
        prefs::COLOR_BANDS => "Cleaner skies",
        settings::MAX_HEIGHT => "Best quality",
        settings::HDR => "HDR and Dolby Vision",
        settings::MAX_MOVIE => "Biggest movie",
        settings::MAX_EPISODE => "Biggest episode",
        settings::PICK_FIRST => "What matters most",
        settings::READY_FIRST => "Ready versions first",
        settings::HIDE_CINEMA => "Hide cinema recordings",
        prefs::FILE_NAMES => "File names",
        settings::TRIES => "Versions to try",
        settings::GIVE_UP => "Give up after",
        settings::REMEMBER => "Remember my choice for",
        settings::GIVE_BACK => "Share while watching",
        prefs::HIDE_SCORES => "Hide scores",
        "sports" => "Sports and leagues",
        settings::TEXT_LANGUAGE => "Language of titles",
        settings::ANNOUNCE_EPISODES => "Tell me about new episodes",
        _ => "",
    };
    (name, "")
}

fn word(option: &str) -> &'static str {
    match option {
        "button" => "Button",
        "automatic" => "Automatic",
        "off" => "Off",
        "always" => "Always",
        "ask" => "Ask",
        "never" => "Never",
        "language" => "Language",
        "picture" => "Picture",
        "smallest" => "Size",
        "foreign_parts" => "Foreign parts",
        "credits" => "At the credits",
        "one_minute" => "1 minute before the end",
        "two_minutes" => "2 minutes before the end",
        "last_watched" => "Last watched first",
        "new_episodes" => "New episodes first",
        "small" => "Small",
        "normal" => "Normal",
        "large" => "Large",
        "maximum" => "Maximum",
        "full" => "Full",
        "left" => "Left",
        "center" => "Center",
        "tall" => "Tall",
        "wide" => "Wide",
        "square" => "Square",
        "grow" => "Grow",
        "lift" => "Lift",
        "light" => "Light",
        "none" => "None",
        "short" => "Short",
        "fit" => "Fit",
        "fill" => "Fill",
        "zoom" => "Zoom",
        "stretch" => "Stretch",
        "1.5" => "1.5×",
        "2" => "2×",
        "3" => "3×",
        "strong" => "Strong",
        "stereo" => "Stereo",
        "surround" => "Surround",
        "white" => "White",
        "yellow" => "Yellow",
        "blue" => "Blue",
        "green" => "Green",
        "shadow" => "Shadow",
        "box" => "Box",
        "Inter" => "Inter",
        "Archivo" => "Archivo",
        "Segoe UI" => "Segoe UI",
        "Georgia" => "Georgia",
        "Arial" => "Arial",
        "Verdana" => "Verdana",
        _ => "",
    }
}

const LANGUAGES: [&str; 12] = [
    "en", "fr", "fr-FR", "fr-CA", "es", "de", "it", "pt", "ja", "ko", "zh", "original",
];

/// Without the question "still watching?", which this interface never asks.
fn backend_settings() -> impl Iterator<Item = Setting> {
    let all = settings::schema().into_iter();
    all.filter(|setting| setting.id != settings::STILL_WATCHING)
}

fn setting_of(id: &str) -> Option<Setting> {
    backend_settings()
        .chain(prefs::schema())
        .find(|setting| setting.id == id)
}

/// The places where a slider stops. "No limit" is the last one.
fn notches(id: &str, min: u32, max: u32, unit: Unit) -> Vec<u64> {
    let by = |step: u32| {
        (min..=max)
            .step_by(step as usize)
            .map(u64::from)
            .collect::<Vec<_>>()
    };
    match (id, unit) {
        (_, Unit::Lines) => vec![480, 720, 1080, 1440, 2160, 4320, 0],
        (settings::MAX_MOVIE, _) => vec![5, 10, 15, 20, 30, 40, 50, 60, 80, 100, 150, 200, 0],
        (settings::MAX_EPISODE, _) => vec![1, 2, 3, 5, 8, 10, 15, 20, 30, 50, 100, 0],
        (settings::KEEP_VIDEOS, _) => vec![0, 5, 10, 20, 30, 50, 100, 200, 300, 500],
        (_, Unit::Hours) => vec![0, 1, 4, 12, 24, 48, 72, 168],
        (settings::COUNTDOWN, _) => {
            let mut all = vec![3];
            all.extend((5..=60).step_by(5));
            all
        }
        (_, Unit::Seconds) => by(5),
        (prefs::CORNERS | prefs::SPACE | prefs::SUB_HEIGHT, _) => by(2),
        (prefs::POSTER_WIDTH, _) => by(4),
        (prefs::TITLES, _) => by(100),
        (prefs::PAGE_COLOR | prefs::GLASS | prefs::TEXT_SIZE | prefs::BOUNCE, _) => by(5),
        (prefs::VOLUME | prefs::SUB_SIZE | prefs::SPEED, _) => by(10),
        _ => by(1),
    }
}

/// What is written beside a slider.
fn shown(id: &str, number: u64, unit: Unit) -> String {
    match unit {
        Unit::Gigabytes if number == 0 && id == settings::KEEP_VIDEOS => "Nothing".to_owned(),
        Unit::Gigabytes | Unit::Lines if number == 0 => "No limit".to_owned(),
        Unit::Hours if number == 0 => "Off".to_owned(),
        Unit::Gigabytes => format!("{number} GB"),
        Unit::Lines => format!("{number}p"),
        Unit::Hours => format!("{number} h"),
        Unit::Seconds => format!("{number} s"),
        Unit::Count => match id {
            prefs::PAGE_COLOR
            | prefs::GLASS
            | prefs::TEXT_SIZE
            | prefs::SPEED
            | prefs::BOUNCE
            | prefs::VOLUME
            | prefs::SUB_SIZE
            | prefs::SUB_HEIGHT => format!("{number} %"),
            _ => number.to_string(),
        },
    }
}

/// The notch nearest to a value. 0 means "no limit" when it is the last one.
fn nearest(notches: &[u64], value: u64) -> usize {
    if let Some(at) = notches.iter().position(|n| *n == value) {
        return at;
    }
    let far = |n: &(usize, &u64)| n.1.abs_diff(value);
    notches
        .iter()
        .enumerate()
        .min_by_key(far)
        .map_or(0, |n| n.0)
}

/// The three choices of a list of languages, one of them changed. What comes after them stays.
fn chosen_again(now: &[String], slot: usize, code: Option<&str>) -> Vec<String> {
    let mut all = now.to_vec();
    let Some(code) = code else {
        if slot < all.len() {
            all.remove(slot);
        }
        return all;
    };
    let slot = slot.min(all.len());
    match all.get_mut(slot) {
        Some(one) => code.clone_into(one),
        None => all.push(code.to_owned()),
    }
    // Chosen before somewhere else: only here now.
    let mut n = 0;
    all.retain(|one| {
        let kept = one != code || n == slot;
        n += 1;
        kept
    });
    all
}

/// A name, under it an explanation, and at the right the control.
fn line(
    name: impl Into<SharedString>,
    about: impl Into<SharedString>,
    control: impl IntoElement,
) -> Div {
    let about: SharedString = about.into();
    div()
        .min_h(pt(58.))
        .px(pt(22.))
        .py(pt(11.))
        .flex()
        .items_center()
        .justify_between()
        .gap(pt(20.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(pt(15.5))
                        .child(name.into()),
                )
                .when(!about.is_empty(), |words| {
                    words.child(ui::faint(about).text_size(pt(13.5)))
                }),
        )
        .child(div().flex_none().child(control))
}

/// Lines on one rounded surface, a thin line between two of them.
fn surface(lines: Vec<AnyElement>) -> Div {
    div()
        .rounded(pt(22.))
        .bg(theme::fill())
        .children(lines.into_iter().enumerate().map(|(n, one)| {
            div()
                .relative()
                .when(n > 0, |place| {
                    place.child(
                        div()
                            .absolute()
                            .top_0()
                            .left(pt(22.))
                            .right(pt(18.))
                            .h(px(1.))
                            .bg(theme::line()),
                    )
                })
                .child(one)
        }))
}

/// A part with its name.
fn part(name: impl Into<SharedString>, content: impl IntoElement, cx: &App) -> Div {
    let name: SharedString = name.into();
    div()
        .flex_none()
        .pb(pt(34.))
        .when(!name.is_empty(), |part| {
            part.child(
                ui::subheading(name, cx)
                    .text_size(pt(17.))
                    .pl(pt(4.))
                    .pb(pt(12.)),
            )
        })
        .child(content)
}

/// Opens something outside KK. A script that drives a hidden window opens nothing.
pub fn outside(open: impl FnOnce(&mut App), cx: &mut App) {
    if cfg!(feature = "driver") {
        crate::mark("opened outside");
    } else {
        open(cx);
    }
}

pub struct Settings {
    section: Section,
    find: Entity<InputState>,
    /// The values of the backend. A change shows at once, before the backend answers.
    backend: Loaded<BTreeMap<&'static str, Value>>,
    /// For the pictures of the previews.
    home: Loaded<Arc<HomePage>>,
    scroll: Entity<Scroll>,
    list: Entity<Scroll>,
    /// The button that waits for its "Yes".
    armed: Option<SharedString>,
    look: look::Look,
    rows: rows::Rows,
    addons: addons::Addons,
    services: services::Services,
    sport: sport::Given,
    computer: computer::Computer,
    asking: [Task<()>; 2],
    _watching: Vec<Subscription>,
}

impl Settings {
    pub fn new(section: Section, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find a setting"));
        let mut watching = vec![
            on_change(cx, Self::changed),
            cx.subscribe(&find, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.scroll.update(cx, |scroll, _| scroll.reset());
                    cx.notify();
                }
            }),
            cx.observe_global::<Prefs>(|this, cx| {
                this.looked(cx);
                cx.notify();
            }),
        ];
        let look = look::Look::new(window, cx, &mut watching);
        let mut page = Self {
            section,
            find,
            backend: Loaded::Waiting,
            home: Loaded::Waiting,
            scroll: cx.new(|_| Scroll::default()),
            list: cx.new(|_| Scroll::default()),
            armed: None,
            look,
            rows: rows::Rows::default(),
            addons: addons::Addons::new(window, cx, &mut watching),
            services: services::Services::new(window, cx, &mut watching),
            sport: sport::Given::default(),
            computer: computer::Computer::new(window, cx),
            asking: [Task::ready(()), Task::ready(())],
            _watching: watching,
        };
        page.load_settings(cx);
        page.load_home(cx);
        page.load_rows(cx);
        page.load_addons(cx);
        page.load_accounts(cx);
        page.load_given(cx);
        page.measure(cx);
        page
    }

    fn changed(&mut self, event: &Event, cx: &mut Context<Self>) {
        if matches!(event, Event::SettingsChanged | Event::Resync) {
            self.load_settings(cx);
        }
        if matches!(event, Event::AddonsChanged | Event::Resync) {
            self.load_addons(cx);
        }
        if matches!(event, Event::AccountsChanged | Event::Resync) {
            self.load_accounts(cx);
        }
        if matches!(
            event,
            Event::AddonsChanged | Event::SportChanged | Event::Resync
        ) {
            self.load_given(cx);
        }
        if matches!(
            event,
            Event::AddonsChanged | Event::AccountsChanged | Event::Resync
        ) {
            self.load_rows(cx);
        }
    }

    fn load_settings(&mut self, cx: &mut Context<Self>) {
        self.asking[0] = ask(
            cx,
            |core| async move { core.settings().await },
            |this, settings, _| {
                this.backend.settle(settings.map(|settings| {
                    backend_settings()
                        .filter_map(|s| Some((s.id, settings.get(s.id)?.clone())))
                        .collect()
                }));
            },
        );
    }

    fn load_home(&mut self, cx: &mut Context<Self>) {
        self.asking[1] = ask(
            cx,
            |core| async move { core.home().await },
            |this, home, _| this.home.settle(home),
        );
    }

    fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        self.armed = None;
        self.addons.open = None;
        self.services.open = None;
        self.scroll.update(cx, |scroll, _| scroll.reset());
        // The bar at the top then opens the other section.
        shell::now(Route::Settings(section), cx);
        cx.notify();
    }

    fn value(&self, id: &str, cx: &App) -> Option<Value> {
        let own = prefs(cx).get(id);
        own.or_else(|| self.backend.ready()?.get(id)).cloned()
    }

    fn write(page: &WeakEntity<Self>, id: &'static str, value: Value, cx: &mut App) {
        if prefs(cx).get(id).is_some() {
            return prefs::set(cx, id, Some(value));
        }
        let _ = page.update(cx, |this, cx| this.change([(id, value)].into(), cx));
    }

    fn change(&mut self, mut new: BTreeMap<&'static str, Value>, cx: &mut Context<Self>) {
        let Loaded::Ready(values) = &mut self.backend else {
            return;
        };
        new.retain(|id, value| values.insert(id, value.clone()).as_ref() != Some(value));
        if new.is_empty() {
            return;
        }
        cx.notify();
        let new = new.into_iter().map(|(id, value)| (id.to_owned(), value));
        let new = new.collect();
        tell(cx, |core| async move { core.change_settings(&new).await });
    }

    /// The control of a setting, by its kind.
    fn control(&self, setting: &Setting, value: &Value, cx: &mut Context<Self>) -> AnyElement {
        let (id, name) = (setting.id, text(setting.id).0);
        let page = cx.weak_entity();
        match setting.kind {
            Kind::Toggle => Switch::new(id, name, value == &Value::Bool(true), move |on, _, cx| {
                Self::write(&page, id, json!(on), cx);
            })
            .into_any_element(),
            Kind::Choice { options } if id == prefs::FONT => {
                self.fonts(options, value.as_str().unwrap_or_default(), cx)
            }
            Kind::Choice { options } => {
                let chosen = options.iter().position(|o| value.as_str() == Some(*o));
                let names: Vec<_> = options.iter().map(|o| word(o)).collect();
                let picked = move |n: usize, _: &mut Window, cx: &mut App| {
                    Self::write(&page, id, json!(options[n]), cx);
                };
                let letters: usize = names.iter().map(|name| name.len()).sum();
                if options.len() <= 4 && letters <= 34 {
                    Choices::new(id, names, chosen, picked)
                        .groove()
                        .small()
                        .into_any_element()
                } else {
                    let lines = names.into_iter().map(Line::from).collect();
                    ui::select(id, name, lines, chosen, cx, picked).into_any_element()
                }
            }
            Kind::Number { min, max, unit, .. } => {
                let notches = notches(id, min, max, unit);
                let now = value.as_u64().unwrap_or_default();
                let count = notches.len();
                let at = nearest(&notches, now) as f32 / (count.max(2) - 1) as f32;
                let slider = Slider::new(id, name, at, move |share, _, cx| {
                    let n = (share * (count - 1) as f32).round() as usize;
                    Self::write(&page, id, json!(notches[n.min(count - 1)]), cx);
                })
                .steps(count);
                div()
                    .flex()
                    .items_center()
                    .gap(pt(14.))
                    .child(div().w(pt(220.)).child(slider))
                    .child(
                        div()
                            .w(pt(66.))
                            .text_right()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(pt(14.5))
                            .child(shown(id, now, unit)),
                    )
                    .into_any_element()
            }
            Kind::Language => {
                let codes = &LANGUAGES[..LANGUAGES.len() - 1];
                let chosen = codes.iter().position(|c| value.as_str() == Some(*c));
                let lines = codes.iter().map(|code| language(code)).collect();
                ui::select(id, name, lines, chosen, cx, move |n, _, cx| {
                    Self::write(&page, id, json!(codes[n]), cx);
                })
                .into_any_element()
            }
            Kind::Languages { max } => self.languages(id, name, max, value, cx),
            // The sports, which have their own block.
            Kind::Several { .. } => div().into_any_element(),
        }
    }

    /// Three lists: the first choice, the second, the third.
    fn languages(
        &self,
        id: &'static str,
        name: &'static str,
        max: usize,
        value: &Value,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now: Vec<String> = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|code| code.as_str().map(str::to_owned))
            .collect();
        let voices = id == settings::AUDIO || id == settings::ANIME_AUDIO;
        let codes: Vec<&'static str> = LANGUAGES
            .into_iter()
            .filter(|code| voices || *code != settings::ORIGINAL)
            .collect();
        let slots = ["First choice", "Second choice", "Third choice"];
        div()
            .flex()
            .flex_col()
            .gap(pt(8.))
            .children((0..max.min(slots.len()).min(now.len() + 1)).map(|slot| {
                let mut lines: Vec<Line> = codes.iter().map(|code| language(code)).collect();
                // The first choice is always there.
                if slot > 0 {
                    lines.push("None".into());
                }
                let chosen = match now.get(slot) {
                    Some(code) => codes.iter().position(|c| c == code),
                    None => Some(codes.len()),
                };
                let (page, now, codes) = (cx.weak_entity(), now.clone(), codes.clone());
                let select = ui::select(
                    (ElementId::from(id), slot.to_string()),
                    format!("{name}, {}", slots[slot].to_lowercase()),
                    lines,
                    chosen,
                    cx,
                    move |n, _, cx| {
                        let next = chosen_again(&now, slot, codes.get(n).copied());
                        Self::write(&page, id, json!(next), cx);
                    },
                );
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(pt(12.))
                    .child(ui::faint(slots[slot]).text_size(pt(13.5)))
                    .child(select)
            }))
            .into_any_element()
    }

    /// Each font is written in itself.
    fn fonts(
        &self,
        options: &'static [&'static str],
        now: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .gap(pt(6.))
            .children(options.iter().map(|option| {
                let family = match *option {
                    "Inter" => "KK Inter",
                    "Archivo" => "KK Archivo",
                    other => other,
                };
                let page = cx.weak_entity();
                let on = now == *option;
                ui::bare(*option, *option, cx)
                    .h(pt(38.))
                    .px(pt(16.))
                    .rounded_full()
                    .text_size(pt(15.))
                    .font_family(family)
                    .map(|pill| match on {
                        true => pill.bg(theme::ink()).text_color(theme::night()),
                        false => pill
                            .bg(theme::fill_more())
                            .hover(|style| style.bg(white().opacity(0.24))),
                    })
                    .child(*option)
                    .aria_selected(on)
                    .on_click(move |_, _, cx| Self::write(&page, prefs::FONT, json!(option), cx))
            }))
            .into_any_element()
    }

    /// One line, or block, of the layout.
    fn entry(
        &self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Some(setting) = setting_of(id) else {
            return Some(match id {
                "themes" => self.themes(window, cx).into_any_element(),
                "color" => self.color(cx).into_any_element(),
                "rows" => self.home_rows(window, cx),
                "sports" => return self.sports("", cx),
                "teams" => line(
                    text(id).0,
                    text(id).1,
                    ui::small("teams", "Choose", cx)
                        .on_click(|_, window, cx| shell::go(Route::Teams, window, cx)),
                )
                .into_any_element(),
                _ => self.computer_line(id, cx),
            });
        };
        let (name, about) = text(id);
        let value = self.value(id, cx)?;
        let control = self.control(&setting, &value, cx);
        Some(line(name, about, control).into_any_element())
    }

    /// The groups of a section that have what is wanted. Everything when nothing is wanted.
    fn groups(
        &self,
        section: Section,
        wanted: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, AnyElement)> {
        let of_section = name_of(section).to_lowercase();
        LAYOUT
            .iter()
            .filter(|(s, _, _)| *s == section)
            .filter_map(|(_, group, ids)| {
                let ids: Vec<&'static str> = ids
                    .iter()
                    .copied()
                    .filter(|id| {
                        wanted.is_empty()
                            || of_section.contains(wanted)
                            || group.to_lowercase().contains(wanted)
                            || found_in(id, wanted)
                    })
                    .collect();
                if ids.is_empty() {
                    return None;
                }
                // These draw their own surface.
                let bare = matches!(ids[..], ["themes"] | ["rows"] | ["sports"]);
                let mut lines: Vec<AnyElement> = ids
                    .into_iter()
                    .filter_map(|id| self.entry(id, window, cx))
                    .collect();
                if bare {
                    return lines.pop().map(|block| (*group, block));
                }
                Some((*group, surface(lines).into_any_element()))
            })
            .collect()
    }

    fn results(
        &self,
        wanted: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut found: Vec<AnyElement> = Vec::new();
        for (_, sections) in GROUPS {
            for (section, name, _) in sections {
                let groups = self.groups(*section, wanted, window, cx);
                if groups.is_empty() {
                    continue;
                }
                found.push(ui::subheading(*name, cx).pb(pt(14.)).into_any_element());
                found.extend(
                    groups
                        .into_iter()
                        .map(|(group, content)| part(group, content, cx).into_any_element()),
                );
            }
        }
        found.extend(self.found_services(wanted, cx));
        found.extend(self.found_addons(wanted, window, cx));
        if found.is_empty() {
            let none = format!("No setting called “{}”.", self.find.read(cx).value().trim());
            found.push(ui::faint(none).line_clamp(2).into_any_element());
        }
        found
    }

    /// A button that asks once: it becomes its question with "Yes" and "No".
    fn confirm(
        &self,
        key: impl Into<SharedString>,
        first: &'static str,
        question: &'static str,
        yes: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let key: SharedString = key.into();
        let armed = self.armed.as_ref().is_some_and(|armed| *armed == key);
        let row = div().flex().items_center().gap(pt(8.));
        if !armed {
            let name = format!("{first}: {key}");
            return row.child(ui::small(key.clone(), first, cx).aria_label(name).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.armed = Some(key.clone());
                    cx.notify();
                }),
            ));
        }
        row.child(ui::faint(question).font_weight(FontWeight::SEMIBOLD))
            .child(
                ui::small("yes", "Yes", cx).on_click(cx.listener(move |this, _, window, cx| {
                    this.armed = None;
                    yes(this, window, cx);
                    cx.notify();
                })),
            )
            .child(
                ui::small("no", "No", cx).on_click(cx.listener(|this, _, _, cx| {
                    this.armed = None;
                    cx.notify();
                })),
            )
    }

    /// The name of the section, then what it holds.
    fn section(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let section = self.section;
        match section {
            Section::Addons => return self.addons_page(window, cx),
            Section::Debrid => return self.debrid_page(cx),
            _ => {}
        }
        let looks = matches!(section, Section::Look | Section::Home);
        let mut content = vec![
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb(pt(24.))
                .child(ui::heading(name_of(section), cx).text_size(pt(30.)))
                .when(looks && !self.look.undo.is_empty(), |top| {
                    top.child(
                        ui::small("undo", "Undo", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                    )
                })
                .into_any_element(),
        ];
        if looks {
            content.push(
                div()
                    .pb(pt(34.))
                    .child(self.preview(window, cx))
                    .into_any_element(),
            );
        }
        if section == Section::Subtitles {
            content.push(
                div()
                    .pb(pt(34.))
                    .child(self.subtitle_preview(window, cx))
                    .into_any_element(),
            );
        }
        if let Loaded::Failed(error) = &self.backend {
            let page = cx.weak_entity();
            let again = move |_: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |this, cx| this.load_settings(cx));
            };
            content.push(ui::failed(error, again, cx));
        }
        let groups = self.groups(section, "", window, cx);
        content.extend(
            groups
                .into_iter()
                .map(|(group, block)| part(group, block, cx).into_any_element()),
        );
        match section {
            Section::Shortcuts => content.extend(computer::shortcuts(cx)),
            Section::About => content.push(self.about(cx).into_any_element()),
            Section::App => content.extend(self.done()),
            _ => {}
        }
        if looks {
            content.push(
                div()
                    .flex()
                    .child(
                        ui::small("usual-look", "Back to the usual look", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.usual_look(cx))),
                    )
                    .into_any_element(),
            );
        }
        content
    }

    /// The sections, one under the other.
    fn menu(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let searching = !self.find.read(cx).value().trim().is_empty();
        GROUPS
            .iter()
            .map(|(group, sections)| {
                let lines = sections.iter().map(|(section, name, drawing)| {
                    let section = *section;
                    let on = !searching && section == self.section;
                    ui::bare(*name, *name, cx)
                        .w_full()
                        .h(pt(44.))
                        .px(pt(16.))
                        .gap(pt(13.))
                        .justify_start()
                        .rounded_full()
                        .text_size(pt(16.))
                        .aria_selected(on)
                        .map(|line| match on {
                            true => line.bg(theme::fill_more()),
                            false => line
                                .text_color(theme::dim())
                                .hover(|style| style.text_color(theme::ink())),
                        })
                        .child(icon(*drawing, pt(21.)).opacity(if on { 1. } else { 0.75 }))
                        .child(*name)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick(section, window, cx);
                        }))
                });
                let lines: Vec<_> = lines.collect();
                div()
                    .pb(pt(18.))
                    .child(
                        div()
                            .pl(pt(16.))
                            .pb(pt(6.))
                            .text_size(pt(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::low())
                            .child(*group),
                    )
                    .children(lines)
            })
            .collect()
    }

    /// From the list: the search is over.
    fn pick(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.find
            .update(cx, |find, cx| find.set_value("", window, cx));
        self.show(section, cx);
    }

    fn select_section(&self, cx: &mut Context<Self>) -> ui::Menu {
        let all: Vec<_> = GROUPS.iter().flat_map(|(_, s)| s.iter()).collect();
        let lines = all
            .iter()
            .map(|(_, name, icon)| Line {
                name: (*name).into(),
                icon: Some(*icon),
                ..Line::default()
            })
            .collect();
        let chosen = all.iter().position(|(s, _, _)| *s == self.section);
        let sections: Vec<Section> = all.iter().map(|(s, _, _)| *s).collect();
        let page = cx.weak_entity();
        ui::select(
            "section",
            "Section",
            lines,
            chosen,
            cx,
            move |n, window, cx| {
                let _ = page.update(cx, |this, cx| this.pick(sections[n], window, cx));
            },
        )
    }
}

fn name_of(section: Section) -> &'static str {
    GROUPS
        .iter()
        .flat_map(|(_, sections)| sections.iter())
        .find(|(s, _, _)| *s == section)
        .map_or("", |(_, name, _)| name)
}

fn language(code: &str) -> Line {
    Line {
        name: words::language(code).into(),
        flag: Some(code.to_owned().into()),
        ..Line::default()
    }
}

/// Whether the name, the explanation or an option of a line has what is wanted, in small letters.
fn found_in(id: &str, wanted: &str) -> bool {
    let (name, about) = text(id);
    let mut all = format!("{name} {about}");
    match setting_of(id).map(|setting| setting.kind) {
        Some(Kind::Choice { options }) => {
            for option in options {
                all.push(' ');
                all.push_str(word(option));
            }
        }
        Some(Kind::Language | Kind::Languages { .. }) => all.push_str(" language"),
        _ => {}
    }
    if id == "color" {
        all.push_str(" colour accent hue");
    }
    all.to_lowercase().contains(wanted)
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::follow(None, cx);
        self.sync_color(window, cx);
        let width = window.viewport_size().width / pts(1., window);
        let narrow = width < 1000.;
        let wanted = self.find.read(cx).value().trim().to_lowercase();
        let content = match wanted.is_empty() {
            true => self.section(window, cx),
            false => self.results(&wanted, window, cx),
        };
        let search = ui::field(&self.find, "find-setting", true);
        let right = ui::scrolling("settings", &self.scroll, window, cx)
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .left(pt(if narrow { 0. } else { EDGE + 272. + 8. }))
            .pt(pt(TOP))
            .pb(pt(72.))
            .px(pt(if narrow { EDGE } else { 24. }))
            .flex()
            .flex_col()
            .when(narrow, |right| {
                right.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(pt(10.))
                        .pb(pt(24.))
                        .child(self.select_section(cx))
                        .child(search),
                )
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(pt(820.))
                    .children(content),
            );
        let left = (!narrow).then(|| {
            ui::scrolling("settings-list", &self.list, window, cx)
                .absolute()
                .top(pt(TOP))
                .bottom_0()
                .left(pt(EDGE))
                .w(pt(272.))
                .pb(pt(24.))
                .child(
                    div()
                        .pb(pt(20.))
                        .child(ui::field(&self.find, "find-setting", true)),
                )
                .children(self.menu(cx))
        });
        let (keys, gestures) = (cx.weak_entity(), self.gestures(cx));
        div()
            .size_full()
            .relative()
            .capture_key_down(move |_, _, cx| {
                let _ = keys.update(cx, |this, _| this.look.gesture += 1);
            })
            .child(gestures)
            .children(left)
            .child(right)
            .child(ui::top_edge(self.scroll.read(cx).offset(), window, cx))
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use film_core::user::settings::{Kind, Unit};

    use super::*;

    #[test]
    fn every_setting_has_one_place_and_its_words() {
        for setting in backend_settings().chain(prefs::schema()) {
            let places = LAYOUT
                .iter()
                .flat_map(|(_, _, ids)| ids.iter())
                .filter(|id| **id == setting.id)
                .count();
            // The colour and the sports have their own blocks, under "color" and "sports".
            let own = [prefs::ACCENT, settings::SPORT_ON, settings::SPORT_OFF];
            let wanted = usize::from(!own.contains(&setting.id));
            assert_eq!(places, wanted, "{}", setting.id);
            assert!(
                wanted == 0 || !text(setting.id).0.is_empty(),
                "{}",
                setting.id
            );
            if let Kind::Choice { options } = setting.kind {
                for option in options {
                    assert!(!word(option).is_empty(), "{option}");
                }
            }
        }
        for (_, _, ids) in LAYOUT {
            for id in *ids {
                assert!(!text(id).0.is_empty(), "{id}");
            }
        }
    }

    #[test]
    fn sliders_stop_on_round_values() {
        let gigabytes = notches(settings::MAX_MOVIE, 0, 200, Unit::Gigabytes);
        assert_eq!(gigabytes.last(), Some(&0));
        assert_eq!(gigabytes[nearest(&gigabytes, 22)], 20);
        assert_eq!(nearest(&gigabytes, 0), gigabytes.len() - 1);
        assert_eq!(notches(prefs::CORNERS, 0, 32, Unit::Count)[1], 2);
        assert_eq!(shown(prefs::VOLUME, 100, Unit::Count), "100 %");
        assert_eq!(shown(settings::MAX_MOVIE, 0, Unit::Gigabytes), "No limit");
    }

    #[test]
    fn a_language_is_never_twice_in_the_list() {
        let now = ["en".to_owned(), "fr".to_owned()];
        assert_eq!(chosen_again(&now, 1, Some("es")), ["en", "es"]);
        assert_eq!(chosen_again(&now, 2, Some("es")), ["en", "fr", "es"]);
        assert_eq!(chosen_again(&now, 1, None), ["en"]);
        assert_eq!(chosen_again(&now, 1, Some("en")), ["en"]);
        assert_eq!(chosen_again(&now, 0, Some("fr")), ["fr"]);
    }
}
