//! Subtitles shown over a video: what the source and the addons offer, and one of these files as
//! WebVTT in UTF-8.

use std::collections::HashSet;
use std::time::Duration;

use encoding_rs::Encoding;
use futures::FutureExt;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stremio_core::types::addon::{ExtraValue, ResourcePath, ResourceResponse};
use stremio_core::types::resource::Subtitles as Offered;
use url::Url;
use utoipa::ToSchema;

use crate::Core;
use crate::catalog::content::AddonProblem;
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Limits};
use crate::network::gather::gather;
use crate::playback::play::Format;
use crate::playback::release::Release;
use crate::user::settings::{HIDE_SOUNDS, ONLY_MY_SUBTITLES, SUBTITLE_LANGUAGES};

const GRACE: Duration = Duration::from_secs(3);
const MAX_WAIT: Duration = Duration::from_secs(10);
const MAX_SUBTITLES: usize = 200;
const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
/// A shorter file name is found by chance inside an id.
const MIN_STEM: usize = 8;
const EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa", "sub"];
const SOUND_WORDS: &[&str] = &["sdh", "cc", "hearing impaired", "sourds"];
/// Alone, `hi` is the code of Hindi.
const SOUND_TAGS: &[&str] = &[".hi.", "[hi]", "(hi)"];
const KEPT_TAGS: &[&str] = &["<i>", "</i>", "<b>", "</b>", "<u>", "</u>"];
/// How far the end of a tag is looked for: a hostile file must not cost the square of its size.
const MAX_TAG: usize = 500;

/// Two-letter code, three-letter codes and other codes, English name.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "eng", "english"),
    ("fr", "fre fra", "french"),
    ("es", "spa", "spanish"),
    ("de", "ger deu", "german"),
    ("it", "ita", "italian"),
    ("pt", "por", "portuguese"),
    ("nl", "dut nld", "dutch"),
    ("sv", "swe", "swedish"),
    ("da", "dan", "danish"),
    ("no", "nor nob nno nb nn", "norwegian"),
    ("fi", "fin", "finnish"),
    ("is", "ice isl", "icelandic"),
    ("pl", "pol", "polish"),
    ("cs", "cze ces", "czech"),
    ("sk", "slo slk", "slovak"),
    ("hu", "hun", "hungarian"),
    ("sl", "slv", "slovenian"),
    ("hr", "hrv scr", "croatian"),
    ("sr", "srp scc", "serbian"),
    ("bs", "bos", "bosnian"),
    ("ro", "rum ron", "romanian"),
    ("bg", "bul", "bulgarian"),
    ("mk", "mac mkd", "macedonian"),
    ("ru", "rus", "russian"),
    ("uk", "ukr", "ukrainian"),
    ("el", "gre ell", "greek"),
    ("tr", "tur", "turkish"),
    ("he", "heb iw", "hebrew"),
    ("ar", "ara", "arabic"),
    ("fa", "per fas", "persian"),
    ("lt", "lit", "lithuanian"),
    ("lv", "lav", "latvian"),
    ("et", "est", "estonian"),
    ("vi", "vie", "vietnamese"),
    ("th", "tha", "thai"),
    ("zh", "chi zho", "chinese"),
    ("ja", "jpn", "japanese"),
    ("ko", "kor", "korean"),
    ("hi", "hin", "hindi"),
    ("bn", "ben", "bengali"),
    ("ta", "tam", "tamil"),
    ("te", "tel", "telugu"),
    ("ur", "urd", "urdu"),
    ("id", "ind", "indonesian"),
    ("ms", "may msa", "malay"),
    ("tl", "tgl fil", "tagalog"),
    ("sq", "alb sqi", "albanian"),
    ("ca", "cat", "catalan"),
    ("eu", "baq eus", "basque"),
    ("gl", "glg", "galician"),
    ("ka", "geo kat", "georgian"),
    ("hy", "arm hye", "armenian"),
    ("sw", "swa", "swahili"),
    ("af", "afr", "afrikaans"),
];

