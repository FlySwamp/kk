//! Hundreds of sources, tidied up: one shelf for each quality, the same file only once whoever offers
//! it, what matters of each one in its own field, and three simple choices for each language.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use serde::Serialize;
use tokio::time::{Instant, timeout, timeout_at};
use utoipa::ToSchema;

use crate::Core;
use crate::catalog::content::AddonProblem;
use crate::error::{Code, Result};
use crate::playback::play::PlayRequest;
use crate::playback::rank::{PickFirst, Wish, is_foreign, rank, refusal, unwanted};
use crate::playback::release::{Audio, Channels, Codec, Hdr, Language, Origin, Release};
use crate::playback::sources::{Candidate, Source, SourceKind, Target};
use crate::user::settings::ORIGINAL;

/// Once the first sources are there, the slower addons have this long.
const SETTLE: Duration = Duration::from_millis(2500);
const DEFAULT_WAIT: Duration = Duration::from_secs(8);
const MAX_WAIT: Duration = Duration::from_secs(20);
const MAX_LANGUAGES: usize = 3;
/// For a detail that is only good to have.
const SOON: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Shelves {
    /// Every addon answered. Else ask again a little later: `/streams` tells when one answers.
    pub complete: bool,
    /// Enough for most people: up to three languages, the preferred one first.
    pub choices: Vec<Choice>,
    /// Every source, the best picture first. No shelf is empty.
    pub shelves: Vec<Shelf>,
    /// What can be filtered, and how many sources each filter keeps.
    pub filters: Filters,
    /// Left out because of the settings, such as recordings made in a cinema.
    pub hidden: u32,
    /// The same files offered again by other addons.
    pub duplicates: u32,
    /// Addons that could not answer.
    pub problems: Vec<AddonProblem>,
}

/// Three ways to watch in one language. Two of them can be the same source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Choice {
    /// As in `languages` of a source.
    pub language: String,
    /// Ids to give to `/play` as `source_id`.
    pub best_picture: String,
    /// One step below: for a slower connection.
    pub lighter: String,
    pub smallest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Shelf {
    /// Such as `2160_hdr`, `2160`, `1080_hdr`, `1080`, `720`, or `low` and `unknown`.
    pub id: String,
    /// Lines of the picture. Absent for `low` and `unknown`.
    pub height: Option<u16>,
    pub hdr: bool,
    pub smallest_bytes: Option<u64>,
    pub largest_bytes: Option<u64>,
    /// How many of them play at once.
    pub ready: u32,
    /// The best first.
    pub sources: Vec<Row>,
}

