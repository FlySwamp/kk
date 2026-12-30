//! Settings that describe themselves: an interface can build its menu from the list. Only what
//! changes the work of the backend is here; the looks belong to the interface, in `client-state`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use crate::error::{Error, Result};
use crate::events::Event;
use crate::sport::CHOICES;
use crate::storage::memory::FOR_EVER;
use crate::{Core, now_ms};

pub const RESUME: &str = "playback.resume";
pub const STILL_WATCHING: &str = "playback.still_watching_after";
pub const AUDIO: &str = "playback.audio_languages";
pub const ANIME_AUDIO: &str = "playback.anime_audio_languages";
pub const SKIP_RECAP: &str = "playback.skip_recap";
pub const SKIP_INTRO: &str = "playback.skip_intro";
pub const SKIP_CREDITS: &str = "playback.skip_credits";
pub const AUTOPLAY: &str = "playback.next_episode";
pub const NEXT_SHOWN: &str = "playback.next_episode_shown";
pub const COUNTDOWN: &str = "playback.next_episode_countdown";
pub const SAME_VERSION: &str = "playback.same_version";
pub const PREPARE: &str = "playback.prepare_next";
pub const MAX_HEIGHT: &str = "playback.max_height";
pub const HDR: &str = "playback.hdr";
pub const MAX_MOVIE: &str = "playback.max_movie_size";
pub const MAX_EPISODE: &str = "playback.max_episode_size";
pub const PICK_FIRST: &str = "playback.pick_first";
pub const READY_FIRST: &str = "playback.ready_first";
/// Torrents play without a debrid account, from the people who share them. They see our address.
pub const TORRENTS: &str = "playback.torrents_without_debrid";
/// Gives to the others the parts already received, while watching.
pub const GIVE_BACK: &str = "playback.torrents_give_back";
/// How much of the videos already received stays on the disk, to be watched again at once.
pub const KEEP_VIDEOS: &str = "playback.keep_videos";
pub const HIDE_CINEMA: &str = "playback.hide_cinema_recordings";
pub const TRIES: &str = "playback.tries";
pub const GIVE_UP: &str = "playback.give_up_after";
pub const REMEMBER: &str = "playback.remember_source";
pub const SUBTITLES: &str = "subtitles.show";
pub const SUBTITLE_LANGUAGES: &str = "subtitles.languages";
/// Moves the subtitles of the addons to the time of the video.
pub const FIX_TIMING: &str = "subtitles.fix_timing";
pub const HIDE_SOUNDS: &str = "subtitles.hide_sound_descriptions";
pub const ONLY_MY_SUBTITLES: &str = "subtitles.only_my_languages";
pub const CONTINUE_ORDER: &str = "home.continue_order";
pub const UNRELEASED: &str = "home.show_unreleased";
/// The sports and the leagues the user turned on, then off, from `sport::CHOICES`. What is in
/// neither is as usual.
pub const SPORT_ON: &str = "sport.on";
pub const SPORT_OFF: &str = "sport.off";
pub const TEXT_LANGUAGE: &str = "accounts.text_language";
pub const ANNOUNCE_EPISODES: &str = "advanced.announce_new_episodes";

/// The original language of a title, in a list of languages.
pub const ORIGINAL: &str = "original";
const MAX_LANGUAGES: usize = 5;

/// One setting, with all that is needed to show it. Its words belong to the interface.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Setting {
    /// Stable.
    pub id: &'static str,
    pub group: Group,
    #[serde(flatten)]
    pub kind: Kind,
    pub default: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Playback,
    Subtitles,
    Home,
    Sport,
    Accounts,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    /// `true` or `false`.
    Toggle,
    /// One of these words.
    Choice { options: &'static [&'static str] },
    /// Any of these words, or none.
    Several { options: &'static [&'static str] },
    /// A whole number.
    Number {
        min: u32,
        max: u32,
        unit: Unit,
        /// 0 means "no limit", or "never".
        zero_is_off: bool,
    },
    /// Languages, the preferred one first: `en`, `fr`, `fr-FR`, `fr-CA`..., or `original`.
    Languages { max: usize },
    /// One language, as `en` or `fr-FR`.
    Language,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Count,
    Seconds,
    Hours,
    /// 1 GB is 1,000,000,000 bytes.
    Gigabytes,
    /// Lines of the picture.
    Lines,
}