/// Subtitles that can be shown over a video. The ones inside the file are the business of the player.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Subtitle {
    /// The same subtitles keep the same id.
    pub id: String,
    /// `en`, `fr`, `pt-BR`... As written by the addon when it is not a known language.
    pub language: String,
    /// Label of the addon, or file name found in the address.
    pub name: Option<String>,
    /// Absent when they came with the source itself.
    pub addon_name: Option<String>,
    /// Made for the same release as the video: the timing should be right.
    pub matches_file: bool,
    pub sound_descriptions: bool,
    /// WebVTT in UTF-8, to give to the player. Relative to the address of this API.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Subtitles {
    /// The preferred language first.
    pub languages: Vec<OneLanguage>,
    /// Addons that could not answer.
    pub problems: Vec<AddonProblem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct OneLanguage {
    /// `en`, `fr`, `pt-BR`...
    pub language: String,
    /// The user asked for this language in the settings.
    pub preferred: bool,
    /// The one to show first: made for this file when there is one.
    pub items: Vec<Subtitle>,
}

/// What an address of subtitles leads to, sealed inside it.
#[derive(Serialize, Deserialize)]
struct Target {
    url: Url,
    /// Who gave `url`: only the host of the giver may be private.
    given_by: Url,
    language: String,
}

impl Core {
    pub async fn subtitles(&self, session: &str) -> Result<Subtitles> {
        let session = self.session(session)?;
        let source = &session.candidate.source;
        let mut extra = Vec::new();
        let mut add = |name: &str, value: String| {
            extra.push(ExtraValue {
                name: name.to_owned(),
                value,
            });
        };
        {
            let link = session.link.lock().await;
            // The size of a playlist is not the size of the video.
            if let Some(size) = link.size.filter(|_| link.format == Format::File) {
                add("videoSize", size.to_string());
            }
        }
        if let Some(filename) = &source.filename {
            add("filename", filename.clone());
        }
        let request = &session.request;
        let path =
            ResourcePath::with_extra("subtitles", &request.r#type, &request.video_id, &extra);
        let addons = self.addons_for(&path).await?;
        let requests = addons.iter().map(|addon| {
            let path = path.clone();
            async move {
                match self.ask(addon, &path).await {
                    Ok(ResourceResponse::Subtitles { subtitles }) => Ok(subtitles),
                    Ok(_) => Err(Error::new(Code::UpstreamInvalid, "not a list of subtitles")),
                    Err(error) if error.code == Code::NotFound => Ok(Vec::new()),
                    Err(error) => Err(error),
                }
            }
            .boxed()
        });
        let answers = gather(requests.collect(), GRACE, MAX_WAIT).await;

        let from_source = &session.candidate.subtitles;
        let mut offered: Vec<(&Url, Option<&str>, Offered)> = from_source
            .iter()
            .map(|s| (&session.candidate.given_by, None, s.clone()))
            .collect();
        let mut problems = Vec::new();
        for (addon, answer) in addons.iter().zip(answers) {
            match (answer, &addon.link) {
                (Ok(list), Some(link)) => {
                    let name = Some(addon.manifest.name.as_str());
                    offered.extend(list.into_iter().map(|s| (link, name, s)));
                }
                (Ok(_), None) => {}
                (Err(error), _) => problems.push(AddonProblem {
                    addon_id: addon.id.clone(),
                    code: error.code,
                }),
            }
        }

        let settings = self.settings().await?;
        let wanted: Vec<String> = settings
            .list(SUBTITLE_LANGUAGES)
            .iter()
            .map(|l| language(l))
            .collect();
        let stem = source
            .filename
            .as_deref()
            .map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem))
            .filter(|stem| stem.len() >= MIN_STEM);
        let numbers = (session.want.season, session.want.episode);
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for (giver, addon_name, subtitle) in offered {
            if !matches!(subtitle.url.scheme(), "http" | "https")
                || !seen.insert(subtitle.url.to_string())
            {
                continue;
            }
            let label = subtitle.label.filter(|l| !l.trim().is_empty());
            let file = file_name(&subtitle.url);
            // A label such as "English" says less than the name of the file.
            let names = [label.as_deref(), file.as_deref()].into_iter().flatten();
            let releases: Vec<_> = names
                .map(|name| Release::parse(without_suffixes(name)))
                .collect();
            if releases.iter().any(|r| other_episode(r, numbers)) {
                continue;
            }
            let matches_file = releases.iter().any(|r| same_release(r, &source.release))
                || stem.is_some_and(|stem| {
                    subtitle.id.contains(stem) || label.as_ref().is_some_and(|l| l.contains(stem))
                });
            let sound_descriptions = [label.as_deref(), file.as_deref()]
                .into_iter()
                .flatten()
                .any(describes_sounds);
            let digest = Sha256::digest(subtitle.url.as_str());
            let item = Subtitle {
                id: digest
                    .iter()
                    .take(16)
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
                language: language(&subtitle.lang),
                name: label.or(file.filter(|name| {
                    name.rsplit_once('.')
                        .is_some_and(|(_, ext)| is_subtitle_extension(ext))
                })),
                addon_name: addon_name.map(str::to_owned),
                matches_file,
                sound_descriptions,
                url: String::new(),
            };
            found.push((item, subtitle.url, giver));
        }

