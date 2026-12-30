//! Puts sources in order: what this device can show, then what the user prefers.

use std::cmp::Reverse;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::Code;
use crate::playback::release::{Audio, Codec, Hdr, Language, Origin, Release};
use crate::playback::shelves::shelf_of;
use crate::playback::sources::{Candidate, Obstacle, Source, SourceKind, Target};
use crate::user::settings::{
    self, ANIME_AUDIO, AUDIO, HIDE_CINEMA, MAX_EPISODE, MAX_HEIGHT, MAX_MOVIE, ORIGINAL,
    PICK_FIRST, READY_FIRST, Settings,
};

/// What the device can show. Announced with each request: the backend knows no device.
/// An absent list means "no idea": nothing is refused for that reason.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Device {
    pub video: Option<Vec<Codec>>,
    pub audio: Option<Vec<Audio>>,
    /// Empty for a screen without HDR.
    pub hdr: Option<Vec<Hdr>>,
    /// Lines of the screen: 1080, 2160...
    pub max_height: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    /// Languages of the sound, best first: `en`, `fr`, `fr-FR`, `fr-CA`...
    pub audio: Vec<String>,
    pub max_height: Option<u16>,
    /// Heavier sources come last.
    pub max_size: Option<u64>,
    pub hdr: bool,
    pub pick_first: PickFirst,
    /// The torrents of an unknown state come after the ones known to be ready.
    pub ready_first: bool,
    pub hide_cinema: bool,
}

/// What counts the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickFirst {
    Language,
    Picture,
    Smallest,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            audio: vec!["en".to_owned()],
            max_height: None,
            max_size: Some(30_000_000_000),
            hdr: true,
            pick_first: PickFirst::Language,
            ready_first: true,
            hide_cinema: false,
        }
    }
}