/// One file, whoever offers it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Row {
    /// To give to `/play` as `source_id`.
    pub id: String,
    pub kind: SourceKind,
    /// The ones that offer it, in their order.
    pub addon_names: Vec<String>,
    pub height: Option<u16>,
    pub hdr: Vec<Hdr>,
    pub origin: Option<Origin>,
    pub codec: Option<Codec>,
    pub audio: Vec<Audio>,
    pub channels: Option<Channels>,
    /// `en`, `fr-FR`, `fr-CA`..., `multi` for several without saying which, and `original`.
    pub languages: Vec<String>,
    pub size_bytes: Option<u64>,
    /// People who share this torrent now: with none, it does not start.
    pub seeders: Option<u32>,
    /// Plays at once. Absent when unknown.
    pub ready: Option<bool>,
    /// The torrent holds several episodes.
    pub pack: bool,
    /// Or the first line written by the addon, when it does not name the file.
    pub filename: Option<String>,
    /// What `/play` would choose now.
    pub recommended: bool,
    /// Played last time.
    pub last_used: bool,
    /// Why it cannot be played for now, such as `debrid_missing`.
    pub problem: Option<Code>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct Filters {
    pub kinds: Vec<Filter>,
    pub languages: Vec<Filter>,
    pub addons: Vec<Filter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Filter {
    pub value: String,
    pub count: u32,
}

impl Core {
    /// The sources of a video on shelves. Waits for the addons, but not for the slowest ones. The
    /// one named in the request keeps its id when several addons offer it.
    pub async fn shelves(&self, request: &PlayRequest, wait: Option<Duration>) -> Result<Shelves> {
        let settings = self.settings().await?;
        let hunt = self.hunt(&request.r#type, &request.video_id).await?;
        let (wish, _) = self.wish(request, &settings).await?;
        let mut until = Instant::now() + wait.unwrap_or(DEFAULT_WAIT).min(MAX_WAIT);
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut problems = Vec::new();
        let mut answers = 0;
        while let Ok(Some(answer)) = timeout_at(until, hunt.answer(answers)).await {
            answers += 1;
            match answer.result {
                Ok(found) => {
                    if !found.is_empty() {
                        until = until.min(Instant::now() + SETTLE);
                    }
                    candidates.extend(found);
                }
                Err(error) => problems.push(AddonProblem {
                    addon_id: answer.addon_id,
                    code: error.code,
                }),
            }
        }
        // The order in which addons answer changes each time, theirs does not.
        let place: HashMap<&str, usize> = hunt
            .asked
            .iter()
            .enumerate()
            .map(|(n, (id, _))| (&**id, n))
            .collect();
        candidates.sort_by_key(|c| place.get(&*c.source.addon_id).copied());
        let original = self.original_language(request).await;
        Ok(Shelves {
            complete: hunt.finished(),
            problems,
            ..arrange(
                candidates,
                &wish,
                original.as_deref(),
                request.source_id.as_ref(),
            )
        })
    }

    /// The language a title was made in, when it is known at once: from TMDB, else from the country
    /// written on its page. Files only name their language when it is another one.
    pub(crate) async fn original_language(&self, request: &PlayRequest) -> Option<String> {
        let (kind, id) = (&request.r#type, request.title_id());
        if let Ok(Ok(Some(details))) = timeout(SOON, self.tmdb_details(kind, &id)).await
            && details.original_language.is_some()
        {
            return details.original_language;
        }
        let page = self.page_at_hand(kind, &id).await;
        let country = page.and_then(|(page, _)| page.country.clone());
        if let Some(language) = country.as_deref().and_then(spoken_in) {
            return Some(language.to_owned());
        }
        let anime = self.is_anime(request, &id).await.unwrap_or(false);
        anime.then(|| "ja".to_owned())
    }
}

/// The language of the films of a country, from the first one written: `USA, UK` or `South Korea`.
fn spoken_in(countries: &str) -> Option<&'static str> {
    let first = countries.split(',').next()?.trim().to_lowercase();
    Some(match first.as_str() {
        "usa"
        | "us"
        | "united states"
        | "united states of america"
        | "uk"
        | "gb"
        | "united kingdom"
        | "canada"
        | "australia"
        | "ireland"
        | "new zealand" => "en",
        "france" => "fr",
        "japan" | "jp" => "ja",
        "south korea" | "korea" | "kr" => "ko",
        "spain" | "mexico" | "argentina" | "colombia" | "chile" => "es",
        "italy" => "it",
        "germany" | "austria" => "de",
        "brazil" | "portugal" => "pt",
        "russia" => "ru",
        "turkey" | "türkiye" => "tr",
        "china" | "taiwan" | "hong kong" => "zh",
        "poland" => "pl",
        "netherlands" => "nl",
        "sweden" => "sv",
        _ => return None,
    })
}

/// The same file of the same torrent, or the same address.
fn identity(candidate: &Candidate) -> String {
    match &candidate.target {
        Target::Torrent { hash, file_idx, .. } => format!("{hash}/{file_idx:?}"),
        Target::Link { url, .. } => url.to_string(),
        Target::Nothing => candidate.source.id.clone(),
    }
}

fn arrange(
    candidates: Vec<Candidate>,
    wish: &Wish,
    original: Option<&str>,
    named: Option<&String>,
) -> Shelves {
    let mut kept: Vec<Candidate> = Vec::new();
    let mut names: Vec<Vec<String>> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    let (mut hidden, mut duplicates) = (0, 0);
    for candidate in candidates {
        if let Some(code) = unwanted(&candidate.source, wish) {
            // The rest is a mistake of the addon: another video.
            hidden += u32::from(code == Code::HiddenBySettings);
            continue;
        }
        let name = candidate.source.addon_name.clone();
        match places.get(&identity(&candidate)) {
            Some(&place) => {
                duplicates += 1;
                if !names[place].contains(&name) {
                    names[place].push(name);
                }
                let known = &mut kept[place].source;
                known.seeders = known.seeders.max(candidate.source.seeders);
                known.ready = known.ready.max(candidate.source.ready);
                if named == Some(&candidate.source.id) {
                    known.id = candidate.source.id;
                }
            }
            None => {
                places.insert(identity(&candidate), kept.len());
                kept.push(candidate);
                names.push(vec![name]);
            }
        }
    }

    // A torrent that nobody is known to share most often never starts: it is only offered when there
    // is nothing else.
    let from_people = wish.torrent_room.is_some();
    let silent = |source: &Source| {
        let shared = source.seeders.is_some_and(|people| people > 0);
        from_people && source.kind == SourceKind::Torrent && source.ready.is_none() && !shared
    };
    let alive = |c: &&Candidate| refusal(&c.source, wish).is_none() && !silent(&c.source);
    let some_alive = kept.iter().any(|candidate| alive(&candidate));
    let problem = |source: &Source| {
        // The one being played answers for itself.
        let nobody = some_alive && silent(source) && named != Some(&source.id);
        refusal(source, wish).or(nobody.then_some(Code::NobodyShares))
    };

    let ranked = rank(&kept, wish, &HashSet::new());
    let order: HashMap<usize, usize> = ranked
        .iter()
        .enumerate()
        .map(|(place, (n, _))| (*n, place))
        .collect();
    let recommended = ranked.first().map(|(n, _)| *n);
    let choices = choices(&kept, wish, original);
    // By height, HDR first: a row with its place among the candidates.
    type Place = (Reverse<u16>, bool);
    let mut shelves: BTreeMap<Place, Vec<(usize, Row)>> = BTreeMap::new();
    for (n, (candidate, addon_names)) in kept.iter().zip(names).enumerate() {
        let source = &candidate.source;
        let release = &source.release;
        let row = Row {
            id: source.id.clone(),
            kind: source.kind,
            addon_names,
            height: release.resolution,
            hdr: release.hdr.clone(),
            origin: release.origin,
            codec: release.codec,
            audio: release.audio.clone(),
            channels: release.channels,
            languages: languages(&release.languages, original),
            size_bytes: release.size_bytes,
            seeders: source.seeders,
            ready: source.ready,
            pack: release.episodes.len() != 1 && !release.seasons.is_empty(),
            filename: source.filename.clone().or_else(|| first_line(source)),
            recommended: recommended == Some(n),
            last_used: wish.last_source.as_ref() == Some(&source.id),
            problem: problem(source),
        };
        let shelf = shelf_of(release);
        // Below HD, colors do not make a shelf.
        let sdr = row.hdr.is_empty() || shelf < 1080;
        shelves
            .entry((Reverse(shelf), sdr))
            .or_default()
            .push((n, row));
    }
    let shelves: Vec<Shelf> = shelves
        .into_iter()
        .map(|((Reverse(height), sdr), mut rows)| {
            // The ones that play in the order of `/play`. Then the others: in a language the user
            // understands, with many people.
            rows.sort_by_key(|(n, row)| {
                let place = order.get(n).copied().unwrap_or(usize::MAX);
                let foreign = is_foreign(&kept[*n].source.release.languages, &wish.preferences);
                (place, foreign, Reverse(row.seeders), row.size_bytes)
            });
            let sizes = || rows.iter().filter_map(|(_, row)| row.size_bytes);
            Shelf {
                id: match height {
                    UNKNOWN => "unknown".to_owned(),
                    LOW => "low".to_owned(),
                    _ if sdr => height.to_string(),
                    _ => format!("{height}_hdr"),
                },
                height: Some(height).filter(|h| *h > LOW),
                hdr: !sdr,
                smallest_bytes: sizes().min(),
                largest_bytes: sizes().max(),
                ready: rows.iter().filter(|(_, r)| r.ready == Some(true)).count() as u32,
                sources: rows.into_iter().map(|(_, row)| row).collect(),
            }
        })
        .collect();
    Shelves {
        complete: true,
        choices,
        filters: filters(&shelves),
        shelves,
        hidden,
        duplicates,
        problems: Vec::new(),
    }
}

const UNKNOWN: u16 = 0;
const LOW: u16 = 1;

fn first_line(source: &Source) -> Option<String> {
    let line = source.description.as_ref()?.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Heights in between go to the closest shelf below. A DVD never has more than 576 lines, and only
/// Blu-rays in full HD or more are copied untouched.
pub(crate) fn shelf_of(release: &Release) -> u16 {
    match release.resolution {
        None if release.origin == Some(Origin::Dvdrip) => LOW,
        None if release.origin == Some(Origin::BlurayRemux) => 1080,
        None => UNKNOWN,
        Some(4000..) => 4320,
        Some(2000..) => 2160,
        Some(1000..) => 1080,
        Some(700..) => 720,
        Some(_) => LOW,
    }
}

/// In words of the contract. Nothing announced is most often the original language: its name when
/// it is known.
fn languages(spoken: &[Language], original: Option<&str>) -> Vec<String> {
    let original = original.unwrap_or(ORIGINAL);
    let mut list: Vec<String> = Vec::new();
    for language in spoken {
        let word = match language {
            Language::Multi => "multi".to_owned(),
            Language::Vo | Language::Vostfr => original.to_owned(),
            _ => match language.code() {
                Some((code, Some(region))) => format!("{code}-{region}"),
                Some((code, None)) => code.to_owned(),
                None => continue,
            },
        };
        if !list.contains(&word) {
            list.push(word);
        }
    }
    // Files only name their language when it is not English, or when it was dubbed.
    if list.is_empty() {
        list.push(if original == ORIGINAL { "en" } else { original }.to_owned());
    }
    list
}

fn choices(candidates: &[Candidate], wish: &Wish, original: Option<&str>) -> Vec<Choice> {
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    let usable = candidates
        .iter()
        .filter(|c| refusal(&c.source, wish).is_none());
    for candidate in usable {
        for language in languages(&candidate.source.release.languages, original) {
            *count.entry(language).or_default() += 1;
        }
    }
    let mut found: Vec<(String, usize)> = count.into_iter().collect();
    // The ones the user prefers, then the ones with the most sources.
    let preferred = |language: &str| {
        let base = |code: &str| code.split('-').next().map(str::to_owned);
        let audio = &wish.preferences.audio;
        let exact = audio.iter().position(|p| p == language);
        exact.or_else(|| audio.iter().position(|p| base(p) == base(language)))
    };
    found.sort_by_key(|(language, count)| {
        (preferred(language).unwrap_or(usize::MAX), Reverse(*count))
    });
    found.truncate(MAX_LANGUAGES);
    let choice = |(language, _): (String, usize)| {
        let others: HashSet<String> = candidates
            .iter()
            .filter(|c| !languages(&c.source.release.languages, original).contains(&language))
            .map(|c| c.source.id.clone())
            .collect();
        let best = |pick_first, max_height: Option<u16>| {
            let mut wish = wish.clone();
            (wish.previous, wish.last_source) = (None, None);
            wish.preferences.pick_first = pick_first;
            let limits = [max_height, wish.preferences.max_height];
            wish.preferences.max_height = limits.into_iter().flatten().min();
            rank(candidates, &wish, &others).first().map(|(n, _)| *n)
        };
        let id = |n: usize| candidates[n].source.id.clone();
        let picture = best(PickFirst::Picture, None)?;
        let below = match shelf_of(&candidates[picture].source.release) {
            4320 => Some(2160),
            2160 => Some(1080),
            1080 => Some(720),
            _ => None,
        };
        Some(Choice {
            language,
            best_picture: id(picture),
            lighter: id(below.map_or(Some(picture), |h| best(PickFirst::Picture, Some(h)))?),
            smallest: id(best(PickFirst::Smallest, None)?),
        })
    };
    found.into_iter().filter_map(choice).collect()
}

fn filters(shelves: &[Shelf]) -> Filters {
    let rows = || shelves.iter().flat_map(|shelf| &shelf.sources);
    let count = |values: Vec<String>| {
        let mut count: BTreeMap<String, u32> = BTreeMap::new();
        for value in values {
            *count.entry(value).or_default() += 1;
        }
        let mut list: Vec<Filter> = count
            .into_iter()
            .map(|(value, count)| Filter { value, count })
            .collect();
        list.sort_by_key(|filter| Reverse(filter.count));
        list
    };
    let kind = |row: &Row| {
        let word = serde_json::to_value(row.kind).unwrap_or_default();
        word.as_str().unwrap_or_default().to_owned()
    };
    Filters {
        kinds: count(rows().map(kind).collect()),
        languages: count(rows().flat_map(|row| row.languages.clone()).collect()),
        addons: count(rows().flat_map(|row| row.addon_names.clone()).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::playback::sources::Obstacle;

    fn torrent(addon: &str, hash: &str, name: &str, gigabytes: u64, seeders: u32) -> Candidate {
        let mut release = Release::parse(name);
        release.size_bytes = Some(gigabytes * 1_000_000_000);
        Candidate {
            source: Source {
                id: format!("{addon}-{hash}"),
                addon_id: addon.to_owned(),
                addon_name: addon.to_owned(),
                kind: SourceKind::Torrent,
                obstacle: None,
                ready: Some(true),
                name: None,
                description: None,
                filename: Some(name.to_owned()),
                release,
                binge_group: None,
                open_url: None,
                youtube_id: None,
                seeders: Some(seeders),
            },
            target: Target::Torrent {
                hash: hash.to_owned(),
                file_idx: Some(0),
                trackers: vec![],
            },
            subtitles: vec![],
            given_by: "https://a.example".parse().unwrap(),
        }
    }

    fn many() -> Vec<Candidate> {
        vec![
            torrent("A", "1", "Show.S01E01.1080p.WEB-DL.x264-A.mkv", 2, 40),
            torrent(
                "A",
                "2",
                "Show.S01E01.2160p.HDR10.WEB-DL.x265-A.mkv",
                9,
                300,
            ),
            torrent(
                "A",
                "3",
                "Show.S01E01.MULTi.VFF.1080p.HDR10.BluRay.x265-A.mkv",
                5,
                12,
            ),
            torrent("A", "4", "Show.S01E01.720p.WEB-DL.x264-A.mkv", 1, 5),
            torrent(
                "A",
                "5",
                "Show.S01E01.English.1080p.WEB-DL.x264-B.mkv",
                3,
                90,
            ),
            torrent("A", "6", "Show.S01E01.480p.WEB-DL.x264-B.mkv", 1, 2),
            torrent(
                "B",
                "2",
                "Show.S01E01.2160p.HDR10.WEB-DL.x265-A.mkv",
                9,
                350,
            ),
            torrent("B", "7", "Show.S01E09.1080p.WEB-DL.x264-A.mkv", 2, 40),
            torrent("B", "8", "Show.S01E01.1080p.HDTS.x264-A.mkv", 2, 40),
            torrent("B", "9", "Show.S01.FRENCH.2160p.WEB-DL.x265-A.mkv", 7, 1),
            torrent("B", "10", "Show S01E01", 1, 1),
        ]
    }

    fn wish() -> Wish {
        let mut wish = Wish {
            season: Some(1),
            episode: Some(1),
            ..Wish::default()
        };
        wish.preferences.hide_cinema = true;
        wish
    }

    #[test]
    fn a_disc_says_its_quality_and_a_file_without_name_keeps_its_text() {
        let shelf = |name: &str| {
            let mut candidate = torrent("A", "1", name, 5, 1);
            candidate.source.filename = None;
            candidate.source.description = Some(format!("{name}\n👤 1"));
            let found = arrange(vec![candidate], &Wish::default(), None, None);
            let row = &found.shelves[0].sources[0];
            assert_eq!(row.filename.as_deref(), Some(name));
            found.shelves[0].id.clone()
        };
        assert_eq!(shelf("Inception[2010]DvDrip-aXXo"), "low");
        assert_eq!(shelf("Inception 2010 BDRemux"), "1080");
        assert_eq!(shelf("Inception 2010"), "unknown");
    }

    #[test]
    fn each_quality_has_its_shelf_the_best_first() {
        let found = arrange(many(), &wish(), None, None);
        let ids: Vec<_> = found.shelves.iter().map(|s| &*s.id).collect();
        assert_eq!(
            ids,
            [
                "2160_hdr", "2160", "1080_hdr", "1080", "720", "low", "unknown"
            ]
        );
        assert_eq!(found.hidden, 1, "filmed in a cinema");
        assert!(found.shelves.iter().all(|s| !s.sources.is_empty()));
        let full_hd = &found.shelves[3];
        assert_eq!(full_hd.sources.len(), 2);
        assert_eq!(full_hd.sources[0].id, "A-5", "English is preferred");
        assert_eq!(full_hd.smallest_bytes, Some(2_000_000_000));
        assert_eq!(full_hd.largest_bytes, Some(3_000_000_000));
        assert!(found.shelves[1].sources[0].pack, "a whole season");
        let recommended: Vec<_> = found
            .shelves
            .iter()
            .flat_map(|s| &s.sources)
            .filter(|row| row.recommended)
            .collect();
        assert_eq!(recommended.len(), 1);
    }

    #[test]
    fn the_same_file_appears_once_with_everyone_who_offers_it() {
        let found = arrange(many(), &wish(), None, None);
        assert_eq!(found.duplicates, 1);
        let row = &found.shelves[0].sources[0];
        assert_eq!(row.addon_names, ["A", "B"]);
        assert_eq!(row.seeders, Some(350));
        let named = "B-2".to_owned();
        let found = arrange(many(), &wish(), None, Some(&named));
        assert_eq!(
            found.shelves[0].sources[0].id, named,
            "the one being played"
        );
    }

    #[test]
    fn a_torrent_that_nobody_is_known_to_share_is_the_last_resort() {
        let wish = Wish {
            torrent_room: Some(u64::MAX),
            ..wish()
        };
        let of = |people: [Option<u32>; 2]| {
            let mut two = many();
            two.truncate(2);
            for (candidate, seeders) in two.iter_mut().zip(people) {
                (candidate.source.ready, candidate.source.seeders) = (None, seeders);
            }
            let found = arrange(two, &wish, None, None);
            let rows = found.shelves.into_iter().flat_map(|shelf| shelf.sources);
            let mut rows: Vec<_> = rows.map(|row| (row.id, row.problem)).collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            [rows[0].1, rows[1].1]
        };
        let nobody = Some(Code::NobodyShares);
        assert_eq!(of([Some(40), None]), [None, nobody]);
        assert_eq!(of([Some(40), Some(0)]), [None, nobody]);
        // Nothing better: they are worth a try.
        assert_eq!(of([None, None]), [None, None]);
    }

    #[test]
    fn three_simple_choices_for_each_language() {
        let found = arrange(many(), &wish(), Some("ja"), None);
        let languages: Vec<_> = found.choices.iter().map(|c| &*c.language).collect();
        assert_eq!(languages[0], "en");
        assert_eq!(languages.len(), 3);
        let original = found.choices.iter().find(|c| c.language == "ja");
        let original = original.unwrap();
        assert_eq!(original.best_picture, "A-2");
        assert_eq!(original.lighter, "A-1");
        assert_eq!(original.smallest, "A-4");
    }

    #[test]
    fn without_debrid_the_sources_are_shown_with_the_reason() {
        let mut candidates = many();
        for candidate in &mut candidates {
            candidate.source.obstacle = Some(Obstacle::NeedsDebrid);
        }
        let found = arrange(candidates, &wish(), None, None);
        assert!(found.choices.is_empty());
        let rows = found.shelves.iter().flat_map(|s| &s.sources);
        assert!(rows.clone().count() > 5);
        assert!(rows.clone().all(|r| r.problem == Some(Code::DebridMissing)));
        assert!(rows.clone().all(|r| !r.recommended));
        let full_hd: Vec<_> = found.shelves[3].sources.iter().map(|r| r.seeders).collect();
        assert_eq!(full_hd, [Some(90), Some(40)], "many people first");
    }

    #[test]
    fn filters_say_how_many_they_keep() {
        let found = arrange(many(), &wish(), None, None);
        let addons: Vec<_> = found
            .filters
            .addons
            .iter()
            .map(|f| (&*f.value, f.count))
            .collect();
        assert_eq!(addons, [("A", 6), ("B", 3)]);
        assert_eq!(found.filters.kinds[0].value, "torrent");
        assert!(found.filters.languages.iter().any(|f| f.value == "fr-FR"));
    }

    #[test]
    fn a_file_without_a_language_speaks_the_one_of_its_film() {
        let files = || {
            vec![
                torrent("a", "1", "Dune.2021.1080p.WEB-DL.x264", 2, 50),
                torrent("a", "2", "Dune.2021.FRENCH.1080p.WEB-DL.x264", 2, 50),
            ]
        };
        let spoken = |original| {
            let shelves = arrange(files(), &Wish::default(), original, None).shelves;
            let mut all: Vec<String> = shelves[0]
                .sources
                .iter()
                .flat_map(|row| row.languages.clone())
                .collect();
            all.sort();
            all
        };
        assert_eq!(spoken(Some("en")), ["en", "fr"]);
        assert_eq!(spoken(Some("ja")), ["fr", "ja"]);
        assert_eq!(spoken(None), ["en", "fr"]);
        assert_eq!(spoken_in("USA, UK"), Some("en"));
        assert_eq!(spoken_in("South Korea"), Some("ko"));
        assert_eq!(spoken_in("Atlantis"), None);
    }
}