        let none = language_rank("", &wanted);
        if settings.on(ONLY_MY_SUBTITLES)
            && found
                .iter()
                .any(|(s, ..)| language_rank(&s.language, &wanted) < none)
        {
            found.retain(|(s, ..)| language_rank(&s.language, &wanted) < none);
        }
        let hide = settings.on(HIDE_SOUNDS);
        // Stable: what comes with the source stays first, then the order of the addons.
        found.sort_by_key(|(s, ..)| order(s, &wanted, hide));
        found.truncate(MAX_SUBTITLES);

        let items = found
            .into_iter()
            .map(|(mut item, url, giver)| {
                let target = Target {
                    url,
                    given_by: origin(giver),
                    language: item.language.clone(),
                };
                let pass = self.seal_pass(&context(&session.id), target)?;
                item.url = format!("/v1/media/{}/subtitles?pass={pass}", session.id);
                Ok(item)
            })
            .collect::<Result<Vec<Subtitle>>>()?;
        let mut languages: Vec<OneLanguage> = Vec::new();
        for item in items {
            match languages.iter_mut().find(|l| l.language == item.language) {
                Some(language) => language.items.push(item),
                None => languages.push(OneLanguage {
                    language: item.language.clone(),
                    preferred: language_rank(&item.language, &wanted) < none,
                    items: vec![item],
                }),
            }
        }
        Ok(Subtitles {
            languages,
            problems,
        })
    }

    /// Content type and text of one file. `original` keeps its format, only in UTF-8.
    pub async fn subtitle_file(
        &self,
        session: &str,
        pass: &str,
        original: bool,
    ) -> Result<(String, String)> {
        let target: Target = self.open_pass(&context(session), pass)?;
        let session = self.session(session)?;
        let mut call = Call::get(target.url);
        call.given_by = Some(target.given_by);
        call.limits = Limits {
            attempt: Duration::from_secs(8),
            total: Duration::from_secs(16),
            max_bytes: MAX_FILE_BYTES,
            ..Limits::default()
        };
        let reply = self.net.send(call).await?.ok()?;
        let text = decode(&reply.body, &target.language)?;
        if original {
            return Ok(("text/plain; charset=utf-8".to_owned(), text));
        }
        let vtt = self.put_on_time(&session, to_vtt(&text)?).await;
        Ok(("text/vtt; charset=utf-8".to_owned(), vtt))
    }
}

fn context(session: &str) -> String {
    format!("subtitles:{session}")
}

/// Enough for the network guard, and without the key that the link of an addon holds.
fn origin(link: &Url) -> Url {
    let mut origin = link.clone();
    origin.set_path("");
    origin.set_query(None);
    // Only fail on addresses without a host, which have no password either.
    let _ = origin.set_username("");
    let _ = origin.set_password(None);
    origin
}

/// The code of a language: `eng` gives `en`, `pob` gives `pt-BR`. Unknown words stay as written.
pub fn language(text: &str) -> String {
    let text = text.trim();
    known_language(text).unwrap_or_else(|| text.to_owned())
}

