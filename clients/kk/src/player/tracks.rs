//! The voices and subtitles of a video, and which ones to start with.

use film_core::playback::subtitles::{Subtitle, Subtitles, language};
use film_core::services::skip::Chapter;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Track {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub external: bool,
    #[serde(default)]
    pub forced: bool,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default, rename = "demux-channel-count")]
    pub channels: Option<u32>,
    #[serde(default, rename = "external-filename")]
    pub address: Option<String>,
}

impl Track {
    /// As the backend writes it: `eng` gives `en`. Many files only say it in the name of the track:
    /// `English`, or the Russian name of who speaks over the film.
    pub fn language(&self) -> Option<String> {
        if let Some(lang) = self.lang.as_deref().filter(|lang| *lang != "und") {
            return Some(language(lang));
        }
        let title = self.title.as_deref()?.trim();
        let named = Some(language(title)).filter(|code| code != title);
        let russian = |c: char| ('А'..='я').contains(&c);
        named.or_else(|| title.contains(russian).then(|| "ru".to_owned()))
    }

    /// Somebody talks over the movie.
    fn comments(&self) -> bool {
        let title = self.title.as_deref().unwrap_or_default().to_lowercase();
        title.contains("comment")
    }
}

/// From the `chapter-list` of mpv.
pub fn chapters(json: &str) -> Vec<Chapter> {
    #[derive(Deserialize)]
    struct Read {
        #[serde(default)]
        title: String,
        time: f64,
    }
    let read: Vec<Read> = serde_json::from_str(json).unwrap_or_default();
    let read = read.into_iter().map(|one| Chapter {
        start_ms: (one.time.max(0.) * 1000.).round() as u64,
        title: one.title,
    });
    read.collect()
}

/// From the `track-list` of mpv.
pub fn read(json: &str) -> Vec<Track> {
    serde_json::from_str(json).unwrap_or_default()
}

fn base(language: &str) -> &str {
    language.split('-').next().unwrap_or(language)
}

/// The exact language first (`fr-CA`), then the same one from elsewhere (`fr`).
fn best<'a>(tracks: impl Iterator<Item = &'a Track> + Clone, wanted: &str) -> Option<&'a Track> {
    let is = |track: &&Track, same: &dyn Fn(&str) -> bool| {
        track.language().is_some_and(|language| same(&language))
    };
    let mut exact = tracks.clone().filter(|t| is(t, &|l| l == wanted));
    let mut close = tracks.filter(|t| is(t, &|l| base(l) == base(wanted)));
    exact.next().or_else(|| close.next())
}

#[derive(Debug, PartialEq)]
pub enum Voice {
    Found(i64),
    /// The video does not say: the one it starts with.
    Unknown,
    /// All of them are in languages nobody asked for.
    Foreign,
}

/// The first of the `wanted` languages, best first, that the video holds.
pub fn voice(tracks: &[Track], wanted: &[String]) -> Voice {
    let voices = tracks.iter().filter(|t| t.kind == "audio" && !t.comments());
    let found = wanted.iter().find_map(|one| best(voices.clone(), one));
    let mut languages = voices.map(Track::language).peekable();
    match found {
        Some(track) => Voice::Found(track.id),
        None if wanted.is_empty() || languages.peek().is_none() => Voice::Unknown,
        None if languages.any(|language| language.is_none()) => Voice::Unknown,
        None => Voice::Foreign,
    }
}

#[derive(Debug, PartialEq)]
pub enum Start<'a> {
    Nothing,
    /// Inside the video.
    Inside(i64),
    /// From an addon.
    Added(&'a Subtitle),
}