impl Preferences {
    pub fn of(settings: &Settings, episode: bool, anime: bool) -> Self {
        let max_size = settings.limit(if episode { MAX_EPISODE } else { MAX_MOVIE });
        Self {
            audio: settings.list(if anime { ANIME_AUDIO } else { AUDIO }),
            max_height: settings
                .limit(MAX_HEIGHT)
                .and_then(|lines| u16::try_from(lines).ok()),
            max_size: max_size.map(|gigabytes| gigabytes * 1_000_000_000),
            hdr: settings.on(settings::HDR),
            pick_first: match settings.word(PICK_FIRST) {
                "picture" => PickFirst::Picture,
                "smallest" => PickFirst::Smallest,
                _ => PickFirst::Language,
            },
            ready_first: settings.on(READY_FIRST),
            hide_cinema: settings.on(HIDE_CINEMA),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Wish {
    /// Absent for a movie. The season is also absent when its number means nothing in file names.
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub device: Device,
    pub preferences: Preferences,
    /// The source of the previous episode.
    pub previous: Option<Previous>,
    /// What was played last time for this video.
    pub last_source: Option<String>,
    /// Set when torrents are read from the people who share them: the bytes that can fit on the disk.
    pub torrent_room: Option<u64>,
}

// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/streams/BingeGroupCacheRepository.kt
/// What to find again from one episode to the next.
#[derive(Debug, Clone, Default)]
pub struct Previous {
    pub binge_group: Option<String>,
    pub release: Release,
    /// A torrent often holds the whole season.
    pub hash: Option<String>,
    /// The user picked it: it counts more than the settings.
    pub picked: bool,
}

impl From<&Candidate> for Previous {
    fn from(candidate: &Candidate) -> Self {
        Self {
            binge_group: candidate.source.binge_group.clone(),
            release: candidate.source.release.clone(),
            hash: hash_of(candidate).map(str::to_owned),
            picked: false,
        }
    }
}

fn hash_of(candidate: &Candidate) -> Option<&str> {
    match &candidate.target {
        Target::Torrent { hash, .. } => Some(hash),
        _ => None,
    }
}

/// Why a source was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    AskedByUser,
    SameAsLastTime,
    /// Found in advance, while the previous episode was ending.
    Prepared,
    /// Same quality as the previous episode.
    SameAsPreviousEpisode,
    PreferredLanguage,
    /// The best resolution this screen and the settings allow.
    BestResolution,
    Hdr,
    /// The best among the others.
    BestAvailable,
}

/// Why a source cannot be used, before even trying it.
pub fn refusal(source: &Source, wish: &Wish) -> Option<Code> {
    match source.obstacle {
        Some(Obstacle::NeedsDebrid) => return Some(Code::DebridMissing),
        Some(_) => return Some(Code::SourceUnsupported),
        None => {}
    }
    if source.ready == Some(false) {
        return Some(Code::NotCached);
    }
    if let Some(code) = unwanted(source, wish) {
        return Some(code);
    }
    let release = &source.release;
    let room = wish.torrent_room.unwrap_or(u64::MAX);
    if source.kind == SourceKind::Torrent && release.size_bytes.is_some_and(|size| size > room) {
        return Some(Code::StorageFull);
    }
    let unreadable = |codec| {
        wish.device
            .video
            .as_ref()
            .is_some_and(|v| !v.contains(&codec))
    };
    if release.codec.is_some_and(unreadable) {
        return Some(Code::DeviceUnsupported);
    }
    // Dolby Vision without a normal layer shows green and purple on other screens.
    let only_dolby = release.hdr == [Hdr::DolbyVision];
    let no_dolby = |hdr: &Vec<Hdr>| !hdr.contains(&Hdr::DolbyVision);
    if only_dolby && wish.device.hdr.as_ref().is_some_and(no_dolby) {
        return Some(Code::DeviceUnsupported);
    }
    None
}

/// With fewer, it may never start, or stop in the middle. Measured: 12 people start in 6 seconds,
/// 46 in 3, and 4 not in a minute.
const ENOUGH_PEOPLE: u32 = 15;
/// Enough to try the best picture before a lesser one that starts sooner.
const FEW_PEOPLE: u32 = 8;
/// So many that it surely plays without a stop.
const MANY_PEOPLE: u32 = 50;

/// People for each megabyte per second of video. Measured: with 57, a jump in a movie of 10 GB waits
/// 5 seconds and more, and the picture stops.
const PEOPLE_FOR_A_MEGABYTE: u64 = 100;
/// The same for who wants the best picture first.
const PEOPLE_FOR_THE_PICTURE: u64 = 60;

/// Too heavy for the few people who share it: it plays, but a jump makes the user wait.
fn drags(source: &Source, wish: &Wish) -> bool {
    let from_people = wish.torrent_room.is_some() && source.ready.is_none();
    let Some((size, people)) = source.release.size_bytes.zip(source.seeders) else {
        return false;
    };
    // The usual length: the real one is not always known.
    let minutes = if wish.episode.is_some() { 45 } else { 110 };
    let each_second = size / (minutes * 60);
    let needed = match wish.preferences.pick_first {
        PickFirst::Picture => PEOPLE_FOR_THE_PICTURE,
        _ => PEOPLE_FOR_A_MEGABYTE,
    };
    from_people && u64::from(people) * 1_000_000 < each_second * needed
}

/// Ready at the debrid service, or shared by enough people when they are the ones who give it.
fn is_ready(source: &Source, wish: &Wish, enough: u32) -> bool {
    match source.ready {
        None if wish.torrent_room.is_some() => source.seeders.is_some_and(|n| n >= enough),
        ready => ready == Some(true),
    }
}

/// Not even worth showing: another video, or something the settings hide.
pub(crate) fn unwanted(source: &Source, wish: &Wish) -> Option<Code> {
    if !holds(&source.release, wish) {
        return Some(Code::WrongEpisode);
    }
    let origin = source.release.origin;
    let filmed = origin.is_some_and(|origin| origin >= Origin::Telecine);
    (filmed && wish.preferences.hide_cinema).then_some(Code::HiddenBySettings)
}

/// Whether the release may hold the wanted video, as far as its name tells.
fn holds(release: &Release, wish: &Wish) -> bool {
    let numbered = !release.seasons.is_empty() || !release.episodes.is_empty();
    match (wish.season, wish.episode) {
        _ if !numbered => true,
        (Some(season), Some(episode)) => {
            let small = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
            release.covers(small(season), small(episode))
        }
        (None, Some(episode)) => {
            release.episodes.is_empty() || release.episodes.iter().any(|e| u32::from(*e) == episode)
        }
        // A movie is not an episode.
        _ => release.episodes.is_empty(),
    }
}

/// Usable sources, best first, with their place in `candidates`. The `skipped` ones do not count,
/// not even to tell what the best resolution is.
pub fn rank(
    candidates: &[Candidate],
    wish: &Wish,
    skipped: &HashSet<String>,
) -> Vec<(usize, Vec<Reason>)> {
    let target = target(wish);
    let mut ranked: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| !skipped.contains(&c.source.id) && refusal(&c.source, wish).is_none())
        .map(|(n, c)| (key(c, wish, target), n))
        .collect();
    ranked.sort();
    let best_height = ranked
        .iter()
        .filter_map(|(_, n)| candidates[*n].source.release.resolution)
        .filter(|height| target.is_none_or(|t| *height <= t))
        .max();
    ranked
        .into_iter()
        .map(|(_, n)| (n, reasons(&candidates[n], wish, best_height)))
        .collect()
}

/// The lines wanted at most.
fn target(wish: &Wish) -> Option<u16> {
    let limits = [wish.device.max_height, wish.preferences.max_height];
    limits.into_iter().flatten().min()
}

/// Whether a source has a fault that the other has not, and that starting sooner does not make up
/// for: its language, a filmed screen, too many lines, or fewer when the picture counts the most.
pub(crate) fn is_worse(candidate: &Candidate, than: &Candidate, wish: &Wish) -> bool {
    let lines = |candidate: &Candidate| shelf_of(&candidate.source.release);
    if wish.preferences.pick_first == PickFirst::Picture && lines(candidate) < lines(than) {
        return true;
    }
    let faults = |candidate: &Candidate| {
        let key = key(candidate, wish, target(wish));
        [key.foreign, key.poor, key.too_tall]
    };
    let mut both = faults(candidate).into_iter().zip(faults(than));
    both.any(|(here, there)| here && !there)
}

/// Smaller is better, first field first.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    not_last_time: bool,
    picked_version: u8,
    /// Only in languages nobody asked for.
    foreign: bool,
    too_tall: bool,
    version: u8,
    /// Filmed in a theater, or in 3D.
    poor: bool,
    perhaps_not_ready: bool,
    /// What the user wants to count the most.
    first: u64,
    wrong_colors: bool,
    too_heavy: bool,
    drags: bool,
    height: Reverse<u16>,
    unreadable_audio: bool,
    not_ready: bool,
    /// Only when they are too few for the best picture: the one with the most goes first.
    people: Reverse<u32>,
    dynamic_range: Reverse<u8>,
    origin: Option<Origin>,
    /// Which of the wanted languages.
    language: u8,
    size: Reverse<u64>,
    /// The wanted language beside another one: the player finds it, it is only a little less sure.
    beside: u8,
}