const SKIP: Kind = Kind::Choice {
    options: &["button", "automatic", "off"],
};
const LANGUAGES: Kind = Kind::Languages { max: MAX_LANGUAGES };

const fn choice(options: &'static [&'static str]) -> Kind {
    Kind::Choice { options }
}

const fn number(min: u32, max: u32, unit: Unit) -> Kind {
    Kind::Number {
        min,
        max,
        unit,
        zero_is_off: min == 0,
    }
}

/// Every setting, in the order of a menu.
pub fn schema() -> Vec<Setting> {
    use Group::{Accounts, Advanced, Home, Playback, Sport, Subtitles};
    use Unit::{Count, Gigabytes, Hours, Lines, Seconds};
    let resume = choice(&["always", "ask", "never"]);
    let pick_first = choice(&["language", "picture", "smallest"]);
    let next_shown = choice(&["credits", "one_minute", "two_minutes"]);
    let subtitles = choice(&["always", "foreign_parts", "off"]);
    let order = choice(&["last_watched", "new_episodes"]);
    let sports = Kind::Several { options: &CHOICES };
    let all = [
        (Playback, RESUME, resume, json!("always")),
        (Playback, AUDIO, LANGUAGES, json!(["en"])),
        (Playback, ANIME_AUDIO, LANGUAGES, json!([ORIGINAL])),
        (Playback, PICK_FIRST, pick_first, json!("picture")),
        (Playback, MAX_HEIGHT, number(0, 4320, Lines), json!(2160)),
        (Playback, HDR, Kind::Toggle, json!(true)),
        (Playback, MAX_MOVIE, number(0, 200, Gigabytes), json!(40)),
        (Playback, MAX_EPISODE, number(0, 100, Gigabytes), json!(15)),
        (Playback, READY_FIRST, Kind::Toggle, json!(true)),
        (Playback, HIDE_CINEMA, Kind::Toggle, json!(true)),
        (Playback, TORRENTS, Kind::Toggle, json!(true)),
        (Playback, GIVE_BACK, Kind::Toggle, json!(true)),
        (Playback, KEEP_VIDEOS, number(0, 500, Gigabytes), json!(20)),
        (Playback, TRIES, number(1, 6, Count), json!(5)),
        (Playback, GIVE_UP, number(5, 60, Seconds), json!(15)),
        (Playback, REMEMBER, number(0, 168, Hours), json!(24)),
        (Playback, SKIP_RECAP, SKIP, json!("button")),
        (Playback, SKIP_INTRO, SKIP, json!("button")),
        (Playback, SKIP_CREDITS, SKIP, json!("button")),
        (Playback, AUTOPLAY, Kind::Toggle, json!(true)),
        (Playback, NEXT_SHOWN, next_shown, json!("credits")),
        (Playback, COUNTDOWN, number(3, 60, Seconds), json!(10)),
        (Playback, SAME_VERSION, Kind::Toggle, json!(true)),
        (Playback, PREPARE, Kind::Toggle, json!(true)),
        (Playback, STILL_WATCHING, number(0, 20, Count), json!(4)),
        (Subtitles, SUBTITLES, subtitles, json!("always")),
        (
            Subtitles,
            SUBTITLE_LANGUAGES,
            LANGUAGES,
            json!(["fr", "en"]),
        ),
        (Subtitles, ONLY_MY_SUBTITLES, Kind::Toggle, json!(true)),
        (Subtitles, FIX_TIMING, Kind::Toggle, json!(true)),
        (Subtitles, HIDE_SOUNDS, Kind::Toggle, json!(true)),
        (Home, CONTINUE_ORDER, order, json!("last_watched")),
        (Home, UNRELEASED, Kind::Toggle, json!(false)),
        (Sport, SPORT_ON, sports, json!([])),
        (Sport, SPORT_OFF, sports, json!([])),
        (Accounts, TEXT_LANGUAGE, Kind::Language, json!("en")),
        (Advanced, ANNOUNCE_EPISODES, Kind::Toggle, json!(true)),
    ];
    all.into_iter()
        .map(|(group, id, kind, default)| Setting {
            id,
            group,
            kind,
            default,
        })
        .collect()
}