fn known_language(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let special = match lower.as_str() {
        "pob"
        | "pb"
        | "brazilian"
        | "brazilian portuguese"
        | "portuguese (brazil)"
        | "portuguese (br)" => Some("pt-BR"),
        "spl" | "spanish (latin america)" => Some("es-419"),
        "zht" => Some("zh-TW"),
        _ => None,
    };
    if let Some(code) = special {
        return Some(code.to_owned());
    }
    let (base, region) = match lower.split_once(['-', '_']) {
        Some((base, region)) => (base, Some(region)),
        None => (lower.as_str(), None),
    };
    let (code, ..) = LANGUAGES.iter().find(|(two, others, name)| {
        base == *two || base == *name || others.split(' ').any(|other| other == base)
    })?;
    match region {
        None => Some((*code).to_owned()),
        Some(region)
            if (region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()))
                || (region.len() == 3 && region.bytes().all(|b| b.is_ascii_digit())) =>
        {
            Some(format!("{code}-{}", region.to_uppercase()))
        }
        Some(_) => None,
    }
}

/// Lower is better: place of the preferred language, the exact region first.
fn language_rank(language: &str, wanted: &[String]) -> usize {
    let split = |code: &str| match code.split_once('-') {
        Some((base, region)) => (base.to_owned(), Some(region.to_owned())),
        None => (code.to_owned(), None),
    };
    let (base, region) = split(language);
    for (place, choice) in wanted.iter().enumerate() {
        let (wanted_base, wanted_region) = split(choice);
        if base == wanted_base {
            let distance = if language == choice {
                0
            } else if region.is_none() || wanted_region.is_none() {
                1
            } else {
                2
            };
            return place * 3 + distance;
        }
    }
    wanted.len() * 3
}

fn order(subtitle: &Subtitle, wanted: &[String], hide_sounds: bool) -> (usize, bool, bool) {
    (
        language_rank(&subtitle.language, wanted),
        !subtitle.matches_file,
        hide_sounds && subtitle.sound_descriptions,
    )
}

/// The last part of the address, readable.
fn file_name(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    let name = percent_decode_str(last).decode_utf8_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

fn is_subtitle_extension(ext: &str) -> bool {
    EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// `Movie-GRP.en.hi.srt` ends with its group only without what follows it.
fn without_suffixes(mut name: &str) -> &str {
    while let Some((stem, last)) = name.rsplit_once('.') {
        let suffix = is_subtitle_extension(last)
            || ["hi", "sdh", "cc", "forced"]
                .iter()
                .any(|tag| last.eq_ignore_ascii_case(tag))
            || known_language(last).is_some();
        if !suffix {
            break;
        }
        name = stem;
    }
    name
}

fn same_release(subtitle: &Release, video: &Release) -> bool {
    let group = subtitle.group.as_ref().zip(video.group.as_ref());
    group.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        || (subtitle.origin.is_some()
            && subtitle.origin == video.origin
            && subtitle.resolution.is_some()
            && subtitle.resolution == video.resolution)
}

fn other_episode(release: &Release, (season, episode): (Option<u32>, Option<u32>)) -> bool {
    let without = |listed: &[u16], wanted: Option<u32>| {
        wanted.is_some_and(|n| !listed.is_empty() && !listed.iter().any(|&l| u32::from(l) == n))
    };
    episode.is_some() && (without(&release.seasons, season) || without(&release.episodes, episode))
}

fn describes_sounds(name: &str) -> bool {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let words = format!(" {} ", words.join(" "));
    SOUND_WORDS
        .iter()
        .any(|word| words.contains(&format!(" {word} ")))
        || SOUND_TAGS.iter().any(|tag| lower.contains(tag))
}

/// To UTF-8. Old files do not say their encoding: the language tells the usual one.
fn decode(bytes: &[u8], language: &str) -> Result<String> {
    let refused = |what: &str| {
        Error::new(
            Code::SourceUnsupported,
            format!("the subtitles are {what}, not a text file"),
        )
    };
    if bytes.starts_with(&[0x1f, 0x8b]) || bytes.starts_with(b"PK\x03\x04") {
        return Err(refused("a compressed file"));
    }
    let with = |encoding: &'static Encoding, bytes: &[u8]| {
        encoding.decode_without_bom_handling(bytes).0.into_owned()
    };
    let text = if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        with(encoding, &bytes[bom..])
    } else if let Some(encoding) = utf16_without_bom(bytes) {
        with(encoding, bytes)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        text.to_owned()
    } else {
        with(old_encoding(language), bytes)
    };
    let start: String = text.trim_start().chars().take(14).collect();
    let start = start.to_ascii_lowercase();
    if start.starts_with("<!doctype html") || start.starts_with("<html") {
        return Err(refused("a web page"));
    }
    Ok(text)
}