const OTHER_VERSION: u8 = 4;
/// "Smallest" does not mean a picture that hurts the eyes.
const SMALLEST_HEIGHT: u16 = 720;

/// How close to the previous episode: 0 is the same torrent, `OTHER_VERSION` has nothing in common.
fn version(candidate: &Candidate, wish: &Wish) -> u8 {
    let Some(previous) = &wish.previous else {
        return OTHER_VERSION;
    };
    let release = &candidate.source.release;
    let same_pack = previous.hash.is_some() && previous.hash.as_deref() == hash_of(candidate);
    let same_group =
        previous.binge_group.is_some() && previous.binge_group == candidate.source.binge_group;
    let same_languages = previous.release.languages == release.languages;
    let same_picture = previous.release.resolution.is_some()
        && previous.release.resolution == release.resolution
        && previous.release.hdr.is_empty() == release.hdr.is_empty();
    match () {
        () if same_pack => 0,
        () if same_group && same_languages => 1,
        () if same_picture && same_languages => 2,
        () if same_group => 3,
        () => OTHER_VERSION,
    }
}

fn key(candidate: &Candidate, wish: &Wish, target: Option<u16>) -> Key {
    let source = &candidate.source;
    let release = &source.release;
    let language = language_rank(&release.languages, &wish.preferences.audio);
    let shown = shown_hdr(wish);
    let height = release.resolution.unwrap_or(0);
    let too_tall = target.is_some_and(|t| height > t);
    let picture = wish.preferences.pick_first == PickFirst::Picture;
    let enough = if picture { FEW_PEOPLE } else { ENOUGH_PEOPLE };
    let drags = drags(source, wish);
    let wrong_colors = !release.hdr.is_empty()
        && shown.is_some_and(|shown| !release.hdr.iter().any(|h| shows(shown, *h)));
    Key {
        not_last_time: wish.last_source.as_ref() != Some(&source.id),
        picked_version: match &wish.previous {
            Some(previous) if previous.picked => version(candidate, wish),
            _ => 0,
        },
        foreign: language > UNKNOWN_LANGUAGE,
        too_tall,
        version: version(candidate, wish),
        poor: release.three_d || release.origin.is_some_and(|o| o >= Origin::Screener),
        perhaps_not_ready: wish.preferences.ready_first && !is_ready(source, wish, enough),
        first: match wish.preferences.pick_first {
            PickFirst::Language => language.into(),
            // 4K HDR, 4K, 1080p HDR... whatever their weight.
            PickFirst::Picture => {
                let plain = release.hdr.is_empty() || wrong_colors;
                u64::from(u16::MAX - shelf_of(release)) * 2 + u64::from(plain)
            }
            PickFirst::Smallest => {
                let ugly = release.resolution.is_some_and(|h| h < SMALLEST_HEIGHT);
                let size = release.size_bytes.unwrap_or(u64::MAX / 4);
                size.min(u64::MAX / 4) + if ugly { u64::MAX / 2 } else { 0 }
            }
        },
        wrong_colors,
        too_heavy: release
            .size_bytes
            .zip(wish.preferences.max_size)
            .is_some_and(|(size, max)| size > max),
        drags,
        // Too tall: the closest to the target first.
        height: Reverse(if too_tall { u16::MAX - height } else { height }),
        unreadable_audio: wish.device.audio.as_ref().is_some_and(|readable| {
            !release.audio.is_empty() && !release.audio.iter().any(|a| readable.contains(a))
        }),
        not_ready: !is_ready(source, wish, MANY_PEOPLE),
        people: Reverse(source.seeders.filter(|_| picture && drags).unwrap_or(0)),
        // For the best picture, the weight says more than these two.
        dynamic_range: Reverse(match release.hdr.first() {
            _ if picture => 0,
            Some(Hdr::DolbyVision) => 3,
            Some(Hdr::Hdr10Plus) => 2,
            Some(_) => 1,
            None => 0,
        }),
        // An unknown origin comes after the known good ones.
        origin: release.origin.or(Some(Origin::Hdtv)).filter(|_| !picture),
        // Whoever wants the best picture does not lose it because the file speaks other languages too.
        language: if picture { language / 4 } else { language },
        size: Reverse(release.size_bytes.unwrap_or(0)),
        beside: language,
    }
}

