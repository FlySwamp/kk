// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/watching/domain/WatchingPolicies.kt

//! The data folder of Nuvio Desktop on this computer: Java `.properties` files holding JSON.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

use chrono::NaiveDateTime;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{Imported, Listed, Past, What, addon_host};
use crate::Core;
use crate::error::{Code, Error, Result};

const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Shorter videos are clips that explain a failure.
const MIN_REAL_MS: i64 = 121_000;
const COMPLETE: f64 = 0.9;
const WHITE: [char; 3] = [' ', '\t', '\x0c'];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    parent_meta_id: String,
    parent_meta_type: String,
    video_id: String,
    season_number: Option<u32>,
    episode_number: Option<u32>,
    #[serde(default)]
    last_position_ms: i64,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    last_updated_epoch_ms: i64,
    #[serde(default)]
    is_completed: bool,
    completion_fraction: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Watched {
    id: String,
    r#type: String,
    season: Option<u32>,
    episode: Option<u32>,
    video_id: Option<String>,
    marked_at_epoch_ms: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    id: String,
    r#type: String,
    saved_at_epoch_ms: i64,
}

impl Core {
    pub async fn import_nuvio(
        &self,
        folder: Option<&Path>,
        profile: u32,
        with_addons: bool,
    ) -> Result<Imported> {
        let missing = || Error::not_found("the data of Nuvio");
        let folder = folder.map(Path::to_owned).or_else(default_folder);
        let folder = folder.ok_or_else(missing)?;
        let read = |name: &str, key: &str| -> Result<Option<String>> {
            let values = read(&folder.join(format!("{name}.properties")))?;
            let key = format!("{key}_{profile}");
            Ok(values.map(|mut values| values.remove(&key).unwrap_or_default()))
        };
        let progress = read("nuvio_watch_progress", "watch_progress")?;
        let watched = read("nuvio_watched", "watched")?;
        let library = read("nuvio_library", "library")?;
        let addons = read("nuvio_addons", "installed_addon_urls")?;
        if [&progress, &watched, &library, &addons]
            .iter()
            .all(|file| file.is_none())
        {
            return Err(missing());
        }

        let mut past: Vec<Past> = entries(progress.as_deref(), "entries")
            .filter_map(from_progress)
            .collect();
        past.extend(entries(watched.as_deref(), "items").map(from_watched));
        let listed = entries::<Saved>(library.as_deref(), "items")
            .map(|item| Listed {
                kind: kind(item.r#type),
                title_id: item.id,
                at: item.saved_at_epoch_ms,
            })
            .collect();

        let mut done = Imported::default();
        if with_addons {
            let links: Vec<String> = addons
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default();
            let links = links.into_iter().map(|link| {
                let name = addon_host(&link);
                (link, name)
            });
            self.import_addons(links.collect(), &mut done).await?;
        }
        (done.watched, done.in_progress, done.listed) =
            self.import_past("nuvio", past, listed).await?;
        Ok(done)
    }
}

/// The items of a payload. A damaged one is empty, a damaged item is skipped.
fn entries<T: DeserializeOwned>(json: Option<&str>, field: &str) -> impl Iterator<Item = T> {
    let mut payload: Value = json
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    let list: Vec<Value> = payload
        .get_mut(field)
        .and_then(|list| serde_json::from_value(list.take()).ok())
        .unwrap_or_default();
    list.into_iter()
        .filter_map(|item| serde_json::from_value(item).ok())
}

fn kind(kind: String) -> String {
    if kind == "tv" {
        "series".to_owned()
    } else {
        kind
    }
}

fn from_progress(entry: Progress) -> Option<Past> {
    let (position, duration) = (entry.last_position_ms, entry.duration_ms);
    if (1..MIN_REAL_MS).contains(&duration) {
        return None;
    }
    let end = entry.completion_fraction.unwrap_or(COMPLETE);
    let complete = duration > 0 && position as f64 / duration as f64 >= end;
    let what = if entry.is_completed || complete {
        What::Finished
    } else {
        What::Left {
            position_ms: position.max(0) as u64,
            duration_ms: duration.max(0) as u64,
        }
    };
    Some(Past {
        kind: kind(entry.parent_meta_type),
        title_id: entry.parent_meta_id,
        video_id: entry.video_id,
        season: entry.season_number,
        episode: entry.episode_number,
        at: entry.last_updated_epoch_ms,
        what,
    })
}

fn from_watched(item: Watched) -> Past {
    let video_id = item
        .video_id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| match (item.season, item.episode) {
            (Some(season), Some(episode)) => format!("{}:{season}:{episode}", item.id),
            _ => item.id.clone(),
        });
    Past {
        kind: kind(item.r#type),
        title_id: item.id,
        video_id,
        season: item.season,
        episode: item.episode,
        at: epoch_ms(item.marked_at_epoch_ms),
        what: What::Finished,
    }
}

/// Old versions of Nuvio wrote some dates as `20240131235959`.
fn epoch_ms(value: i64) -> i64 {
    if !(19_000_101_000_000..=29_991_231_235_959).contains(&value) {
        return value;
    }
    NaiveDateTime::parse_from_str(&value.to_string(), "%Y%m%d%H%M%S")
        .map_or(value, |at| at.and_utc().timestamp_millis())
}

/// Where Nuvio Desktop keeps its data.
fn default_folder() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        let roaming = var("APPDATA").or_else(|| Some(var("USERPROFILE")?.join("AppData/Roaming")));
        Some(roaming?.join("Nuvio"))
    } else {
        let config = var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")));
        Some(config?.join("nuvio"))
    }
}

