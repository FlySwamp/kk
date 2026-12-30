//! Every word the interface puts on a code, a number or a date of the backend.

use chrono::{DateTime, Datelike, Local};
use film_core::catalog::content::{Catalog, Title};
use film_core::catalog::home::{CatalogRef, RowKind, RowSetting};
use film_core::catalog::suggest::Why;
use film_core::error::{Code, Error};
use film_core::watching::lists::{Action, ActionKind};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_SNATIVECOUNTRYNAME, LOCALE_SNATIVELANGUAGENAME,
};
use windows::core::HSTRING;

pub fn error(error: &Error) -> String {
    match error.code {
        Code::UpstreamTimeout | Code::UpstreamUnreachable => "No answer. Try again",
        Code::UpstreamRateLimited | Code::UpstreamPaused => "Try again in a minute",
        Code::UpstreamError | Code::UpstreamInvalid | Code::UpstreamTooLarge => {
            "This service has a problem"
        }
        Code::BlockedAddress => "This link was blocked",
        Code::AddonInvalid => "No addon at this link",
        Code::AddonNeedsConfiguration => "Set it up on its website first",
        Code::AddonNeedsLink => "Paste its link again",
        Code::BackupDamaged => "This file is damaged",
        Code::AccountKeyInvalid => "This key does not work",
        Code::AccountPlanInsufficient => "Your subscription does not allow this",
        Code::AccountLimitReached => "This account reached its limit",
        Code::DebridMissing => "Needs a debrid account",
        Code::NotCached => "Not ready at the debrid service",
        Code::NobodyShares => "Nobody shares it right now",
        Code::FileNotFound | Code::WrongEpisode => "This is another video",
        Code::SourceRefused => "Refused by the service",
        Code::SourceUnsupported => "KK cannot play this link",
        Code::DeviceUnsupported => "This PC cannot play it",
        Code::HiddenBySettings => "Hidden by your settings",
        Code::LinkDead => "This link is dead",
        Code::NoSources => "No addon has it",
        Code::AllSourcesFailed => "No version works right now",
        Code::SessionGone => "This is over. Start again",
        Code::StorageFull => "The disk is full",
        Code::StorageCorrupt => "The data file is damaged",
        Code::KeyUnavailable => "The key of your data is missing",
        Code::NotFound => "Not found",
        // Says which field, or why the data cannot be opened.
        Code::InvalidRequest | Code::StorageError | Code::Internal => {
            return sentence(&error.message);
        }
        Code::Unauthorized | Code::ForbiddenOrigin | Code::TooLarge => "Not allowed",
    }
    .to_owned()
}

fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// What a catalog holds, without the name of its addon: `Kitsu Trending` gives `Trending anime`.
pub fn catalog(place: &CatalogRef, name: &str) -> String {
    let anime = place.r#type.starts_with("anime");
    let what = match &*place.r#type {
        _ if anime => "anime",
        "movie" => "movies",
        "series" => "series",
        other => other,
    };
    let brand = place.addon_name.to_lowercase();
    let name = name.replace("TV Shows", "Shows");
    let words = name.split_whitespace().filter(|word| {
        let word = word.to_lowercase();
        !brand.split_whitespace().any(|part| part == word)
            && !matches!(&*word, "movies" | "shows" | "series" | "anime")
    });
    let words: Vec<String> = match anime {
        true => words.map(str::to_lowercase).collect(),
        false => words.map(str::to_owned).collect(),
    };
    sentence([words.join(" "), what.to_owned()].join(" ").trim_start())
}

pub fn one_catalog(one: &Catalog) -> String {
    let place = CatalogRef {
        addon_id: one.addon_id.clone(),
        addon_name: one.addon_name.clone(),
        r#type: one.r#type.clone(),
        id: one.id.clone(),
    };
    catalog(&place, &one.name)
}

pub fn row(row: &RowSetting, because: Option<&Title>) -> String {
    match (&row.name, &row.catalog) {
        (Some(name), Some(place)) if !row.renamed => return catalog(place, name),
        (Some(name), _) => return name.clone(),
        _ => {}
    }
    match row.kind {
        RowKind::Continue => "Continue watching".to_owned(),
        RowKind::NewEpisodes => "New episodes".to_owned(),
        RowKind::PickTitles => "Which ones do you like?".to_owned(),
        RowKind::ForYou => "For you".to_owned(),
        RowKind::Because => match because {
            Some(title) => format!("Because you watched {}", title.name),
            None => "Because you watched…".to_owned(),
        },
        RowKind::Library => "My list".to_owned(),
        RowKind::Trending => "Top 10 this week".to_owned(),
        RowKind::Catalog => "Catalog".to_owned(),
    }
}

pub fn why(why: &Why) -> String {
    match why {
        Why::SimilarTo { name, .. } => format!("Like {name}"),
        Why::Genre { name } => format!("More {name}"),
        Why::Person { name } => format!("With {name}"),
        Why::Popular => "Popular".to_owned(),
    }
}

pub fn movies(count: usize) -> String {
    match count {
        1 => "1 movie".to_owned(),
        count => format!("{count} movies"),
    }
}

pub fn seasons(count: usize) -> String {
    match count {
        1 => "1 season".to_owned(),
        count => format!("{count} seasons"),
    }
}