/// The kinds of HDR this screen shows, when it told us.
fn shown_hdr(wish: &Wish) -> Option<&[Hdr]> {
    if !wish.preferences.hdr {
        return Some(&[]);
    }
    wish.device.hdr.as_deref()
}

fn shows(shown: &[Hdr], hdr: Hdr) -> bool {
    // HDR10+ holds HDR10, and a bare "HDR" nearly always is HDR10.
    let also = matches!(hdr, Hdr::Hdr10Plus | Hdr::Hdr) && shown.contains(&Hdr::Hdr10);
    shown.contains(&hdr) || also
}

fn reasons(candidate: &Candidate, wish: &Wish, best_height: Option<u16>) -> Vec<Reason> {
    let source = &candidate.source;
    let release = &source.release;
    let same_version = version(candidate, wish) < OTHER_VERSION;
    let spoken = language_rank(&release.languages, &wish.preferences.audio) < UNKNOWN_LANGUAGE;
    let mut reasons: Vec<_> = [
        (
            wish.last_source.as_ref() == Some(&source.id),
            Reason::SameAsLastTime,
        ),
        (same_version, Reason::SameAsPreviousEpisode),
        (
            spoken && !release.languages.is_empty() && !wish.preferences.audio.is_empty(),
            Reason::PreferredLanguage,
        ),
        (
            best_height.is_some() && release.resolution == best_height,
            Reason::BestResolution,
        ),
        (!release.hdr.is_empty(), Reason::Hdr),
    ]
    .into_iter()
    .filter_map(|(true_here, reason)| true_here.then_some(reason))
    .collect();
    if reasons.is_empty() {
        reasons.push(Reason::BestAvailable);
    }
    reasons
}

/// A name that says nothing: most often the original language.
const UNKNOWN_LANGUAGE: u8 = 200;

/// Fewer lines than the user could have, when the picture counts the most: what was played before
/// does not keep a better one from being found.
pub(crate) fn could_be_better(source: &Source, wish: &Wish) -> bool {
    const USUAL: u16 = 2160;
    wish.preferences.pick_first == PickFirst::Picture
        && shelf_of(&source.release) < target(wish).unwrap_or(USUAL).min(USUAL)
}

/// Whether a source played before still is one the settings and this screen would accept.
pub(crate) fn still_fits(source: &Source, wish: &Wish, picked: bool) -> bool {
    let release = &source.release;
    let height = release.resolution.unwrap_or(0);
    let shown = wish.device.max_height.is_none_or(|max| height <= max);
    let wanted = wish.preferences.max_height.is_none_or(|max| height <= max)
        && !is_foreign(&release.languages, &wish.preferences)
        && release
            .size_bytes
            .zip(wish.preferences.max_size)
            .is_none_or(|(size, max)| size <= max);
    shown && (picked || wanted)
}

/// Announces only languages that nobody asked for.
pub(crate) fn is_foreign(spoken: &[Language], preferences: &Preferences) -> bool {
    language_rank(spoken, &preferences.audio) > UNKNOWN_LANGUAGE
}