/// `None` when there is no such file.
fn read(path: &Path) -> Result<Option<HashMap<String, String>>> {
    let failed = |e: std::io::Error| Error::invalid(format!("{}: {}", path.display(), e.kind()));
    match std::fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
        Ok(file) if file.len() > MAX_FILE => {
            let message = format!("{} is too large", path.display());
            return Err(Error::new(Code::TooLarge, message));
        }
        Ok(_) => {}
    }
    Ok(Some(properties(&std::fs::read(path).map_err(failed)?)))
}

/// The format of `java.util.Properties.load`, in ISO-8859-1.
fn properties(bytes: &[u8]) -> HashMap<String, String> {
    let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = text.split('\n');
    let mut values = HashMap::new();
    while let Some(line) = lines.next() {
        let mut line = line.trim_start_matches(WHITE).to_owned();
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        // An odd number of backslashes at the end: it goes on with the next line.
        while line.chars().rev().take_while(|&c| c == '\\').count() % 2 == 1 {
            line.pop();
            let Some(next) = lines.next() else { break };
            line.push_str(next.trim_start_matches(WHITE));
        }
        let mut chars = line.chars().peekable();
        let key = unescape(&mut chars, |c| c == '=' || c == ':' || WHITE.contains(&c));
        let skip = |chars: &mut Peekable<Chars>| {
            while chars.next_if(|c| WHITE.contains(c)).is_some() {}
        };
        skip(&mut chars);
        chars.next_if(|&c| c == '=' || c == ':');
        skip(&mut chars);
        values.insert(key, unescape(&mut chars, |_| false));
    }
    values
}

/// Reads up to `end`. `\uXXXX` are UTF-16 units: two of them can make one character.
fn unescape(chars: &mut Peekable<Chars>, end: impl Fn(char) -> bool) -> String {
    let mut units: Vec<u16> = Vec::new();
    let push = |units: &mut Vec<u16>, c: char| {
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    };
    while let Some(c) = chars.next_if(|&c| !end(c)) {
        if c != '\\' {
            push(&mut units, c);
            continue;
        }
        match chars.next() {
            Some('t') => push(&mut units, '\t'),
            Some('n') => push(&mut units, '\n'),
            Some('r') => push(&mut units, '\r'),
            Some('f') => push(&mut units, '\x0c'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                units.extend(u16::from_str_radix(&hex, 16));
            }
            Some(other) => push(&mut units, other),
            None => {}
        }
    }
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_format_of_java() {
        let file = b"#Nuvio desktop preferences\r\n! other = comment \\\r\n\
            a=1\r\n  b : two words \r\nc three\r\n\
            key\\:with\\=signs\\ and\\ spaces=https\\://x/\\?a\\=1\r\n\
            accents=\\u00e9t\xe9 \\uD83C\\uDFAC\r\n\
            long=first \\\r\n    second\\\\\r\n\
            escapes=\\t\\n\\\\\\q\r\nempty\r\nlast=\\";
        let values = properties(file);
        let get = |key: &str| values.get(key).map(String::as_str);
        assert_eq!(get("a"), Some("1"));
        assert_eq!(get("b"), Some("two words "));
        assert_eq!(get("c"), Some("three"));
        assert_eq!(get("key:with=signs and spaces"), Some("https://x/?a=1"));
        assert_eq!(get("accents"), Some("été 🎬"));
        assert_eq!(get("long"), Some("first second\\"));
        assert_eq!(get("escapes"), Some("\t\n\\q"));
        assert_eq!(get("empty"), Some(""));
        assert_eq!(get("last"), Some(""));
        assert_eq!(values.len(), 9);
    }

    #[test]
    fn reads_an_old_date() {
        assert_eq!(epoch_ms(20_240_101_000_000), 1_704_067_200_000);
        assert_eq!(epoch_ms(1_704_067_200_000), 1_704_067_200_000);
    }
}