/// Digits and spaces of the times give a zero in one byte out of two, always on the same side.
fn utf16_without_bom(bytes: &[u8]) -> Option<&'static Encoding> {
    let mut zeros = [0_usize; 2];
    for pair in bytes.as_chunks::<2>().0.iter().take(2048) {
        zeros[0] += usize::from(pair[0] == 0);
        zeros[1] += usize::from(pair[1] == 0);
    }
    let pairs = (bytes.len() / 2).min(2048);
    let mostly = |side: usize| zeros[side] > pairs / 5 && zeros[1 - side] * 10 < zeros[side];
    if mostly(1) {
        Some(encoding_rs::UTF_16LE)
    } else if mostly(0) {
        Some(encoding_rs::UTF_16BE)
    } else {
        None
    }
}

fn old_encoding(language: &str) -> &'static Encoding {
    match language.split('-').next().unwrap_or_default() {
        "pl" | "cs" | "sk" | "hu" | "sl" | "hr" | "ro" | "bs" => encoding_rs::WINDOWS_1250,
        "ru" | "uk" | "bg" | "sr" | "mk" => encoding_rs::WINDOWS_1251,
        "el" => encoding_rs::WINDOWS_1253,
        "tr" => encoding_rs::WINDOWS_1254,
        "he" => encoding_rs::WINDOWS_1255,
        "ar" | "fa" => encoding_rs::WINDOWS_1256,
        "lt" | "lv" | "et" => encoding_rs::WINDOWS_1257,
        "vi" => encoding_rs::WINDOWS_1258,
        "zh" => encoding_rs::GB18030,
        "ja" => encoding_rs::SHIFT_JIS,
        "ko" => encoding_rs::EUC_KR,
        "th" => encoding_rs::WINDOWS_874,
        _ => encoding_rs::WINDOWS_1252,
    }
}

struct Cue {
    start: u64,
    end: u64,
    top: bool,
    text: String,
}

/// From SRT or ASS. WebVTT is kept as it is.
fn to_vtt(text: &str) -> Result<String> {
    let text = text.trim_start();
    if text.starts_with("WEBVTT") {
        return Ok(text.to_owned());
    }
    let ass = text
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("[events]"));
    let mut cues = if ass { read_ass(text) } else { read_srt(text) };
    if cues.is_empty() {
        return Err(Error::new(
            Code::UpstreamInvalid,
            "no readable line in these subtitles",
        ));
    }
    cues.sort_by_key(|cue| cue.start);
    let clock = |ms: u64| {
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    let mut vtt = "WEBVTT\n".to_owned();
    for cue in cues {
        let place = if cue.top { " line:0" } else { "" };
        vtt += &format!(
            "\n{} --> {}{place}\n{}\n",
            clock(cue.start),
            clock(cue.end),
            cue.text
        );
    }
    Ok(vtt)
}