/// 0 when the release announces the first preferred language, and so on.
fn language_rank(spoken: &[Language], preferred: &[String]) -> u8 {
    let place = |wanted: &str| preferred.iter().position(|p| p == wanted);
    // Nothing announced is most often the original language. So are these two: nobody dubs in them.
    let original = |l: &Language| {
        use Language::{Japanese, Korean, Vo, Vostfr};
        matches!(l, Vostfr | Vo | Japanese | Korean)
    };
    let original_place = place(ORIGINAL).and_then(|n| match () {
        () if spoken.is_empty() || spoken.iter().any(original) => Some(n * 4),
        () if spoken.contains(&Language::Multi) => Some(n * 4 + 1),
        () => None,
    });
    let known = spoken.iter().filter_map(|language| {
        let (code, region) = language.code()?;
        let exact = region.and_then(|r| place(&format!("{code}-{r}")));
        let general = place(code);
        // Asked for one French, found the other or an unspecified one: better than nothing.
        let related = preferred
            .iter()
            .position(|p| p.split('-').next() == Some(code))
            .map(|n| n * 4 + 2);
        // English beside another language is a dubbed copy: not as good as a plain name.
        let beside = u8::from(code == "en" && spoken.len() > 1);
        let place = exact.or(general).map(|n| n * 4 + usize::from(beside));
        place.or(related)
    });
    // Files only name their language when it is not English.
    let unnamed = place("en").filter(|_| spoken.is_empty()).map(|n| n * 4);
    if let Some(best) = known.chain(original_place).chain(unnamed).min() {
        return u8::try_from(best)
            .unwrap_or(UNKNOWN_LANGUAGE - 1)
            .min(UNKNOWN_LANGUAGE - 1);
    }
    if spoken.contains(&Language::Multi) {
        return UNKNOWN_LANGUAGE - 1;
    }
    if spoken
        .iter()
        .all(|l| matches!(l, Language::Vostfr | Language::Vo))
    {
        return UNKNOWN_LANGUAGE;
    }
    // Announces other languages only.
    UNKNOWN_LANGUAGE + 1
}

#[cfg(test)]
pub(crate) mod tests {
    use url::Url;

    use super::*;

    pub(crate) fn candidate(name: &str) -> Candidate {
        Candidate {
            source: Source {
                id: name.to_owned(),
                addon_id: "a".to_owned(),
                addon_name: "A".to_owned(),
                kind: SourceKind::Direct,
                obstacle: None,
                ready: Some(true),
                name: None,
                description: None,
                filename: Some(name.to_owned()),
                release: Release::parse(name),
                binge_group: None,
                open_url: None,
                youtube_id: None,
                seeders: None,
            },
            target: Target::Nothing,
            subtitles: vec![],
            given_by: Url::parse("https://a.example").unwrap(),
        }
    }

    #[test]
    fn without_debrid_a_torrent_needs_people() {
        let torrent = |name: &str, seeders: u32, gigabytes: u64| {
            let mut candidate = candidate(name);
            candidate.source.kind = SourceKind::Torrent;
            candidate.source.ready = None;
            candidate.source.seeders = Some(seeders);
            candidate.source.release.size_bytes = Some(gigabytes * 1_000_000_000);
            candidate
        };
        let candidates = [
            torrent("Movie.2160p.BluRay.REMUX.mkv", 2, 8),
            torrent("Movie.1080p.WEB-DL.mkv", 900, 8),
            torrent("Movie.2160p.BluRay.mkv", 80, 8),
            torrent("Movie.2160p.WEB-DL.mkv", 80, 4),
        ];
        let mut wish = Wish {
            torrent_room: Some(10_000_000_000),
            ..Wish::default()
        };
        let places = |wish: &Wish| -> Vec<usize> {
            let ranked = rank(&candidates, wish, &HashSet::new());
            ranked.into_iter().map(|(n, _)| n).collect()
        };
        assert_eq!(places(&wish), [3, 1, 2, 0], "too heavy for 80 people");
        wish.preferences.pick_first = PickFirst::Picture;
        assert_eq!(places(&wish), [2, 3, 1, 0], "the user wants the picture");
        wish.torrent_room = Some(1_000_000_000);
        assert_eq!(places(&wish), [0; 0], "none fits on the disk");
        assert_eq!(
            refusal(&candidates[0].source, &wish),
            Some(Code::StorageFull)
        );
    }

