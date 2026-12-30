// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridStreamPresentation.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/streams/FilenameEpisodeMatcher.kt

//! Quality facts read out of video release names. Names are untrusted input.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Release {
    pub resolution: Option<u16>,
    pub origin: Option<Origin>,
    pub hdr: Vec<Hdr>,
    pub ten_bit: bool,
    pub codec: Option<Codec>,
    pub audio: Vec<Audio>,
    pub channels: Option<Channels>,
    pub languages: Vec<Language>,
    pub size_bytes: Option<u64>,
    pub seasons: Vec<u16>,
    /// Empty with non-empty `seasons` means a whole season pack.
    pub episodes: Vec<u16>,
    pub three_d: bool,
    pub group: Option<String>,
}

/// Declared best to worst.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    BlurayRemux,
    Bluray,
    WebDl,
    Webrip,
    Hdrip,
    Dvdrip,
    Hdtv,
    Screener,
    Telecine,
    Telesync,
    Cam,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Hdr {
    DolbyVision,
    Hdr10Plus,
    Hdr10,
    Hdr,
    Hlg,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    Av1,
    Hevc,
    H264,
    Vp9,
    Vc1,
    Mpeg2,
    Xvid,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Audio {
    Atmos,
    TrueHd,
    DtsX,
    DtsHdMa,
    DtsHd,
    Dts,
    Flac,
    Pcm,
    DdPlus,
    Dd,
    Opus,
    Aac,
    Mp3,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Channels {
    Mono,
    Stereo,
    Surround51,
    Surround61,
    Surround71,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Vff,
    TrueFrench,
    Vfi,
    Vf2,
    Vfq,
    French,
    Multi,
    Vostfr,
    Vo,
    English,
    Spanish,
    Italian,
    German,
    Portuguese,
    Japanese,
    Korean,
    Chinese,
    Hindi,
    Russian,
    Arabic,
    Turkish,
    Polish,
    Dutch,
    Ukrainian,
}

impl Language {
    /// Language and region, when it names one.
    pub fn code(self) -> Option<(&'static str, Option<&'static str>)> {
        Some(match self {
            Language::Vff | Language::TrueFrench => ("fr", Some("FR")),
            Language::Vfq => ("fr", Some("CA")),
            Language::Vfi | Language::Vf2 | Language::French => ("fr", None),
            Language::English => ("en", None),
            Language::Spanish => ("es", None),
            Language::Italian => ("it", None),
            Language::German => ("de", None),
            Language::Portuguese => ("pt", None),
            Language::Japanese => ("ja", None),
            Language::Korean => ("ko", None),
            Language::Chinese => ("zh", None),
            Language::Hindi => ("hi", None),
            Language::Russian => ("ru", None),
            Language::Arabic => ("ar", None),
            Language::Turkish => ("tr", None),
            Language::Polish => ("pl", None),
            Language::Dutch => ("nl", None),
            Language::Ukrainian => ("uk", None),
            Language::Multi | Language::Vostfr | Language::Vo => return None,
        })
    }
}

#[derive(Clone, Copy)]
enum Tag {
    Origin(Origin),
    Hdr(Hdr),
    Codec(Codec),
    Audio(Audio),
    Channels(Channels),
    Lang(Language),
    TenBit,
    ThreeD,
    /// Consumes words so they are not read on their own ("ENG SUBS" is not English audio).
    Ignore,
}

#[derive(Clone, Copy)]
struct Entry {
    tag: Tag,
    /// Also a plain title word: only trusted after the end of the title.
    weak: bool,
    /// Never a title word: read wherever it is.
    marker: bool,
}

/// (tag, phrases that are never title words, ordinary phrases, weak phrases); phrases split by `|`.
type Row = (Tag, &'static str, &'static str, &'static str);

const TABLE: &[Row] = {
    use self::Audio as A;
    use self::Channels as Ch;
    use self::Codec as C;
    use self::Language as L;
    use self::Origin as O;
    use Tag::{Audio, Channels, Codec, Hdr, Ignore, Lang, Origin, TenBit, ThreeD};
    &[
        (
            Origin(O::BlurayRemux),
            "remux|bdremux|bd remux|bluray remux|blu ray remux",
            "",
            "",
        ),
        (
            Origin(O::Bluray),
            "bluray|blu ray|bdmux|uhdbdrip|bd25|bd50|bdrip|bd rip|brrip|br rip|bdlight|hdlight|4klight|bluray rip",
            "mhd",
            "bd",
        ),
        (
            Origin(O::WebDl),
            "web dl|webdl|web dlrip|webdlrip",
            "",
            "web",
        ),
        (Origin(O::Webrip), "webrip|web rip", "", ""),
        (Origin(O::Hdrip), "hdrip|hd rip|hcrip", "", ""),
        (
            Origin(O::Dvdrip),
            "dvdrip|dvd rip|dvdr|dvd r|dvd5|dvd9|dvd remux|full dvd|dvd5 remux|dvd9 remux",
            "",
            "dvd",
        ),
        (
            Origin(O::Hdtv),
            "hdtv|hdtvrip|tvrip|tv rip|pdtv|satrip|sat rip|dsr|dsrip",
            "",
            "",
        ),
        (
            Origin(O::Screener),
            "dvdscr|dvd scr|dvdscreener|dvd screener|bdscr|webscreener|web screener|webscr",
            "",
            "scr|screener",
        ),
        (Origin(O::Telecine), "hdtc|hd tc|telecine", "", "tc"),
        (Origin(O::Telesync), "hdts|hd ts|telesync|tsrip", "", "ts"),
        (
            Origin(O::Cam),
            "camrip|camhd|cam rip|hdcam|hd cam|predvd|pre dvd",
            "",
            "cam",
        ),
        (
            Hdr(self::Hdr::DolbyVision),
            "dolby vision|dolbyvision|dovi",
            "",
            "dv",
        ),
        (
            Hdr(self::Hdr::Hdr10Plus),
            "",
            "hdr10+|hdr10plus|hdr10 plus|hdr10p",
            "",
        ),
        (Hdr(self::Hdr::Hdr10), "", "hdr10|hdr 10", ""),
        (Hdr(self::Hdr::Hdr), "", "hdr", ""),
        (Hdr(self::Hdr::Hlg), "", "hlg", ""),
        (Ignore, "", "fhd", ""),
        (TenBit, "", "10b|10bit|10bits|10 bit|10 bits|hi10|hi10p", ""),
        (ThreeD, "", "hsbs|h sbs|half sbs|h ou|half ou", "3d|sbs"),
        (Codec(C::Av1), "", "av1", ""),
        (
            Codec(C::Hevc),
            "x265|h265",
            "hevc10|hevc10bit|hevc|h 265|x 265",
            "",
        ),
        (Codec(C::H264), "x264|h264", "avc|h 264|x 264", ""),
        (Codec(C::Vp9), "", "vp9", ""),
        (Codec(C::Vc1), "", "vc1|vc 1", ""),
        (Codec(C::Mpeg2), "", "mpeg2|mpeg 2", ""),
        (Codec(C::Xvid), "xvid|divx", "", ""),
        (Audio(A::Atmos), "", "atmos", ""),
        (Audio(A::TrueHd), "", "truehd|true hd", ""),
        (Audio(A::DtsX), "", "dtsx|dts x", ""),
        (
            Audio(A::DtsHdMa),
            "",
            "dts hd ma|dts hd master|dtshd ma|dtshdma|dts hdma|dts ma|dtsma",
            "",
        ),
        (
            Audio(A::DtsHd),
            "",
            "dts hd|dts hr|dtshd|dts hdhr|dts hd hra",
            "",
        ),
        (Audio(A::Dts), "", "dts|dtsex|dtses", ""),
        (Audio(A::Flac), "", "flac", ""),
        (Audio(A::Pcm), "", "pcm|lpcm", ""),
        (
            Audio(A::DdPlus),
            "",
            "dd+|ddp|ddpa|eac3|eac 3|e ac3|e ac 3|ddplus|dd plus|dolby digital plus",
            "",
        ),
        (Audio(A::Dd), "", "dd|ac3|ac 3|ac3d|dolby digital", ""),
        (Audio(A::Opus), "", "", "opus"),
        (Audio(A::Aac), "", "aac", ""),
        (Audio(A::Mp3), "", "mp3", ""),
        (Channels(Ch::Mono), "", "1 0|1ch", "mono"),
        (Channels(Ch::Stereo), "", "2 0|2ch|2 0ch", "stereo"),
        (Channels(Ch::Surround51), "", "5 1|5 1ch|6ch", ""),
        (Channels(Ch::Surround61), "", "6 1|6 1ch|7ch", ""),
        (Channels(Ch::Surround71), "", "7 1|7 1ch|8ch", ""),
        (Lang(L::Vff), "", "vff|french france", ""),
        (Lang(L::TrueFrench), "truefrench", "true french", ""),
        (Lang(L::Vfi), "", "vfi", ""),
        (Lang(L::Vf2), "", "vf2", ""),
        (Lang(L::Vfq), "", "vfq", "vq|quebec|québec"),
        (Lang(L::French), "", "vf|fre|fra", "french|français|fr"),
        (
            Lang(L::Multi),
            "",
            "multi|dual audio|triple audio|multi audio|multilang",
            "dual",
        ),
        (
            Lang(L::Vostfr),
            "vostfr|subfrench",
            "stfr|vost fr|sub french|subs french|french sub|french subs|french subbed|sub fr|subs fr",
            "",
        ),
        (Lang(L::Vo), "", "vost", "vo"),
        (Lang(L::English), "", "eng", "english|ingles|inglés"),
        (
            Lang(L::Spanish),
            "",
            "esp",
            "spanish|español|espanol|castellano|latino|spa",
        ),
        (Lang(L::Italian), "", "ita", "italian"),
        (Lang(L::German), "", "deu", "german|deutsch|ger"),
        (Lang(L::Portuguese), "", "pt br|dublado", "portuguese|por"),
        (Lang(L::Japanese), "", "jpn", "japanese|jap"),
        (Lang(L::Korean), "", "kor", "korean"),
        (
            Lang(L::Chinese),
            "",
            "chn|chs|cht",
            "chinese|mandarin|cantonese|chi",
        ),
        (Lang(L::Hindi), "", "", "hindi|hin"),
        // Those who speak over a film in Russian sign the file.
        (
            Lang(L::Russian),
            "lostfilm|newstudio|novafilm|coldfilm|hdrezka|alexfilm|baibako|jaskier",
            "rus",
            "russian",
        ),
        (Lang(L::Arabic), "", "", "arabic|ara"),
        (Lang(L::Turkish), "", "", "turkish|tur"),
        (Lang(L::Polish), "", "pldub", "polish|polski|pl|pol"),
        (Lang(L::Dutch), "", "nld", "dutch|flemish|nl"),
        (Lang(L::Ukrainian), "", "ukr", "ukrainian"),
        (
            Ignore,
            "",
            "eng sub|eng subs|eng subbed|english subs|english subbed|multi sub|multi subs|multisub|multisubs",
            "",
        ),
    ]
};

static PHRASES: LazyLock<HashMap<&'static str, Entry>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for &(tag, markers, plain, weak) in TABLE {
        for (list, weak, marker) in [
            (markers, false, true),
            (plain, false, false),
            (weak, true, false),
        ] {
            for phrase in list.split('|').filter(|p| !p.is_empty()) {
                map.insert(phrase, Entry { tag, weak, marker });
            }
        }
    }
    map
});