fn read_srt(text: &str) -> Vec<Cue> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    // A broken time still ends the cue before it. An arrow in a sentence does not.
    let is_time = |line: &str| {
        line.split_once("-->")
            .is_some_and(|(from, _)| from.starts_with(|c: char| c.is_ascii_digit()))
    };
    let is_counter = |line: &str| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit());
    let times: Vec<usize> = (0..lines.len()).filter(|&n| is_time(lines[n])).collect();
    let numbered = times
        .first()
        .is_some_and(|&n| n > 0 && is_counter(lines[n - 1]));
    let mut cues = Vec::new();
    for (place, &at) in times.iter().enumerate() {
        let next = times.get(place + 1);
        let mut body = &lines[at + 1..next.copied().unwrap_or(lines.len())];
        while body.last() == Some(&"") {
            body = &body[..body.len() - 1];
        }
        if numbered && next.is_some() && body.last().is_some_and(|line| is_counter(line)) {
            body = &body[..body.len() - 1];
        }
        let Some((from, to)) = lines[at].split_once("-->") else {
            continue;
        };
        // What follows the end time, such as `X1:40`, is dropped.
        let to = to.split(char::is_alphabetic).next().unwrap_or_default();
        cues.extend(cue(time(from), time(to), &body.join("\n"), false));
    }
    cues
}

fn read_ass(text: &str) -> Vec<Cue> {
    let mut events = false;
    let mut columns: Vec<String> = Vec::new();
    let mut cues = Vec::new();
    for line in text.lines().map(str::trim_start) {
        if line.starts_with('[') {
            events = line.trim_end().eq_ignore_ascii_case("[events]");
        } else if !events {
        } else if let Some(format) = line.strip_prefix("Format:") {
            columns = format.split(',').map(|c| c.trim().to_lowercase()).collect();
        } else if let Some(dialogue) = line.strip_prefix("Dialogue:") {
            // The text comes last: its commas are not columns.
            let values: Vec<&str> = dialogue.splitn(columns.len(), ',').collect();
            let value = |name: &str| values.get(columns.iter().position(|c| c == name)?).copied();
            let (Some(from), Some(to), Some(text)) = (value("start"), value("end"), value("text"))
            else {
                continue;
            };
            let text = text
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " ");
            cues.extend(cue(time(from), time(to), &text, true));
        }
    }
    cues
}

/// `None` when it cannot be shown.
fn cue(start: Option<u64>, end: Option<u64>, raw: &str, ass: bool) -> Option<Cue> {
    let (start, end) = (start?, end?);
    let mut marks = Marks::default();
    let lines: Vec<String> = raw
        .lines()
        .map(|line| clean(line, ass, &mut marks))
        .filter(|line| !line.trim().is_empty())
        .collect();
    (end > start && !marks.drawing && !lines.is_empty()).then(|| Cue {
        start,
        end,
        top: marks.top,
        text: lines.join("\n"),
    })
}

/// `01:02:03,456`, `02:03.45`, with any spaces, to milliseconds.
fn time(text: &str) -> Option<u64> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let (clock, fraction) = text.split_once([',', '.']).unwrap_or((&text, ""));
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) || !digits(fraction) {
        return None;
    }
    let mut seconds = 0;
    for part in parts {
        if part.len() > 3 || !digits(part) {
            return None;
        }
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    let ms: u64 = format!("{fraction:0<3}").get(..3)?.parse().ok()?;
    Some(seconds * 1000 + ms)
}

#[derive(Default)]
struct Marks {
    top: bool,
    /// ASS shapes: their coordinates are not words.
    drawing: bool,
}