    #[test]
    fn the_best_picture_is_4k_hdr_with_enough_people_for_its_weight() {
        let torrent = |name: &str, seeders: u32, gigabytes: u64| {
            let mut candidate = candidate(name);
            candidate.source.kind = SourceKind::Torrent;
            candidate.source.ready = None;
            candidate.source.seeders = Some(seeders);
            candidate.source.release.size_bytes = Some(gigabytes * 1_000_000_000);
            candidate
        };
        let candidates = [
            torrent("Movie.1080p.WEB-DL.mkv", 1700, 8),
            torrent("Movie.2160p.WEB-DL.mkv", 800, 8),
            torrent("Movie.2160p.HDR10.WEB-DL.mkv", 240, 4),
            torrent("Movie.2160p.DV.HDR10.WEB-DL.mkv", 190, 13),
            torrent("Movie.2160p.HDR10.BluRay.REMUX.mkv", 270, 90),
            torrent("Movie.2160p.HDR10.BluRay.mkv", 3, 20),
            torrent("Movie.2160p.HDR10.WEB-DL.mkv", 9, 25),
            torrent("Movie.2160p.HDR10.WEB-DL.mkv", 45, 24),
        ];
        let mut wish = Wish {
            torrent_room: Some(200_000_000_000),
            ..Wish::default()
        };
        wish.preferences.pick_first = PickFirst::Picture;
        let ranked = rank(&candidates, &wish, &HashSet::new());
        let places: Vec<usize> = ranked.into_iter().map(|(n, _)| n).collect();
        assert_eq!(places, [3, 2, 7, 6, 4, 1, 0, 5]);
        assert!(is_worse(&candidates[0], &candidates[3], &wish));
        assert!(!is_worse(&candidates[2], &candidates[3], &wish));
        assert!(could_be_better(&candidates[0].source, &wish));
        assert!(!could_be_better(&candidates[1].source, &wish));
        wish.preferences.max_height = Some(1080);
        assert!(!could_be_better(&candidates[0].source, &wish));
        // The heavier one also speaks Italian: it is still the better picture.
        wish.preferences.max_height = None;
        let two = [
            torrent("Movie.2023.2160p.HDR.BluRay.x265-PSA.mkv", 60, 4),
            torrent("Movie.2023.2160p.HDR.BDRip.Ita.Eng.x265.mkv", 210, 22),
            torrent("Movie.2023.2160p.HDR.BluRay.x265.mkv", 210, 22),
        ];
        let ranked = rank(&two, &wish, &HashSet::new());
        let places: Vec<usize> = ranked.into_iter().map(|(n, _)| n).collect();
        assert_eq!(places, [2, 1, 0]);
    }

    #[test]
    fn a_plain_name_is_english() {
        let mut wish = Wish::default();
        wish.preferences.audio = vec!["en".to_owned()];
        let dubbed = "Movie.2024.Hindi-English.2160p.WEB-DL.HEVC-A";
        let english = "Movie.2024.English.720p.WEB-DL.H264-A";
        assert_eq!(
            order(&[dubbed, english, FULL_HD], &wish),
            [FULL_HD, english, dubbed]
        );
    }

    fn order(names: &[&str], wish: &Wish) -> Vec<String> {
        let candidates: Vec<_> = names.iter().map(|n| candidate(n)).collect();
        let ranked = rank(&candidates, wish, &HashSet::new());
        ranked
            .into_iter()
            .map(|(n, _)| names[n].to_owned())
            .collect()
    }

    const FOUR_K: &str = "Movie.2024.2160p.WEB-DL.HEVC-A";
    const FULL_HD: &str = "Movie.2024.1080p.WEB-DL.H264-A";
    const HD: &str = "Movie.2024.720p.WEB-DL.H264-A";

    #[test]
    fn the_best_resolution_the_screen_shows_comes_first() {
        let mut wish = Wish::default();
        assert_eq!(order(&[HD, FOUR_K, FULL_HD], &wish), [FOUR_K, FULL_HD, HD]);
        wish.device.max_height = Some(1080);
        assert_eq!(order(&[HD, FOUR_K, FULL_HD], &wish), [FULL_HD, HD, FOUR_K]);
        wish.preferences.max_height = Some(720);
        assert_eq!(order(&[HD, FOUR_K, FULL_HD], &wish), [HD, FULL_HD, FOUR_K]);
    }

    #[test]
    fn the_language_counts_more_than_the_picture() {
        let french = "Movie.2024.MULTi.VFF.720p.WEB-DL.H264-A";
        let quebec = "Movie.2024.VFQ.1080p.WEB-DL.H264-A";
        let german = "Movie.2024.German.2160p.WEB-DL.HEVC-A";
        let mut wish = Wish::default();
        let all = [german, FULL_HD, quebec, french];
        assert_eq!(
            order(&all, &wish)[..2],
            [FULL_HD, french],
            "then MULTi, which may hold English"
        );
        wish.preferences.audio = vec!["fr-FR".to_owned(), "en".to_owned()];
        assert_eq!(order(&all, &wish), [french, quebec, FULL_HD, german]);
        wish.preferences.audio = vec!["fr-CA".to_owned()];
        assert_eq!(order(&all, &wish), [quebec, french, FULL_HD, german]);
    }

    #[test]
    fn a_filmed_screen_comes_last_whatever_its_other_qualities() {
        let cam = "Movie.2024.English.2160p.HDCAM.x264-A";
        assert_eq!(order(&[cam, HD], &Wish::default()), [HD, cam]);
    }

    #[test]
    fn heavy_sources_come_after_reasonable_ones() {
        let mut candidates = vec![
            candidate("Movie.2024.2160p.BluRay.REMUX.HEVC-A"),
            candidate(FULL_HD),
        ];
        candidates[0].source.release.size_bytes = Some(80_000_000_000);
        candidates[1].source.release.size_bytes = Some(8_000_000_000);
        assert_eq!(rank(&candidates, &Wish::default(), &HashSet::new())[0].0, 1);
        let mut wish = Wish::default();
        wish.preferences.max_size = None;
        assert_eq!(rank(&candidates, &wish, &HashSet::new())[0].0, 0);
    }