impl Kind {
    /// The value as it is kept, or what was expected.
    fn check(self, value: &Value) -> Result<Value, String> {
        match self {
            Self::Toggle => match value {
                Value::Bool(_) => Ok(value.clone()),
                _ => Err("true or false".to_owned()),
            },
            Self::Choice { options } => match value.as_str() {
                Some(word) if options.contains(&word) => Ok(value.clone()),
                _ => Err(format!("one of {}", options.join(", "))),
            },
            Self::Several { options } => {
                let expected = || "a list of some of the options".to_owned();
                let words = value.as_array().ok_or_else(expected)?;
                let known = |word: &Value| word.as_str().is_some_and(|w| options.contains(&w));
                if !words.iter().all(known) {
                    return Err(expected());
                }
                let chosen = options.iter().filter(|o| words.iter().any(|w| w == **o));
                Ok(json!(chosen.collect::<Vec<_>>()))
            }
            Self::Number { min, max, .. } => match value.as_u64() {
                Some(n) if (u64::from(min)..=u64::from(max)).contains(&n) => Ok(value.clone()),
                _ => Err(format!("a whole number from {min} to {max}")),
            },
            Self::Language => value
                .as_str()
                .and_then(language_code)
                .map(Value::from)
                .ok_or_else(|| "a language such as en or fr-FR".to_owned()),
            Self::Languages { max } => {
                let expected = || format!("a list of 1 to {max} languages such as en or fr-FR");
                let mut codes: Vec<String> = Vec::new();
                for entry in value.as_array().ok_or_else(expected)? {
                    let code = match entry.as_str() {
                        Some(ORIGINAL) => Some(ORIGINAL.to_owned()),
                        text => text.and_then(language_code),
                    };
                    let code = code.ok_or_else(expected)?;
                    if !codes.contains(&code) {
                        codes.push(code);
                    }
                }
                if codes.is_empty() || codes.len() > max {
                    return Err(expected());
                }
                Ok(json!(codes))
            }
        }
    }
}

/// `FR-fr` becomes `fr-FR`.
fn language_code(text: &str) -> Option<String> {
    let (code, region) = match text.split_once('-') {
        Some((code, region)) => (code, Some(region)),
        None => (text, None),
    };
    let letters = |text: &str| text.bytes().all(|b| b.is_ascii_alphabetic());
    if !matches!(code.len(), 2 | 3) || !letters(code) {
        return None;
    }
    let code = code.to_lowercase();
    match region {
        None => Some(code),
        Some(region) if region.len() == 2 && letters(region) => {
            Some(format!("{code}-{}", region.to_uppercase()))
        }
        Some(_) => None,
    }
}

