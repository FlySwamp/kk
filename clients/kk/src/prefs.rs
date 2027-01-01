//! The settings of the interface itself: the player and the look. Described like those of the
//! backend, so that one menu shows both, and kept in its free place for interfaces.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use film_core::Core;
use film_core::user::settings::{Group, Kind, Setting, Unit};
use gpui_kit::*;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::engine::{engine, tell};

pub const CLIENT: &str = "kk";
const KEY: &str = "prefs";

pub const HOME_ROWS: &str = "look.home_rows";
/// A colour, as a number: `0x0a84ff`.
pub const ACCENT: &str = "look.accent";
pub const ACCENT_AUTO: &str = "look.accent_from_picture";
pub const PAGE_COLOR: &str = "look.page_color";
pub const GLASS: &str = "look.glass_tint";
pub const HERO_HEIGHT: &str = "look.hero_height";
pub const HERO_ALIGN: &str = "look.hero_align";
pub const HERO_LOGO: &str = "look.hero_logo";
pub const HERO_SUMMARY: &str = "look.hero_summary";
pub const HERO_STRIP: &str = "look.hero_strip";
pub const SHAPE: &str = "look.poster_shape";
pub const POSTER_WIDTH: &str = "look.poster_size";
pub const CORNERS: &str = "look.corners";
pub const SPACE: &str = "look.space";
// Not `look.names`: every PC kept it as off, from when it was the default.
pub const NAMES: &str = "look.titles_shown";
pub const HOVER: &str = "look.hover";
pub const PROGRESS: &str = "look.progress";
pub const FONT: &str = "look.font";
pub const TEXT_SIZE: &str = "look.text_scale";
pub const TITLES: &str = "look.title_weight";
pub const SPEED: &str = "look.speed";
pub const BOUNCE: &str = "look.bounce";
pub const HIDE_SCORES: &str = "sport.hide_scores";
// Not `look.hide_unseen`: every PC kept it as off, from when it was the default.
pub const HIDE_UNSEEN: &str = "look.no_spoilers";
pub const FILE_NAMES: &str = "look.file_names";
pub const JUMP: &str = "player.jump";
pub const PICTURE: &str = "player.picture_size";
pub const FILM_LIGHT: &str = "player.film_light";
pub const TIME_LEFT: &str = "player.time_left";
pub const PAUSE_INFO: &str = "player.pause_info";
pub const HOLD_SPEED: &str = "player.hold_speed";
pub const VOLUME: &str = "player.volume";
pub const NIGHT: &str = "player.night_mode";
pub const SPEAKERS: &str = "player.speakers";
pub const AMPLIFIER: &str = "player.amplifier";
pub const GRAPHICS_CARD: &str = "player.graphics_card";
pub const SCREEN_HDR: &str = "player.screen_hdr";
pub const SHARPEN: &str = "player.sharpen";
pub const TRUE_HDR: &str = "player.make_hdr";
pub const SMOOTH: &str = "player.smooth_motion";
pub const COLOR_BANDS: &str = "player.remove_bands";
pub const AHEAD: &str = "player.load_ahead";
pub const SUB_SIZE: &str = "subtitles.size";
pub const SUB_COLOR: &str = "subtitles.color";
pub const SUB_BACKGROUND: &str = "subtitles.background";
pub const SUB_HEIGHT: &str = "subtitles.height";
pub const SUB_FONT: &str = "subtitles.font";
pub const SUB_STYLE: &str = "subtitles.keep_style";