    #[test]
    fn hdr_depends_on_the_screen() {
        let hdr = "Movie.2024.2160p.WEB-DL.HDR10.HEVC-A";
        let dolby = "Movie.2024.2160p.WEB-DL.DV.HEVC-A";
        let both = "Movie.2024.2160p.WEB-DL.DV.HDR10.HEVC-A";
        let all = [FOUR_K, hdr, dolby, both];
        let mut wish = Wish::default();
        wish.device.hdr = Some(vec![Hdr::DolbyVision, Hdr::Hdr10]);
        assert_eq!(order(&all, &wish)[3], FOUR_K);
        wish.device.hdr = Some(vec![Hdr::Hdr10]);
        assert_eq!(order(&all, &wish), [both, hdr, FOUR_K], "no Dolby alone");
        wish.device.hdr = Some(vec![]);
        assert_eq!(order(&[hdr, FULL_HD], &wish), [FULL_HD, hdr]);
        wish.device.hdr = None;
        wish.preferences.hdr = false;
        assert_eq!(order(&[hdr, FOUR_K], &wish), [FOUR_K, hdr]);
    }

    #[test]
    fn unusable_sources_are_refused_with_a_reason() {
        let refused = |name: &str, change: fn(&mut Source), wish: &Wish| {
            let mut candidate = candidate(name);
            change(&mut candidate.source);
            refusal(&candidate.source, wish)
        };
        let mut wish = Wish::default();
        assert_eq!(refused(FULL_HD, |_| {}, &wish), None);
        assert_eq!(
            refused(FULL_HD, |s| s.ready = Some(false), &wish),
            Some(Code::NotCached)
        );
        assert_eq!(
            refused(FULL_HD, |s| s.obstacle = Some(Obstacle::NeedsDebrid), &wish),
            Some(Code::DebridMissing)
        );
        assert_eq!(
            refused(
                FULL_HD,
                |s| s.obstacle = Some(Obstacle::NeedsBrowser),
                &wish
            ),
            Some(Code::SourceUnsupported)
        );
        assert_eq!(
            refused("Show.S01E01.1080p", |_| {}, &wish),
            Some(Code::WrongEpisode)
        );
        wish.device.video = Some(vec![Codec::H264]);
        assert_eq!(
            refused(FOUR_K, |_| {}, &wish),
            Some(Code::DeviceUnsupported)
        );
        (wish.season, wish.episode) = (Some(2), Some(5));
        for (name, held) in [
            ("Show.S02E05.1080p", true),
            ("Show.S02.1080p", true),
            ("Show.1080p", true),
            ("Show.S02E06.1080p", false),
            ("Show.S01.1080p", false),
        ] {
            assert_eq!(refused(name, |_| {}, &wish).is_none(), held, "{name}");
        }
        wish.season = None;
        assert_eq!(refused("Anime.S04E05.1080p", |_| {}, &wish), None);
        assert_eq!(
            refused("Anime.S04E06.1080p", |_| {}, &wish),
            Some(Code::WrongEpisode)
        );
    }

    #[test]
    fn the_last_source_then_the_same_quality_win_and_the_reasons_say_so() {
        let mut candidates = vec![candidate(FOUR_K), candidate(FULL_HD), candidate(HD)];
        candidates[2].source.binge_group = Some("g".to_owned());
        let previous = Previous {
            binge_group: Some("g".to_owned()),
            ..Previous::default()
        };
        let mut wish = Wish {
            previous: Some(previous),
            ..Wish::default()
        };
        assert_eq!(
            rank(&candidates, &wish, &HashSet::new())[0],
            (2, vec![Reason::SameAsPreviousEpisode])
        );
        wish.last_source = Some(FULL_HD.to_owned());
        assert_eq!(
            rank(&candidates, &wish, &HashSet::new())[0],
            (1, vec![Reason::SameAsLastTime])
        );
        let ranked = rank(&candidates, &Wish::default(), &HashSet::new());
        assert_eq!(ranked[0], (0, vec![Reason::BestResolution]));
        assert_eq!(ranked[1], (1, vec![Reason::BestAvailable]));
        let without_the_best = HashSet::from([FOUR_K.to_owned()]);
        let ranked = rank(&candidates, &Wish::default(), &without_the_best);
        assert_eq!(ranked[0], (1, vec![Reason::BestResolution]));
    }