pub fn episode(season: Option<u32>, episode: Option<u32>) -> String {
    match (season, episode) {
        (Some(season), Some(episode)) => format!("S{season} E{episode}"),
        (None, Some(episode)) => format!("E{episode}"),
        _ => String::new(),
    }
}

/// What the play button says.
pub fn action(action: &Action) -> String {
    let word = match action.kind {
        ActionKind::Start | ActionKind::Next => "Play",
        ActionKind::Resume => "Resume",
        ActionKind::Again => "Watch again",
    };
    format!("{word} {}", episode(action.season, action.episode))
        .trim()
        .to_owned()
}

/// The name Windows gives to a language, or to its country, in that language.
fn native(code: &str, what: u32) -> Option<String> {
    let mut text = [0; 128];
    // SAFETY: Windows writes in `text`, whose size it is given.
    let length = unsafe { GetLocaleInfoEx(&HSTRING::from(code), what, Some(&mut text)) };
    let length = usize::try_from(length).ok()?.checked_sub(1)?;
    let name = String::from_utf16_lossy(&text[..length]);
    // One it does not know: `Unknown language (xx)`.
    (!name.is_empty() && !name.contains('(')).then(|| sentence(&name))
}

fn split(code: &str) -> (&str, Option<&str>) {
    let (base, region) = match code.split_once('-') {
        Some((base, region)) => (base, Some(region)),
        None => (code, None),
    };
    // As Windows writes them.
    let base = match base {
        "no" => "nb",
        "tl" => "fil",
        base => base,
    };
    (base, region)
}

fn base_language(code: &str) -> String {
    let (base, _) = split(code);
    let known = match base {
        "original" => "Original",
        "multi" => "Several languages",
        "off" => "Off",
        "foreign_parts" => "Foreign parts only",
        "nb" => "Norsk",
        _ => return native(base, LOCALE_SNATIVELANGUAGENAME).unwrap_or_else(|| code.to_owned()),
    };
    known.to_owned()
}

/// `Français (Canada)`
pub fn language(code: &str) -> String {
    let (base, region) = split(code);
    let name = base_language(code);
    let country = region.and_then(|region| {
        // The same Arabic for everybody says nothing.
        let place = format!("{base}-{region}");
        native(&place, LOCALE_SNATIVECOUNTRYNAME).filter(|_| region != "001")
    });
    match country {
        Some(country) => format!("{name} ({country})"),
        None => name,
    }
}

/// A list of languages: a country is only said to tell two of them apart.
pub fn languages(codes: &[&str]) -> Vec<String> {
    let alone = |code: &str| {
        let same = |other: &&&str| split(other).0 == split(code).0;
        codes.iter().filter(same).count() == 1
    };
    let names = codes.iter().map(|code| match alone(code) {
        true => base_language(code),
        false => language(code),
    });
    names.collect()
}

pub fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

/// `1 h 42` or `24 min`.
pub fn length(ms: u64) -> String {
    let minutes = ms.div_ceil(60_000);
    if minutes >= 60 {
        format!("{} h {:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

/// `1:02:03` or `2:03`.
pub fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn date(ms: i64) -> String {
    let Some(date) = DateTime::from_timestamp_millis(ms) else {
        return String::new();
    };
    let date = date.with_timezone(&Local);
    if date.year() == Local::now().year() {
        date.format("%-d %b").to_string()
    } else {
        date.format("%-d %b %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_is_named_after_what_it_holds() {
        let name = |addon: &str, kind: &str, name: &str| {
            let place = CatalogRef {
                addon_id: String::new(),
                addon_name: addon.to_owned(),
                r#type: kind.to_owned(),
                id: String::new(),
            };
            catalog(&place, name)
        };
        assert_eq!(
            name("Anime Kitsu", "anime", "Kitsu Trending"),
            "Trending anime"
        );
        assert_eq!(
            name("Anime Kitsu", "anime", "Kitsu Top Airing"),
            "Top airing anime"
        );
        assert_eq!(name("Cinemeta", "movie", "Popular"), "Popular movies");
        assert_eq!(
            name("AIOMetadata", "series", "Starz TV Shows"),
            "Starz series"
        );
        assert_eq!(
            name("AIOMetadata", "movie", "Science Fiction Movies"),
            "Science Fiction movies"
        );
    }

    #[test]
    fn numbers_read_like_words() {
        assert_eq!(clock(3_723_000), "1:02:03");
        assert_eq!(clock(63_000), "1:03");
        assert_eq!(length(102 * 60_000), "1 h 42");
        assert_eq!(length(23 * 60_000 + 1), "24 min");
        assert_eq!(size(1_440_000_000), "1.4 GB");
        assert_eq!(size(323_000_000), "323 MB");
        assert_eq!(episode(Some(1), Some(6)), "S1 E6");
    }

    #[test]
    fn a_language_has_its_own_name() {
        assert_eq!(language("fr-CA"), "Français (Canada)");
        assert_eq!(language("original"), "Original");
        assert_eq!(language("zz"), "zz", "left as the video writes it");
        let codes = [
            "bg-BG", "cs-CZ", "da-DK", "ar-001", "no-NO", "pt-BR", "pt-PT", "it-IT",
        ];
        let names = [
            "Български",
            "Čeština",
            "Dansk",
            "العربية",
            "Norsk",
            "Português (Brasil)",
            "Português (Portugal)",
            "Italiano",
        ];
        assert_eq!(languages(&codes), names);
    }
}