/// `wanted` is a language, `off`, or `foreign_parts`.
pub fn start<'a>(tracks: &[Track], added: Option<&'a Subtitles>, wanted: &str) -> Start<'a> {
    let inside = |forced: bool| {
        let subtitles = tracks.iter().filter(|t| t.kind == "sub" && !t.external);
        subtitles.filter(move |t| t.forced == forced && !t.comments())
    };
    match wanted {
        "off" => return Start::Nothing,
        "foreign_parts" => {
            let mut voices = tracks.iter().filter(|t| t.kind == "audio" && t.selected);
            let spoken = voices.next().and_then(Track::language);
            let forced = spoken.and_then(|spoken| best(inside(true), &spoken));
            return forced.map_or(Start::Nothing, |track| Start::Inside(track.id));
        }
        _ => {}
    }
    let groups = added.map(|added| &*added.languages).unwrap_or_default();
    let others = groups.iter().filter(|group| group.preferred);
    let languages = [wanted]
        .into_iter()
        .chain(others.map(|group| &*group.language));
    for language in languages {
        if let Some(track) = best(inside(false), language) {
            return Start::Inside(track.id);
        }
        let mut same = groups
            .iter()
            .filter(|g| base(&g.language) == base(language));
        if let Some(subtitle) = same.find_map(|group| group.items.first()) {
            return Start::Added(subtitle);
        }
    }
    Start::Nothing
}

#[cfg(test)]
mod tests {
    use film_core::playback::subtitles::OneLanguage;

    use super::*;

    const LIST: &str = r#"[{"id":1,"type":"video","codec":"hevc"},
        {"id":1,"type":"audio","lang":"jpn","selected":true,"demux-channel-count":6},
        {"id":2,"type":"audio","lang":"eng","title":"Commentary"},
        {"id":3,"type":"audio","lang":"en"},
        {"id":1,"type":"sub","lang":"eng","forced":true},
        {"id":2,"type":"sub","lang":"eng","title":"Full"},
        {"id":3,"type":"sub","lang":"jpn","forced":true}]"#;

    fn added() -> Subtitles {
        let one = |language: &str, preferred| OneLanguage {
            language: language.to_owned(),
            preferred,
            items: vec![Subtitle {
                id: language.to_owned(),
                language: language.to_owned(),
                name: None,
                addon_name: None,
                matches_file: false,
                sound_descriptions: false,
                url: String::new(),
            }],
        };
        Subtitles {
            languages: vec![one("fr", true), one("de", false)],
            problems: Vec::new(),
        }
    }

    #[test]
    fn the_voice_is_the_wanted_one_without_comments() {
        let tracks = read(LIST);
        let voice = |tracks: &[Track], wanted: &[&str]| {
            let wanted: Vec<String> = wanted.iter().map(|&code| code.to_owned()).collect();
            voice(tracks, &wanted)
        };
        assert_eq!(voice(&tracks, &["en"]), Voice::Found(3));
        assert_eq!(voice(&tracks, &["fr", "ja"]), Voice::Found(1));
        assert_eq!(voice(&tracks, &["fr"]), Voice::Foreign);
        assert_eq!(voice(&tracks, &[]), Voice::Unknown);
        assert_eq!(voice(&[], &["en"]), Voice::Unknown);
        // A Russian release: two voices over the film, then the film.
        let mut over = read(
            r#"[{"id":1,"type":"audio","title":"LostFilm","selected":true},
            {"id":2,"type":"audio","title":"Кубик в Кубе"},
            {"id":3,"type":"audio","title":"English"}]"#,
        );
        assert_eq!(voice(&over, &["en"]), Voice::Found(3));
        over.pop();
        assert_eq!(voice(&over, &["en"]), Voice::Unknown);
        over.remove(0);
        assert_eq!(voice(&over, &["en"]), Voice::Foreign);
    }

    #[test]
    fn subtitles_inside_the_video_come_first_then_those_of_the_addons() {
        let (tracks, added) = (read(LIST), added());
        assert_eq!(start(&tracks, Some(&added), "off"), Start::Nothing);
        assert_eq!(start(&tracks, Some(&added), "en-US"), Start::Inside(2));
        assert_eq!(
            start(&tracks, Some(&added), "foreign_parts"),
            Start::Inside(3)
        );
        let Start::Added(french) = start(&tracks, Some(&added), "fr") else {
            unreachable!()
        };
        assert_eq!(french.id, "fr");
        let Start::Added(other) = start(&[], Some(&added), "es") else {
            unreachable!()
        };
        assert_eq!(other.id, "fr", "another language the user reads");
        assert_eq!(start(&[], None, "es"), Start::Nothing);
    }
}