const MAX_PHRASE_WORDS: usize = 3;
const MAX_RANGE: u16 = 200;
const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "avi", "m4v", "ts", "m2ts", "mov", "wmv", "iso", "srt",
];
/// Words that may carry the first channel digit glued to them ("DDP5.1", "AAC2.0").
const CHANNEL_PREFIXES: &[&str] = &[
    "dd", "dd+", "ddp", "aac", "ac3", "eac3", "dts", "truehd", "flac", "pcm", "lpcm", "opus", "ma",
    "hd", "atmos",
];

// The patterns are constants covered by the tests.
#[allow(clippy::expect_used)]
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant pattern")
}

static SIZE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)([0-9]+(?:[.,][0-9]+)?)\s*(gib|mib|tib|gb|go|mb|mo|tb)\b"));

/// "12.3 GB", "1,4 Go", "700 Mo", "4.2GiB".
pub fn parse_size(text: &str) -> Option<u64> {
    SIZE.captures_iter(text).find_map(|found| {
        let number = found.get(1)?;
        if text[..number.start()]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            return None;
        }
        let unit: u64 = match found.get(2)?.as_str().to_ascii_lowercase().as_str() {
            "gib" => 1 << 30,
            "mib" => 1 << 20,
            "tib" => 1 << 40,
            "gb" | "go" => 1_000_000_000,
            "mb" | "mo" => 1_000_000,
            _ => 1_000_000_000_000,
        };
        let value: f64 = number.as_str().replace(',', ".").parse().ok()?;
        Some((value * unit as f64).round() as u64)
    })
}