/// `Unit::Count` also stands for percents and pixels.
pub fn schema() -> Vec<Setting> {
    use Group::{Home, Playback, Subtitles};
    use Unit::{Count, Seconds};
    let choice = |options| Kind::Choice { options };
    let number = |min, max, unit| Kind::Number {
        min,
        max,
        unit,
        zero_is_off: false,
    };
    [
        (Home, HOME_ROWS, number(1, 60, Count), json!(14)),
        (
            Home,
            ACCENT,
            number(0, 0xff_ff_ff, Count),
            json!(0x0a_84_ff),
        ),
        (Home, ACCENT_AUTO, Kind::Toggle, json!(false)),
        (Home, PAGE_COLOR, number(0, 100, Count), json!(70)),
        (Home, GLASS, number(0, 100, Count), json!(20)),
        (
            Home,
            HERO_HEIGHT,
            choice(&["small", "normal", "full"]),
            json!("normal"),
        ),
        (Home, HERO_ALIGN, choice(&["left", "center"]), json!("left")),
        (Home, HERO_LOGO, Kind::Toggle, json!(true)),
        (Home, HERO_SUMMARY, Kind::Toggle, json!(true)),
        (Home, HERO_STRIP, Kind::Toggle, json!(true)),
        (
            Home,
            SHAPE,
            choice(&["tall", "wide", "square"]),
            json!("tall"),
        ),
        (Home, POSTER_WIDTH, number(120, 260, Count), json!(176)),
        (Home, CORNERS, number(0, 32, Count), json!(14)),
        (Home, SPACE, number(4, 36, Count), json!(16)),
        (Home, NAMES, Kind::Toggle, json!(true)),
        (
            Home,
            HOVER,
            choice(&["grow", "lift", "light", "none"]),
            json!("grow"),
        ),
        (Home, PROGRESS, choice(&["short", "full"]), json!("short")),
        (
            Home,
            FONT,
            choice(&["Inter", "Archivo", "Segoe UI", "Georgia"]),
            json!("Inter"),
        ),
        (Home, TEXT_SIZE, number(85, 125, Count), json!(100)),
        (Home, TITLES, number(500, 900, Count), json!(700)),
        (Home, SPEED, number(40, 200, Count), json!(100)),
        (Home, BOUNCE, number(0, 60, Count), json!(0)),
        (Home, HIDE_SCORES, Kind::Toggle, json!(false)),
        (Home, HIDE_UNSEEN, Kind::Toggle, json!(true)),
        (Playback, JUMP, number(5, 60, Seconds), json!(10)),
        (
            Playback,
            PICTURE,
            choice(&["fit", "fill", "zoom", "stretch"]),
            json!("fit"),
        ),
        (Playback, FILM_LIGHT, Kind::Toggle, json!(false)),
        (Playback, TIME_LEFT, Kind::Toggle, json!(true)),
        (Playback, PAUSE_INFO, Kind::Toggle, json!(true)),
        (Playback, FILE_NAMES, Kind::Toggle, json!(false)),
        (
            Playback,
            HOLD_SPEED,
            choice(&["off", "1.5", "2", "3"]),
            json!("2"),
        ),
        (Playback, VOLUME, number(0, 200, Count), json!(100)),
        (
            Playback,
            NIGHT,
            choice(&["off", "light", "strong"]),
            json!("off"),
        ),
        (
            Playback,
            SPEAKERS,
            choice(&["automatic", "stereo", "surround"]),
            json!("automatic"),
        ),
        (Playback, AMPLIFIER, Kind::Toggle, json!(false)),
        (Playback, GRAPHICS_CARD, Kind::Toggle, json!(true)),
        (Playback, SCREEN_HDR, Kind::Toggle, json!(false)),
        (Playback, SHARPEN, Kind::Toggle, json!(false)),
        (Playback, TRUE_HDR, Kind::Toggle, json!(false)),
        (Playback, SMOOTH, Kind::Toggle, json!(false)),
        (Playback, COLOR_BANDS, Kind::Toggle, json!(true)),
        (
            Playback,
            AHEAD,
            choice(&["normal", "large", "maximum"]),
            json!("normal"),
        ),
        (Subtitles, SUB_SIZE, number(50, 200, Count), json!(100)),
        (
            Subtitles,
            SUB_COLOR,
            choice(&["white", "yellow", "blue", "green"]),
            json!("white"),
        ),
        (
            Subtitles,
            SUB_BACKGROUND,
            choice(&["shadow", "box", "none"]),
            json!("shadow"),
        ),
        (Subtitles, SUB_HEIGHT, number(0, 40, Count), json!(6)),
        (
            Subtitles,
            SUB_FONT,
            choice(&["Arial", "Segoe UI", "Georgia", "Verdana"]),
            json!("Arial"),
        ),
        (Subtitles, SUB_STYLE, Kind::Toggle, json!(true)),
    ]
    .into_iter()
    .map(|(group, id, kind, default)| Setting {
        id,
        group,
        kind,
        default,
    })
    .collect()
}