    #[test]
    fn the_next_episode_keeps_the_torrent_then_the_picture_and_the_language() {
        let episode = |name: &str, hash: Option<&str>| {
            let mut candidate = candidate(name);
            if let Some(hash) = hash {
                candidate.target = Target::Torrent {
                    hash: hash.to_owned(),
                    file_idx: None,
                    trackers: vec![],
                };
            }
            candidate
        };
        let before = episode("Show.S01E01.MULTi.VFF.1080p.WEB-DL.x264-A", Some("aa"));
        let all = [
            episode("Show.S01E02.2160p.WEB-DL.x265-B", None),
            episode("Show.S01E02.MULTi.VFF.720p.WEB-DL.x264-A", None),
            episode("Show.S01E02.MULTi.VFF.1080p.WEB-DL.x264-C", None),
            episode("Show.S01.MULTi.VFF.1080p.WEB-DL.x264-A", Some("aa")),
        ];
        let wish = Wish {
            season: Some(1),
            episode: Some(2),
            previous: Some(Previous::from(&before)),
            ..Wish::default()
        };
        let ranked = rank(&all, &wish, &HashSet::new());
        let order: Vec<_> = ranked.iter().map(|(n, _)| *n).collect();
        assert_eq!(order[..2], [3, 2]);
        assert!(ranked[1].1.contains(&Reason::SameAsPreviousEpisode));
        assert!(!ranked[2].1.contains(&Reason::SameAsPreviousEpisode));
    }

    #[test]
    fn each_setting_changes_the_choice() {
        let cam = "Movie.2024.English.2160p.HDCAM.x264-A";
        let french = "Movie.2024.FRENCH.2160p.WEB-DL.HEVC-A";
        let english = "Movie.2024.ENGLISH.1080p.WEB-DL.H264-A";
        let small_french = "Movie.2024.FRENCH.720p.WEB-DL.H264-A";
        let mut settings = Settings::default();
        let first = |settings: &Settings, names: &[&str], anime| {
            let wish = Wish {
                preferences: Preferences::of(settings, false, anime),
                ..Wish::default()
            };
            order(names, &wish).first().cloned().unwrap_or_default()
        };
        assert_eq!(first(&settings, &[cam], false), "", "hidden");
        settings.set(HIDE_CINEMA, &false.into()).unwrap();
        assert_eq!(first(&settings, &[cam], false), cam);

        let both = [french, english];
        assert_eq!(first(&settings, &both, false), english);
        settings.set(AUDIO, &serde_json::json!(["fr"])).unwrap();
        assert_eq!(first(&settings, &both, false), french);

        settings.set(PICK_FIRST, &"language".into()).unwrap();
        let picture = [FULL_HD, FOUR_K, small_french];
        assert_eq!(first(&settings, &picture, false), small_french);
        settings.set(PICK_FIRST, &"picture".into()).unwrap();
        assert_eq!(first(&settings, &picture, false), FOUR_K);
        settings.set(MAX_HEIGHT, &1080.into()).unwrap();
        assert_eq!(first(&settings, &picture, false), FULL_HD);

        let subtitled = "Anime.01.VOSTFR.1080p.WEB-DL.H264-A";
        let dubbed = "Anime.01.FRENCH.1080p.WEB-DL.H264-A";
        settings.set(PICK_FIRST, &"language".into()).unwrap();
        assert_eq!(first(&settings, &[subtitled, dubbed], false), dubbed);
        assert_eq!(first(&settings, &[dubbed, subtitled], true), subtitled);
    }

    #[test]
    fn the_smallest_is_not_an_ugly_one() {
        let mut candidates: Vec<_> = [FOUR_K, FULL_HD, HD, "Movie.2024.480p.WEB-DL.H264-A"]
            .into_iter()
            .map(candidate)
            .collect();
        for (candidate, size) in candidates.iter_mut().zip([30, 8, 3, 1]) {
            candidate.source.release.size_bytes = Some(size * 1_000_000_000);
        }
        let mut wish = Wish::default();
        wish.preferences.pick_first = PickFirst::Smallest;
        let ranked = rank(&candidates, &wish, &HashSet::new());
        let order: Vec<_> = ranked.into_iter().map(|(n, _)| n).collect();
        assert_eq!(order, [2, 1, 0, 3]);
    }

    #[test]
    fn a_thousand_sources_are_sorted_quickly() {
        let names = [
            FOUR_K,
            FULL_HD,
            HD,
            "Movie.2024.MULTi.VFF.2160p.DV.HDR10.BluRay.REMUX.TrueHD-A",
        ];
        let candidates: Vec<_> = (0..1000).map(|n| candidate(names[n % 4])).collect();
        let start = std::time::Instant::now();
        assert_eq!(
            rank(&candidates, &Wish::default(), &HashSet::new()).len(),
            1000
        );
        // The goal is 10 ms in the final version; this one is not optimized.
        assert!(start.elapsed().as_millis() < 100, "{:?}", start.elapsed());
    }
}