/// Removes the styling that WebVTT does not know, and escapes what it would read as a tag.
fn clean(line: &str, ass: bool, marks: &mut Marks) -> String {
    let mut out = String::new();
    let mut rest = line;
    let end_of = |rest: &str, end: u8| rest.bytes().take(MAX_TAG).position(|b| b == end);
    let starts = |rest: &str, tag: &str| {
        rest.get(..tag.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(tag))
    };
    while let Some(c) = rest.chars().next() {
        if c == '{'
            && (ass || rest.starts_with("{\\"))
            && let Some(end) = end_of(rest, b'}')
        {
            let block = &rest[..end];
            marks.top |= block.contains("\\an8");
            marks.drawing |= block
                .split("\\p")
                .skip(1)
                .any(|after| after.starts_with(|c: char| matches!(c, '1'..='9')));
            rest = &rest[end + 1..];
            continue;
        }
        if c == '<' {
            if let Some(tag) = KEPT_TAGS.iter().find(|tag| starts(rest, tag)) {
                out += tag;
                rest = &rest[tag.len()..];
                continue;
            }
            if (starts(rest, "<font") || starts(rest, "</font"))
                && let Some(end) = end_of(rest, b'>')
            {
                rest = &rest[end + 1..];
                continue;
            }
            out += "&lt;";
        } else if c == '&' {
            out += "&amp;";
        } else {
            out.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    // Would be read as the times of another cue.
    out.replace("-->", "--&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTENCE: &str = "Où étais-tu ? Ça m'a manqué, garçon… « Noël »";

    #[test]
    fn languages_are_read_from_what_addons_write() {
        for (written, code) in [
            ("eng", "en"),
            ("fre", "fr"),
            ("FRA", "fr"),
            ("English", "en"),
            ("fr", "fr"),
            ("pob", "pt-BR"),
            ("pt-br", "pt-BR"),
            ("spa", "es"),
            ("spl", "es-419"),
            ("es-419", "es-419"),
            ("chi", "zh"),
            ("zho", "zh"),
            ("ger", "de"),
            ("deu", "de"),
            ("dut", "nl"),
            ("nld", "nl"),
            ("gre", "el"),
            ("ell", "el"),
            ("cze", "cs"),
            ("ces", "cs"),
            ("rum", "ro"),
            ("ron", "ro"),
            ("per", "fa"),
            ("fas", "fa"),
            ("scc", "sr"),
            ("srp", "sr"),
            (" Klingon ", "Klingon"),
            ("fr-forced", "fr-forced"),
        ] {
            assert_eq!(language(written), code, "{written}");
        }
    }

    #[test]
    fn every_usual_encoding_gives_the_same_french_sentence() {
        let utf16 = |to: fn(u16) -> [u8; 2], mark: &[u8]| {
            let text = format!("00:00:01,000 --> 00:00:02,000\r\n{SENTENCE}");
            let mut bytes = mark.to_vec();
            bytes.extend(text.encode_utf16().flat_map(to));
            bytes
        };
        let srt = format!("00:00:01,000 --> 00:00:02,000\r\n{SENTENCE}");
        let mut marked = vec![0xEF, 0xBB, 0xBF];
        marked.extend(srt.as_bytes());
        let old = encoding_rs::WINDOWS_1252.encode(&srt).0.into_owned();
        assert!(std::str::from_utf8(&old).is_err());
        for (name, bytes) in [
            ("utf-8", srt.as_bytes().to_vec()),
            ("utf-8 with mark", marked),
            ("windows-1252", old),
            ("utf-16le", utf16(u16::to_le_bytes, &[0xFF, 0xFE])),
            ("utf-16be", utf16(u16::to_be_bytes, &[0xFE, 0xFF])),
            ("utf-16le without mark", utf16(u16::to_le_bytes, &[])),
        ] {
            assert_eq!(decode(&bytes, "fr").unwrap(), srt, "{name}");
        }
    }

    #[test]
    fn the_language_says_the_old_encoding() {
        let russian = "Где ты был?";
        let bytes = encoding_rs::WINDOWS_1251.encode(russian).0.into_owned();
        assert_eq!(decode(&bytes, "ru").unwrap(), russian);
    }

    #[test]
    fn compressed_files_and_web_pages_are_refused() {
        for bytes in [
            &[0x1f, 0x8b, 8, 0][..],
            b"PK\x03\x04rest",
            b"\n<!DOCTYPE html><html>",
        ] {
            let error = decode(bytes, "en").unwrap_err();
            assert_eq!(error.code, Code::SourceUnsupported);
        }
    }

    #[test]
    fn srt_oddities_become_clean_webvtt() {
        let srt = "1\r\n00:00:01,000-->00:00:02.500 X1:10 Y1:20\r\n{\\an8}<font color=\"red\"><i>Top & <3</i></font>\r\n{\\fad(1,1)}a --> b {kept}\r\n\r\n2\r\n 00 : 03 , 000  -->  00:04,000 \r\n1984\r\n\r\n3\r\n00:0x:00,000 --> 00:00:09,000\r\nbroken\r\n4\r\n00:00:05,000 --> 00:00:06,000\r\nno blank line before\r\n5\r\n00:00:07,000 --> 00:00:08,000\r\nlast\r\n";
        assert_eq!(
            to_vtt(srt).unwrap(),
            "WEBVTT\n\n\
             00:00:01.000 --> 00:00:02.500 line:0\n<i>Top &amp; &lt;3</i>\na --&gt; b {kept}\n\n\
             00:00:03.000 --> 00:00:04.000\n1984\n\n\
             00:00:05.000 --> 00:00:06.000\nno blank line before\n\n\
             00:00:07.000 --> 00:00:08.000\nlast\n"
        );
        let bare = "00:01,000 --> 00:02,000\n42\n\n00:03,000 --> 00:04,000\nb\n";
        assert!(to_vtt(bare).unwrap().contains("\n42\n"), "no counters");
        for empty in ["", "hello", "00:00:02,000 --> 00:00:01,000\nbackwards"] {
            assert_eq!(to_vtt(empty).unwrap_err().code, Code::UpstreamInvalid);
        }
        assert_eq!(to_vtt("WEBVTT\n\nany <c>").unwrap(), "WEBVTT\n\nany <c>");
    }

    #[test]
    fn ass_lines_are_put_in_order_without_their_styles() {
        let ass = "[Script Info]\nTitle: x\n\n[Events]\n\
            Format: Layer, Start, End, Style, Text\n\
            Dialogue: 0,0:00:05.00,0:00:06.00,D,{\\pos(1,2)}Second\\Nline, with\\ha comma\n\
            Dialogue: 0,0:00:01.50,0:00:02.00,D,{\\b1}First <ok>\\n{note}\n\
            Dialogue: 0,0:00:03.00,0:00:04.00,D,{\\p1}m 0 0 l 10 10{\\p0}\n\
            Comment: 0,0:00:01.00,0:00:02.00,D,no\nDialogue: broken\n";
        assert_eq!(
            to_vtt(ass).unwrap(),
            "WEBVTT\n\n00:00:01.500 --> 00:00:02.000\nFirst &lt;ok>\n\n\
             00:00:05.000 --> 00:00:06.000\nSecond\nline, with a comma\n"
        );
    }

    #[test]
    fn sound_descriptions_are_tags_not_parts_of_words() {
        for name in [
            "English SDH",
            "movie.en.hi.srt",
            "French [HI]",
            "x (hi)",
            "en.cc.srt",
            "Hearing-Impaired",
            "Pour sourds et malentendants",
        ] {
            assert!(describes_sounds(name), "{name}");
        }
        for name in [
            "Hi Fidelity",
            "hi.srt",
            "Accent",
            "Hindi hi",
            "movie.hidden",
        ] {
            assert!(!describes_sounds(name), "{name}");
        }
    }

    #[test]
    fn the_same_release_and_the_same_episode_are_recognised() {
        let video = Release::parse("Show.S01E02.1080p.WEB-DL.x264-GRP.mkv");
        let parse = |name| Release::parse(without_suffixes(name));
        assert!(same_release(&parse("Show.720p.HDTV-grp.en.srt"), &video));
        assert!(same_release(&parse("Show 1080p WEB-DL"), &video));
        assert!(!same_release(&parse("Show.720p.WEB-DL.srt"), &video));
        assert!(!same_release(&parse("English"), &video));
        let wanted = (Some(1), Some(2));
        assert!(other_episode(&parse("Show.S01E03.srt"), wanted));
        assert!(other_episode(&parse("Show.S02E02.srt"), wanted));
        assert!(!other_episode(&parse("Show.S01E02.srt"), wanted));
        assert!(!other_episode(&parse("English"), wanted));
    }

    #[test]
    fn preferred_languages_come_first_and_the_exact_region_before_the_others() {
        let wanted = ["fr-CA".to_owned(), "en".to_owned()];
        let mut languages = ["de", "en-GB", "fr-FR", "en", "fr", "fr-CA"];
        languages.sort_by_key(|l| language_rank(l, &wanted));
        assert_eq!(languages, ["fr-CA", "fr", "fr-FR", "en", "en-GB", "de"]);
    }
}