pub struct Prefs(BTreeMap<&'static str, Value>);
impl Global for Prefs {}

impl Prefs {
    /// A value kept by another version, or damaged, is left out.
    fn read(kept: &Value) -> Self {
        Self(
            schema()
                .into_iter()
                .map(|setting| {
                    let value = kept.get(setting.id).filter(|v| fits(setting.kind, v));
                    (setting.id, value.cloned().unwrap_or(setting.default))
                })
                .collect(),
        )
    }

    pub fn get(&self, id: &str) -> Option<&Value> {
        self.0.get(id)
    }

    pub fn on(&self, id: &str) -> bool {
        self.get(id) == Some(&Value::Bool(true))
    }

    pub fn word(&self, id: &str) -> &str {
        self.get(id).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn number(&self, id: &str) -> u32 {
        let number = self.get(id).and_then(Value::as_u64).unwrap_or_default();
        u32::try_from(number).unwrap_or(u32::MAX)
    }

    /// Every value, to put them back later.
    pub fn all(&self) -> Value {
        json!(self.0)
    }
}

fn fits(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::Toggle => value.is_boolean(),
        Kind::Choice { options } => value.as_str().is_some_and(|word| options.contains(&word)),
        Kind::Number { min, max, .. } => value
            .as_u64()
            .is_some_and(|n| (u64::from(min)..=u64::from(max)).contains(&n)),
        Kind::Several { .. } | Kind::Languages { .. } | Kind::Language => false,
    }
}

pub fn init(cx: &mut App) {
    let engine = engine(cx);
    let core = engine.core.clone();
    // Reading one line of the database, before the first picture: nothing jumps on screen.
    let kept = engine.wait(async move { kept(&core).await });
    cx.set_global(Prefs::read(&kept));
}

pub fn prefs(cx: &App) -> &Prefs {
    cx.global::<Prefs>()
}

/// Several values at once: a theme, or what was undone. What is not named keeps its value, `null`
/// gives back the default one.
pub fn set_all(cx: &mut App, values: &Value) {
    let named = schema()
        .into_iter()
        .filter_map(|setting| Some((values.get(setting.id)?.clone(), setting)));
    let named: Vec<_> = named
        .map(|(value, setting)| {
            let value = Some(value).filter(|v| fits(setting.kind, v));
            (setting.id, value.unwrap_or(setting.default))
        })
        .collect();
    let same = |(id, value): &(&str, Value)| prefs(cx).get(id) == Some(value);
    if named.iter().all(same) {
        return;
    }
    cx.global_mut::<Prefs>().0.extend(named);
    write(cx);
}

/// How many times they were written. An older one that comes last writes nothing.
static WRITTEN: AtomicU64 = AtomicU64::new(0);

fn write(cx: &mut App) {
    static TURN: Mutex<()> = Mutex::const_new(());
    let all = prefs(cx).all();
    let number = WRITTEN.fetch_add(1, Ordering::SeqCst) + 1;
    tell(cx, move |core| async move {
        let _turn = TURN.lock().await;
        match WRITTEN.load(Ordering::SeqCst) == number {
            true => core.set_client_state(CLIENT, KEY, &all).await,
            false => Ok(()),
        }
    });
}

/// Those of a backup, already in the database, take the place of the others.
pub fn put(cx: &mut App, kept: &Value) {
    WRITTEN.fetch_add(1, Ordering::SeqCst);
    cx.set_global(Prefs::read(kept));
}

pub async fn kept(core: &Core) -> Value {
    core.client_state(CLIENT, KEY).await.unwrap_or_default()
}

/// `None` gives back the default value. Views that called `observe_global::<Prefs>` are drawn again.
pub fn set(cx: &mut App, id: &str, value: Option<Value>) {
    set_all(cx, &json!({ id: value }));
}

#[cfg(test)]
mod tests {
    // The interface library has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn what_is_wrong_goes_back_to_the_default() {
        let kept =
            json!({ HOME_ROWS: 12, JUMP: 9000, PICTURE: "round", "gone": 1, ACCENT: 0xff_00_00 });
        assert_eq!(Prefs::read(&kept).number(ACCENT), 0xff_00_00);
        let prefs = Prefs::read(&kept);
        assert_eq!(prefs.number(HOME_ROWS), 12);
        assert_eq!(prefs.number(JUMP), 10);
        assert_eq!(prefs.word(PICTURE), "fit");
        assert_eq!(prefs.get("gone"), None);
        for setting in schema() {
            assert!(fits(setting.kind, &setting.default), "{}", setting.id);
        }
    }
}