struct Token {
    text: String,
    /// What separates this token from the previous one.
    sep: String,
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut word = String::new();
    let mut sep = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        let plus = c == '+' && (word == "dd" || word == "hdr10");
        // "1280*720"
        let times = matches!(c, '*' | '×') && number(&word, 4).is_some();
        if c.is_alphanumeric() || plus || times {
            word.push(if times { 'x' } else { c });
            if plus {
                push_token(&mut tokens, &mut word, &mut sep);
            }
        } else {
            push_token(&mut tokens, &mut word, &mut sep);
            sep.push(c);
        }
    }
    push_token(&mut tokens, &mut word, &mut sep);
    split_glued_words(tokens)
}

fn push_token(tokens: &mut Vec<Token>, word: &mut String, sep: &mut String) {
    if !word.is_empty() {
        tokens.push(Token {
            text: std::mem::take(word),
            sep: std::mem::take(sep),
        });
    }
}

fn split_glued_words(tokens: Vec<Token>) -> Vec<Token> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut iter = tokens.into_iter().peekable();
    while let Some(mut token) = iter.next() {
        // "FLACx3", "5.1x2": a track count.
        if let Some((head, count)) = token.text.split_once('x')
            && number(count, 1).is_some()
            && matches!(head, "0" | "1" | "ac3" | "aac" | "dts" | "flac")
        {
            token.text.truncate(head.len());
        }
        // "5xRus": that many voices in one language.
        if let Some((count, language)) = token.text.split_once('x')
            && number(count, 1).is_some()
            && matches!(language, "rus" | "ukr" | "eng")
        {
            token.text = language.to_owned();
        }
        // "Bluray720p"
        if let Some(rest) = token.text.strip_prefix("bluray")
            && explicit_resolution(rest).is_some()
        {
            let rest = rest.to_owned();
            token.text.truncate("bluray".len());
            out.push(token);
            token = Token {
                text: rest,
                sep: String::new(),
            };
        }
        // "HDTVh.264"
        if token.text == "hdtvh" {
            token.text.pop();
            out.push(token);
            token = Token {
                text: "h".to_owned(),
                sep: String::new(),
            };
        }
        let lfe = iter.peek().is_some_and(|next| {
            matches!(next.sep.as_str(), "." | " ")
                && (next.text.starts_with("0x")
                    || next.text.starts_with("1x")
                    || matches!(next.text.as_str(), "0" | "1"))
        });
        let digit = token.text.chars().next_back().filter(char::is_ascii_digit);
        if let (true, Some(digit)) = (lfe, digit) {
            let head = &token.text[..token.text.len() - 1];
            if CHANNEL_PREFIXES.contains(&head) {
                token.text.truncate(head.len());
                out.push(token);
                token = Token {
                    text: digit.to_string(),
                    sep: String::new(),
                };
            }
        }
        out.push(token);
    }
    out
}