/// The value of every setting, by id.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(transparent)]
#[schema(value_type = std::collections::HashMap<String, Value>)]
pub struct Settings(BTreeMap<&'static str, Value>);

impl Default for Settings {
    fn default() -> Self {
        Self(schema().into_iter().map(|s| (s.id, s.default)).collect())
    }
}

impl Settings {
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.0.get(id)
    }

    pub fn on(&self, id: &str) -> bool {
        self.0.get(id) == Some(&Value::Bool(true))
    }

    pub fn word(&self, id: &str) -> &str {
        self.0.get(id).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn number(&self, id: &str) -> u64 {
        self.0.get(id).and_then(Value::as_u64).unwrap_or_default()
    }

    /// `None` when 0 turns it off.
    pub fn limit(&self, id: &str) -> Option<u64> {
        Some(self.number(id)).filter(|n| *n > 0)
    }

    pub fn list(&self, id: &str) -> Vec<String> {
        let list = self.0.get(id).and_then(Value::as_array);
        list.into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    }

    /// Checks a value and keeps it, in memory only.
    pub fn set(&mut self, id: &str, value: &Value) -> Result<Value> {
        let setting = schema().into_iter().find(|s| s.id == id);
        let setting = setting.ok_or_else(|| Error::invalid(format!("unknown setting {id}")))?;
        let value = setting
            .kind
            .check(value)
            .map_err(|expected| Error::invalid(format!("{id} must be {expected}")))?;
        self.0.insert(setting.id, value.clone());
        Ok(value)
    }
}

impl Core {
    pub async fn settings(&self) -> Result<Arc<Settings>> {
        let version = (self.events.settings.now(), 0);
        if let Some(settings) = self.memory.settings.get(version) {
            return Ok(settings);
        }
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id, value FROM settings WHERE profile_id = 1")
                .fetch_all(self.db.reader())
                .await?;
        let mut settings = Settings::default();
        for (id, value) in rows {
            // Left by another version: a setting that is gone, or a value not accepted any more.
            let known = serde_json::from_str(&value)
                .map_err(Error::from)
                .and_then(|value| settings.set(&id, &value));
            if known.is_err() {
                tracing::debug!(id, "setting ignored");
            }
        }
        Ok(self.memory.settings.keep(version, FOR_EVER, settings))
    }

    /// All the changes, or none. `null` gives back the default value.
    pub async fn change_settings(
        &self,
        changes: &BTreeMap<String, Value>,
    ) -> Result<Arc<Settings>> {
        let mut checked = Settings::default();
        let mut tx = self.db.writer().begin().await?;
        for (id, value) in changes {
            if value.is_null() {
                if !checked.0.contains_key(id.as_str()) {
                    return Err(Error::invalid(format!("unknown setting {id}")));
                }
                sqlx::query("DELETE FROM settings WHERE profile_id = 1 AND id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            let value = checked.set(id, value)?;
            sqlx::query("INSERT OR REPLACE INTO settings (id, value, updated_at) VALUES (?, ?, ?)")
                .bind(id)
                .bind(value.to_string())
                .bind(now_ms())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.events.send(Event::SettingsChanged);
        if changes.contains_key(SPORT_ON) || changes.contains_key(SPORT_OFF) {
            self.events.send(Event::SportChanged);
        }
        if changes.contains_key(KEEP_VIDEOS) {
            self.tidy_soon(std::time::Duration::ZERO);
        }
        if changes.contains_key(TORRENTS) {
            // The sources already found say whether they can be played.
            self.start_over();
        }
        self.settings().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_is_unique_and_accepts_its_own_default() {
        let mut settings = Settings::default();
        for setting in schema() {
            let default = setting.default.clone();
            assert_eq!(settings.set(setting.id, &default).unwrap(), default);
        }
        assert_eq!(settings.0.len(), schema().len());
    }

    #[test]
    fn a_wrong_value_is_refused_with_the_name_of_the_setting() {
        for (id, value) in [
            (HDR, json!("yes")),
            (RESUME, json!("sometimes")),
            (TRIES, json!(0)),
            (TRIES, json!(2.5)),
            (MAX_MOVIE, json!(-1)),
            (AUDIO, json!([])),
            (AUDIO, json!("en")),
            (AUDIO, json!(["english"])),
            (AUDIO, json!(["en", "fr", "es", "de", "it", "pt"])),
            (TEXT_LANGUAGE, json!("fr_FR")),
            ("playback.nothing", json!(1)),
        ] {
            let error = Settings::default().set(id, &value).unwrap_err();
            assert!(error.message.contains(id), "{id} {value}: {error}");
        }
    }

    #[test]
    fn languages_are_put_in_order() {
        let mut settings = Settings::default();
        let given = json!(["FR-fr", "EN", ORIGINAL, "en"]);
        settings.set(AUDIO, &given).unwrap();
        assert_eq!(settings.list(AUDIO), ["fr-FR", "en", ORIGINAL]);
    }
}