fn number(text: &str, max_digits: usize) -> Option<u16> {
    let digits = !text.is_empty() && text.len() <= max_digits;
    (digits && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn explicit_resolution(token: &str) -> Option<u16> {
    // The Russian letter that looks like a "p" too.
    if let Some(height) = token.strip_suffix(['p', 'i', 'р'])
        && !height.contains(['x', '×'])
    {
        return number(height, 4)
            .filter(|h| [4320, 2160, 1440, 1080, 720, 576, 480, 360].contains(h));
    }
    let (width, height) = token
        .strip_suffix('p')
        .unwrap_or(token)
        .split_once(['x', '×'])?;
    let (width, height) = (number(width, 4)?, number(height, 4)?);
    match (width, height) {
        (7600..=8192, 3200..=4608) => Some(4320),
        (3800..=4096, 800..=2304) => Some(2160),
        (2500..=2560, 1000..=1600) => Some(1440),
        (1800..=1920, 700..=1200) => Some(1080),
        (1200..=1280, 500..=960) => Some(720),
        (600..=1024, 576 | 480 | 360) => Some(height),
        _ => None,
    }
}

/// "[BD 720]": only right after where the video comes from, a title can hold such a number.
fn bare_resolution(origin: &str, height: &str) -> Option<u16> {
    let known = ["bd", "bdrip", "bluray", "web", "webrip", "hdtv"].contains(&origin);
    match height {
        "720" if known => Some(720),
        "1080" if known => Some(1080),
        _ => None,
    }
}

fn implied_resolution(token: &str) -> Option<u16> {
    match token {
        "8k" => Some(4320),
        "4k" | "uhd" | "4klight" => Some(2160),
        _ => None,
    }
}

/// `s01`, `s01e02`, `s01e01e02` -> season and episodes.
fn season_token(token: &str) -> Option<(u16, Vec<u16>)> {
    let rest = token.strip_prefix('s')?;
    let mut parts = rest.split('e');
    let season_text = parts.next()?;
    let season = number(season_text, 4)?;
    let episodes: Vec<u16> = parts
        .map(|p| number(p.strip_prefix('p').unwrap_or(p), 4)) // "S01EP01"
        .collect::<Option<_>>()?;
    // A bare "s2019" is too odd to be a season.
    (season_text.len() <= 2 || !episodes.is_empty()).then_some((season, episodes))
}

/// `1x05`.
fn cross_token(token: &str) -> Option<(u16, u16)> {
    let (season, episode) = token.split_once('x')?;
    if episode.len() < 2 {
        return None;
    }
    Some((number(season, 2)?, number(episode, 3)?))
}

fn episode_token(token: &str) -> Option<u16> {
    let rest = token
        .strip_prefix("ep")
        .or_else(|| token.strip_prefix('e'))?;
    number(rest, 4).filter(|_| rest.len() >= 2)
}

/// "E1" right after a season, where one digit is not ambiguous.
fn short_episode_token(token: &str) -> Option<u16> {
    number(token.strip_prefix('e')?, 4)
}

/// "S3 - 15", "S03 - Part 1 - 13": the spaced number after a season is an episode.
fn dashed_episode(tokens: &[Token], mut i: usize) -> Option<(u16, usize)> {
    if tokens.get(i + 1).is_some_and(|t| t.text == "part") {
        i += 2;
    }
    let next = tokens.get(i + 1)?;
    let spaced = next.sep.starts_with(' ') && next.sep.trim() == "-";
    let episode = number(&next.text, 3).filter(|_| spaced && next.text.len() >= 2)?;
    Some((episode, i + 1))
}

fn add_range(list: &mut Vec<u16>, to: u16) {
    match list.last() {
        Some(&from) if to > from && to - from <= MAX_RANGE => list.extend(from + 1..=to),
        _ => list.push(to),
    }
}

/// Fills seasons and episodes, returns the index of the first marker.
fn read_episodes(tokens: &[Token], release: &mut Release) -> Option<usize> {
    let mut first = None;
    let mut i = 0;
    while i < tokens.len() {
        let start = i;
        let word = tokens[i].text.as_str();
        if let Some((season, episodes)) = season_token(word) {
            release.seasons.push(season);
            release.episodes.extend(episodes);
            // "S01E01-S01E03", "S01-S03", "S01-03"
            while let Some(next) = tokens.get(i + 1) {
                let dash = next.sep.trim() == "-";
                if let Some((season, episodes)) = season_token(&next.text).filter(|_| dash) {
                    if episodes.is_empty() {
                        add_range(&mut release.seasons, season);
                    } else {
                        release.seasons.push(season);
                        episodes
                            .into_iter()
                            .for_each(|e| add_range(&mut release.episodes, e));
                    }
                } else if let Some(n) = number(&next.text, 2)
                    .filter(|&n| release.episodes.is_empty() && next.sep == "-" && n > season)
                {
                    add_range(&mut release.seasons, n);
                } else {
                    break;
                }
                i += 1;
            }
            if release.episodes.is_empty()
                && let Some((episode, end)) = dashed_episode(tokens, i)
            {
                release.episodes.push(episode);
                i = end;
            }
        } else if let Some((season, episode)) = cross_token(word) {
            release.seasons.push(season);
            release.episodes.push(episode);
        } else if matches!(
            word,
            "season" | "seasons" | "saison" | "saisons" | "temporada" | "stagione" | "staffel"
        ) {
            i = read_season_words(tokens, i, &mut release.seasons);
            if i == start {
                i += 1;
                continue;
            }
        } else if let Some(season) = ["saison", "season"]
            .iter()
            .find_map(|k| number(word.strip_prefix(k)?, 2))
        {
            release.seasons.push(season);
        } else if let Some(episode) = episode_token(word)
            .or_else(|| short_episode_token(word).filter(|_| !release.seasons.is_empty()))
        {
            release.episodes.push(episode);
        } else if word == "cap"
            && let Some(n) = tokens.get(i + 1).and_then(|t| number(&t.text, 4))
            && n > 100
        {
            // Spanish "Cap.206": season 2, episode 6.
            release.seasons.push(n / 100);
            release.episodes.push(n % 100);
            i += 1;
        } else if matches!(word, "episode" | "episodes" | "épisode" | "ep")
            && let Some(episode) = tokens.get(i + 1).and_then(|t| number(&t.text, 4))
            // "Star Wars Episode 1 (1999)" is a movie.
            && (!release.seasons.is_empty() || !tokens[i + 2..].iter().any(|t| is_year(&t.text)))
        {
            release.episodes.push(episode);
            i += 1;
        } else {
            i += 1;
            continue;
        }
        first.get_or_insert(start);
        // "E01-E03", "E01E02", "E01-03"
        while !release.episodes.is_empty()
            && let Some(next) = tokens.get(i + 1)
        {
            let dash = next.sep == "-";
            if let Some(episode) =
                episode_token(&next.text).or_else(|| short_episode_token(&next.text))
            {
                if next.sep.contains('-') {
                    add_range(&mut release.episodes, episode);
                } else {
                    release.episodes.push(episode);
                }
            } else if let Some(n) = number(&next.text, 3).filter(|&n| {
                let last = release.episodes.last().copied().unwrap_or(0);
                // "E01-03", or "E21.22" when the numbers follow each other.
                let listed = next.sep == "." && Some(n) == last.checked_add(1);
                next.text.len() >= 2 && (dash && last < n || listed)
            }) {
                add_range(&mut release.episodes, n);
            } else {
                break;
            }
            i += 1;
        }
        i += 1;
    }
    release.seasons.sort_unstable();
    release.seasons.dedup();
    release.episodes.sort_unstable();
    release.episodes.dedup();
    first
}

/// "Saison 2", "Seasons 1-3", "Saison 1 à 3", "Season 1, 2 & 3". Returns the last index used.
fn read_season_words(tokens: &[Token], keyword: usize, seasons: &mut Vec<u16>) -> usize {
    let season_at = |i: usize| tokens.get(i).and_then(|t| number(&t.text, 2));
    let Some(first) = season_at(keyword + 1) else {
        return keyword;
    };
    seasons.push(first);
    let mut i = keyword + 1;
    while let Some(next) = tokens.get(i + 1) {
        let after_word = season_at(i + 2);
        if let (true, Some(n)) = (
            matches!(next.text.as_str(), "to" | "a" | "à" | "au"),
            after_word,
        ) {
            add_range(seasons, n);
            i += 2;
        } else if let (true, Some(n)) = (matches!(next.text.as_str(), "and" | "et"), after_word) {
            seasons.push(n);
            i += 2;
        } else if let Some(n) = season_at(i + 1) {
            if tokens
                .get(i + 2)
                .is_some_and(|t| matches!(t.text.as_str(), "and" | "et"))
            {
                seasons.push(n);
                i += 1;
                continue;
            }
            match next.sep.trim() {
                "-" => add_range(seasons, n),
                "," | ", " | "&" | "+" => seasons.push(n),
                _ => break,
            }
            i += 1;
        } else if let Some((season, _)) =
            season_token(&next.text).filter(|_| next.sep.trim() == "-")
        {
            add_range(seasons, season);
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn is_year(token: &str) -> bool {
    number(token, 4).is_some_and(|n| token.len() == 4 && (1900..=2099).contains(&n))
}

fn flag_language(code: (char, char)) -> Option<Language> {
    use self::Language as L;
    // Regional indicator symbols, as pairs of the letters they stand for.
    let letter = |c: char| char::from_u32(u32::from(c).wrapping_sub(0x1F1E6) + u32::from('a'));
    Some(match (letter(code.0)?, letter(code.1)?) {
        ('f', 'r') => L::French,
        ('g', 'b') | ('u', 's') => L::English,
        ('e', 's') | ('m', 'x') => L::Spanish,
        ('i', 't') => L::Italian,
        ('d', 'e') => L::German,
        ('p', 't') | ('b', 'r') => L::Portuguese,
        ('j', 'p') => L::Japanese,
        ('k', 'r') => L::Korean,
        ('c', 'n') | ('t', 'w') | ('h', 'k') => L::Chinese,
        ('i', 'n') => L::Hindi,
        ('r', 'u') => L::Russian,
        ('s', 'a') => L::Arabic,
        ('t', 'r') => L::Turkish,
        ('p', 'l') => L::Polish,
        ('n', 'l') => L::Dutch,
        ('u', 'a') => L::Ukrainian,
        _ => return None,
    })
}

/// A name in Russian or Ukrainian letters: so is the voice. One letter alone is a `p` typed on another
/// keyboard.
fn written_in(text: &str) -> Option<Language> {
    let ukrainian = |c: char| "іїєґІЇЄҐ".contains(c);
    let letter = |c: char| ('А'..='я').contains(&c) || ukrainian(c);
    let mut words = text.split(|c: char| !letter(c));
    words
        .any(|word| word.chars().count() > 2)
        .then(|| match text.contains(ukrainian) {
            true => Language::Ukrainian,
            false => Language::Russian,
        })
}

fn read_flags(text: &str, languages: &mut Vec<Language>) {
    let mut pending = None;
    for c in text.chars() {
        if !('\u{1F1E6}'..='\u{1F1FF}').contains(&c) {
            pending = None;
        } else if let Some(first) = pending.take() {
            languages.extend(flag_language((first, c)));
        } else {
            pending = Some(c);
        }
    }
}

/// Longest phrase starting at `i`, with its length in tokens.
fn lookup(tokens: &[Token], i: usize, buffer: &mut String) -> Option<(Entry, usize)> {
    let mut found = None;
    buffer.clear();
    for (n, token) in tokens[i..].iter().take(MAX_PHRASE_WORDS).enumerate() {
        if n > 0 {
            buffer.push(' ');
        }
        buffer.push_str(&token.text);
        if let Some(&entry) = PHRASES.get(buffer.as_str()) {
            found = Some((entry, n + 1));
        }
    }
    found
}

/// Length of the known tag ending just before `end`; the first token is always title.
fn tag_before(tokens: &[Token], end: usize, buffer: &mut String) -> Option<usize> {
    (1..=MAX_PHRASE_WORDS.min(end.saturating_sub(1)))
        .find(|&n| lookup(tokens, end - n, buffer).is_some_and(|(_, length)| length == n))
}

/// The release group after the last dash, once extension and [tags] are gone.
fn read_group(name: &str) -> Option<String> {
    let mut rest = name.trim_end();
    loop {
        let open = match rest.chars().next_back() {
            Some(']') => '[',
            Some(')') => '(',
            _ => break,
        };
        rest = rest[..rest.rfind(open)?].trim_end();
    }
    let (before, group) = rest.rsplit_once('-')?;
    let word = group.to_lowercase();
    let plain = (2..=20).contains(&group.len())
        && group.chars().all(|c| c.is_ascii_alphanumeric())
        && !group.bytes().all(|b| b.is_ascii_digit());
    if !plain
        || PHRASES.contains_key(word.as_str())
        || season_token(&word).is_some()
        || episode_token(&word).is_some()
        || explicit_resolution(&word).is_some()
    {
        return None;
    }
    // "WEB-DL", "DTS-HD", "Blu-ray" end with a dash but no group.
    let previous = tokenize(before).pop()?.text;
    (!PHRASES.contains_key(format!("{previous} {word}").as_str())).then(|| group.to_owned())
}

fn strip_extension(name: &str) -> &str {
    match name.trim().rsplit_once('.') {
        Some((stem, ext)) if VIDEO_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) => stem,
        _ => name.trim(),
    }
}

fn parse_segment(text: &str) -> Release {
    let text = strip_extension(text);
    let tokens = tokenize(text);
    let mut release = Release {
        size_bytes: parse_size(text),
        ..Release::default()
    };

    let explicit = tokens.iter().find_map(|t| explicit_resolution(&t.text));
    release.resolution = explicit
        .or_else(|| tokens.iter().find_map(|t| implied_resolution(&t.text)))
        .or_else(|| {
            tokens
                .windows(2)
                .find_map(|two| bare_resolution(&two[0].text, &two[1].text))
        });

    let mut buffer = String::new();
    let marker = read_episodes(&tokens, &mut release);
    let found = (0..tokens.len()).find(|&i| {
        let word = tokens[i].text.as_str();
        Some(i) == marker
            || (i > 0 && is_year(word))
            || explicit_resolution(word).is_some()
            || implied_resolution(word).is_some()
    });
    // Without a year, episode or resolution the whole name is read, and plain title
    // words are only trusted from the first unambiguous technical word on.
    let anchor = found
        .or_else(|| {
            (0..tokens.len())
                .find(|&i| lookup(&tokens, i, &mut buffer).is_some_and(|(entry, _)| entry.marker))
        })
        .map(|mut end| {
            // "Title.FRENCH.1080p": tags glued before a technical word are not the title.
            if Some(end) != marker && !is_year(&tokens[end].text) {
                while let Some(length) = tag_before(&tokens, end, &mut buffer) {
                    end -= length;
                }
            }
            end
        });
    let title_end = found.and(anchor);

    let mut origins = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let Some((entry, length)) = lookup(&tokens, i, &mut buffer) else {
            i += 1;
            continue;
        };
        let in_title = anchor.is_none_or(|end| i < end);
        i += length;
        // Unambiguous words and codecs count even when written before the title ends.
        let anywhere = entry.marker || matches!(entry.tag, Tag::Codec(_));
        if in_title && (entry.weak || (title_end.is_some() && !anywhere)) {
            continue;
        }
        match entry.tag {
            Tag::Origin(origin) => origins.push(origin),
            Tag::Hdr(hdr) => release.hdr.push(hdr),
            Tag::Codec(codec) => {
                release.codec.get_or_insert(codec);
            }
            Tag::Audio(audio) => release.audio.push(audio),
            Tag::Channels(channels) => release.channels = release.channels.max(Some(channels)),
            Tag::Lang(language) => release.languages.push(language),
            Tag::TenBit => release.ten_bit = true,
            Tag::ThreeD => release.three_d = true,
            Tag::Ignore => {}
        }
    }
    // A camera or screener copy stays one, whatever else the name claims.
    release.origin = origins
        .iter()
        .copied()
        .max()
        .filter(|&worst| worst >= Origin::Screener)
        .or_else(|| origins.iter().copied().min());

    read_flags(text, &mut release.languages);
    release.languages.extend(written_in(text));
    release.languages.sort_unstable();
    release.languages.dedup();
    release.hdr.sort_unstable();
    release.hdr.dedup();
    release.audio.sort_unstable();
    release.audio.dedup();
    // Only the most specific of a family: the enum is declared most specific first.
    for family in [
        &[Audio::DtsX, Audio::DtsHdMa, Audio::DtsHd, Audio::Dts][..],
        &[Audio::DdPlus, Audio::Dd][..],
    ] {
        if let Some(&best) = release.audio.iter().find(|a| family.contains(a)) {
            release.audio.retain(|a| *a == best || !family.contains(a));
        }
    }
    if anchor.is_some() {
        release.group = read_group(text);
    }
    release
}

impl Release {
    /// One release or file name. With a folder path, the file name wins and folders fill the gaps.
    pub fn parse(name: &str) -> Release {
        // "(VF / VOSTFR)" or "Ukr/Tur" are not folders: only a file path ends in an extension.
        if strip_extension(name) == name.trim() {
            return parse_segment(name);
        }
        let mut segments = name.rsplit(['/', '\\']).filter(|s| !s.trim().is_empty());
        let mut release = segments.next().map(parse_segment).unwrap_or_default();
        for folder in segments {
            let other = parse_segment(folder);
            if release.languages.is_empty() {
                release.languages.clone_from(&other.languages);
            }
            release.fill(other);
        }
        release
    }

    /// Merges what an addon says about one stream: filename, then stream name, then description.
    pub fn from_texts(
        filename: Option<&str>,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Release {
        let mut release = filename.map(Release::parse).unwrap_or_default();
        if let Some(name) = name {
            let other = parse_segment(name);
            release.languages.extend_from_slice(&other.languages);
            release.languages.sort_unstable();
            release.languages.dedup();
            release.fill(other);
        }
        if let Some(description) = description {
            // Not `parse`: a description's "/" separates words, it is not a folder.
            let other = parse_segment(description);
            if release.languages.is_empty() {
                release.languages.clone_from(&other.languages);
            }
            release.fill(other);
        }
        release
    }

    /// Fills the fields still empty; languages are merged by the caller.
    fn fill(&mut self, other: Release) {
        // Episodes from a later text must not turn a season pack into a single episode.
        if self.seasons.is_empty() {
            self.seasons = other.seasons;
            if self.episodes.is_empty() {
                self.episodes = other.episodes;
            }
        }
        self.resolution = self.resolution.or(other.resolution);
        self.origin = self.origin.or(other.origin);
        self.codec = self.codec.or(other.codec);
        self.channels = self.channels.or(other.channels);
        self.size_bytes = self.size_bytes.or(other.size_bytes);
        self.group = self.group.take().or(other.group);
        self.ten_bit |= other.ten_bit;
        self.three_d |= other.three_d;
        if self.hdr.is_empty() {
            self.hdr = other.hdr;
        }
        if self.audio.is_empty() {
            self.audio = other.audio;
        }
    }

    /// True when the release contains this episode. Absolute-numbered files count as season 1.
    pub fn covers(&self, season: u16, episode: u16) -> bool {
        let listed = self.episodes.contains(&episode);
        if self.seasons.is_empty() {
            season == 1 && listed
        } else {
            self.seasons.contains(&season) && (self.episodes.is_empty() || listed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORPUS: &str = include_str!("release_corpus.tsv");

    fn word<T: std::fmt::Debug>(value: &T) -> String {
        format!("{value:?}")
    }

    fn list<T: std::fmt::Debug>(values: &[T]) -> String {
        values.iter().map(word).collect::<Vec<_>>().join(",")
    }

    fn numbers(values: &[u16]) -> String {
        values
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn corpus() {
        let mut wrong = Vec::new();
        let (mut total, mut french, mut packs) = (0, 0, 0);
        for line in CORPUS.lines().skip(1).filter(|l| !l.is_empty()) {
            let cells: Vec<&str> = line.split('\t').collect();
            assert_eq!(cells.len(), 10, "bad line: {line}");
            let got = Release::parse(cells[0]);
            total += 1;
            french += usize::from(cells[7].split(',').any(|l| {
                [
                    "vff",
                    "true_french",
                    "vfi",
                    "vf2",
                    "vfq",
                    "french",
                    "vostfr",
                ]
                .contains(&l)
            }));
            packs += usize::from(!cells[8].is_empty() && cells[9].is_empty());
            let fields = [
                (
                    "resolution",
                    got.resolution.map(|r| r.to_string()).unwrap_or_default(),
                ),
                ("origin", got.origin.as_ref().map(word).unwrap_or_default()),
                ("hdr", list(&got.hdr)),
                ("codec", got.codec.as_ref().map(word).unwrap_or_default()),
                ("audio", list(&got.audio)),
                (
                    "channels",
                    got.channels.as_ref().map(word).unwrap_or_default(),
                ),
                ("languages", list(&got.languages)),
                ("seasons", numbers(&got.seasons)),
                ("episodes", numbers(&got.episodes)),
            ];
            for ((field, value), expected) in fields.iter().zip(&cells[1..]) {
                // Debug names and serde's snake_case differ only by case and "_".
                let plain = |s: &str| s.replace('_', "").to_lowercase();
                if plain(value) != plain(expected) {
                    wrong.push(format!(
                        "{}\t{field}: expected [{expected}] got [{value}]",
                        cells[0]
                    ));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} mismatches:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        assert!(total >= 220, "{total} names");
        assert!(french >= 45, "{french} French names");
        assert!(packs >= 25, "{packs} season packs");
        println!("corpus: {total} names, {french} French, {packs} packs");
    }

    #[test]
    fn title_words_are_not_quality_words() {
        for name in [
            "The.French.Dispatch.2021.1080p.BluRay.x264-GRP.mkv",
            "The.Italian.Job.2003.1080p.BluRay.x264-GRP.mkv",
            "The.English.Patient.1996.1080p.BluRay.x264-GRP.mkv",
            "French.2020.1080p.WEB-DL.x264-GRP.mkv",
            "Por.Siempre.2023.1080p.WEB-DL.x264-GRP.mkv",
            "The French Dispatch",
            "Emily.in.Paris.S01E01.1080p.WEB.x264-GRP",
        ] {
            assert_eq!(Release::parse(name).languages, [], "{name}");
        }
        for name in [
            "Cam.2018.1080p.WEB-DL.x264-GRP",
            "TS.Eliot.2009.1080p.WEB-DL",
            "Web.of.Lies.2018.1080p.BluRay",
        ] {
            let origin = Release::parse(name).origin;
            assert!(
                matches!(origin, Some(Origin::WebDl | Origin::Bluray)),
                "{name}: {origin:?}"
            );
        }
        assert_eq!(Release::parse("Web of Lies").origin, None);
        let french = Release::parse("French.2020.FRENCH.1080p.WEB-DL.x264-GRP.mkv");
        assert_eq!(french.languages, [Language::French]);
        let job = Release::parse("The.Italian.Job.2003.1080p.BluRay.ENG.x264-GRP.mkv");
        assert_eq!(job.languages, [Language::English]);
    }

    #[test]
    fn facts_not_covered_by_the_corpus() {
        let release = Release::parse("Movie.2023.2160p.BluRay.Remux.DV.HDR.10bit.HEVC.3D-SGF.mkv");
        assert!(release.ten_bit && release.three_d);
        assert_eq!(release.group.as_deref(), Some("SGF"));
        assert_eq!(release.hdr, [Hdr::DolbyVision, Hdr::Hdr]);
        for name in [
            "Movie.2023.1080p.WEB-DL",
            "Movie.2023.1080p.DTS-HD",
            "Movie.2023.1080p",
        ] {
            assert_eq!(Release::parse(name).group, None, "{name}");
        }
        let tagged = Release::parse("Movie.2023.1080p.WEB.x264-NTb[rarbg].mkv");
        assert_eq!(tagged.group.as_deref(), Some("NTb"));
        let nested = Release::parse("Show.S02.MULTi.2160p.WEB/Show.E05.mkv");
        assert_eq!(
            (nested.seasons, nested.episodes, nested.resolution),
            (vec![2], vec![5], Some(2160))
        );
        assert_eq!(nested.languages, [Language::Multi]);
    }

    #[test]
    fn heights_written_in_a_strange_way() {
        for (name, height) in [
            ("Inception.2010.BDRip.1080р.NNMClub.m4v", Some(1080)),
            (
                "[AnaF] Shingeki no Kyojin 01 [BD 720] [A987DCBB].mkv",
                Some(720),
            ),
            ("Room 1080 (2010).mkv", None),
        ] {
            assert_eq!(Release::parse(name).resolution, height, "{name}");
        }
    }

    #[test]
    fn from_texts_merges() {
        let release = Release::from_texts(
            None,
            Some("Torrentio\n4k DV | HDR"),
            Some("Movie.2024.2160p.WEB-DL.DDP5.1.H.265-GRP\n👤 89 💾 15.2 GB ⚙️ Site\n🇬🇧 / 🇫🇷"),
        );
        assert_eq!(release.resolution, Some(2160));
        assert_eq!(release.origin, Some(Origin::WebDl));
        assert_eq!(release.hdr, [Hdr::DolbyVision, Hdr::Hdr]);
        assert_eq!(release.codec, Some(Codec::Hevc));
        assert_eq!(release.size_bytes, Some(15_200_000_000));
        assert_eq!(release.languages, [Language::French, Language::English]);

        let named = Release::from_texts(
            Some("Movie.2024.1080p.BluRay.VFF.mkv"),
            Some("Addon 4k"),
            Some("🇮🇹"),
        );
        assert_eq!(named.resolution, Some(1080));
        assert_eq!(named.languages, [Language::Vff]);

        let pack = Release::from_texts(Some("Show.S01.1080p"), None, Some("Show.S01E03.720p"));
        assert_eq!((pack.seasons, pack.episodes), (vec![1], vec![]));
    }

    #[test]
    fn sizes() {
        for (text, bytes) in [
            ("12.3 GB", Some(12_300_000_000)),
            ("850 MB", Some(850_000_000)),
            ("1,4 Go", Some(1_400_000_000)),
            ("700 Mo", Some(700_000_000)),
            ("4.2GiB", Some(4_509_715_661)),
            ("💾 2 MiB", Some(2_097_152)),
            ("1 to 3", None),
            ("H265 Gone", None),
            ("no size", None),
        ] {
            assert_eq!(parse_size(text), bytes, "{text}");
        }
    }

    #[test]
    fn coverage_of_episodes() {
        let pack = Release::parse("Show.S01-S03.1080p");
        assert_eq!(pack.seasons, [1, 2, 3]);
        assert!(pack.covers(2, 9) && !pack.covers(4, 1));
        let double = Release::parse("Show.S01E01-E03.1080p");
        assert!(double.covers(1, 2) && !double.covers(1, 4) && !double.covers(2, 2));
        let absolute = Release::parse("Show E05 1080p");
        assert!(absolute.covers(1, 5) && !absolute.covers(2, 5));
        assert!(!Release::parse("Movie.2024").covers(1, 1));
    }

    #[test]
    fn garbage_does_not_panic() {
        let long = "S".repeat(10_000);
        let ranges = "S01E01-9999-".repeat(1_000);
        for name in [
            "",
            "   ",
            &long,
            &ranges,
            "🎬🎬🎬🇫",
            "....---___[[[)))(((",
            "]",
            ")",
            "-",
            "/\\//",
            "x",
            "s",
            "e",
            "1x",
            "x1080",
            "İİİ.2020",
            "99999999999999999999 GB",
            "Season",
            "S99999E99999",
        ] {
            let _ = Release::from_texts(Some(name), Some(name), Some(name));
        }
    }
}
