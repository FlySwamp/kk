// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/skip/SkipIntroRepository.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/skip/SkipModels.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/skip/SkipIntervalLookup.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/skip/PlayerNextEpisodeRules.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/ChapterSkipIntervals.kt
//! Parts of a video that can be skipped, asked to community services or read in the chapters of its
//! file, and when to offer the next episode.

use std::sync::LazyLock;
use std::time::Duration;

use regex::RegexSet;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use url::Url;
use utoipa::ToSchema;

use crate::Core;
use crate::error::Code;
use crate::network::client::{Call, Reply};
use crate::storage::cache::{DAY, Keep};

/// A 404 is kept like an answer: hence the short freshness.
const KEEP: Keep = Keep {
    fresh: DAY,
    stale: 90 * DAY,
};
const BOUND: Duration = Duration::from_secs(8);

/// A part of a video that can be skipped. Milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Segment {
    pub kind: SegmentKind,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    Recap,
    Intro,
    Credits,
    /// A scene after the credits: never skipped.
    AfterCredits,
}

/// A chapter of a file, as the player reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub start_ms: u64,
    pub title: String,
}

/// What the services need to know about a video.
#[derive(Debug, Clone, Copy)]
pub struct Video<'a> {
    pub kind: &'a str,
    pub title_id: &'a str,
    pub video_id: &'a str,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
enum Lookup<'a> {
    Movie(&'a str),
    Episode {
        imdb: &'a str,
        season: u32,
        episode: u32,
    },
    /// `source` is the name the id service gives to the site of `id`.
    Anime {
        source: &'static str,
        id: u64,
        episode: u32,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct IntroDb {
    intro: Option<IntroDbSegment>,
    recap: Option<IntroDbSegment>,
    outro: Option<IntroDbSegment>,
    post_credits: Option<IntroDbSegment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IntroDbSegment {
    start_sec: Option<f64>,
    end_sec: Option<f64>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AniSkip {
    #[serde(default)]
    results: Vec<AniSkipResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipResult {
    interval: AniSkipInterval,
    skip_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipInterval {
    start_time: f64,
    end_time: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ids {
    imdb: Option<String>,
    myanimelist: Option<u64>,
    #[serde(rename = "thetvdb-season")]
    tvdb_season: Option<i64>,
    media: Option<String>,
}

impl Core {
    /// Never an error and never long: a service that is down only means fewer buttons.
    pub async fn segments(&self, video: &Video<'_>) -> Vec<Segment> {
        // Each service is bounded on its own: a mute one does not lose what the others found.
        let until = Instant::now() + BOUND;
        let (first, second) = match lookup(video) {
            None => return Vec::new(),
            Some(Lookup::Movie(imdb)) => {
                (within(until, self.introdb(imdb, None)).await, Vec::new())
            }
            Some(Lookup::Episode {
                imdb,
                season,
                episode,
            }) => futures::join!(
                within(until, self.introdb(imdb, Some((season, episode)))),
                within(until, self.aniskip_of_season(imdb, season, episode)),
            ),
            Some(Lookup::Anime {
                source,
                id,
                episode,
            }) => {
                let ids = within(until, self.ids_of(source, id));
                let introdb = async |ids: Option<Ids>| match ids {
                    Some(Ids {
                        imdb: Some(imdb),
                        tvdb_season: Some(season),
                        ..
                    }) => match u32::try_from(season) {
                        Ok(season) => {
                            within(until, async {
                                // IntroDB counts by season: a second part starts at 1 only here.
                                match self.anime_of_season(&imdb, season).await {
                                    Some(_) => self.introdb(&imdb, Some((season, episode))).await,
                                    None => Vec::new(),
                                }
                            })
                            .await
                        }
                        Err(_) => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                if source == "myanimelist" {
                    // AniSkip does not have to wait for the ids.
                    futures::join!(
                        async { introdb(ids.await).await },
                        within(until, self.aniskip(id, episode)),
                    )
                } else {
                    let ids = ids.await;
                    let mal = ids.as_ref().and_then(|ids| ids.myanimelist);
                    futures::join!(introdb(ids), async {
                        match mal {
                            Some(mal) => within(until, self.aniskip(mal, episode)).await,
                            None => Vec::new(),
                        }
                    })
                }
            }
        };
        merge(first, second)
    }

    async fn introdb(&self, imdb: &str, episode: Option<(u32, u32)>) -> Vec<Segment> {
        let (key, query) = match episode {
            Some((season, episode)) => (
                format!("introdb|{imdb}|{season}|{episode}"),
                vec![
                    ("imdb_id", imdb.to_owned()),
                    ("season", season.to_string()),
                    ("episode", episode.to_string()),
                ],
            ),
            None => (
                format!("introdb|{imdb}|movie"),
                vec![
                    ("imdb_id", imdb.to_owned()),
                    ("is_movie", "true".to_owned()),
                ],
            ),
        };
        let answer: IntroDb = self
            .ask_skips(key, &self.tuning.introdb, "segments", &query)
            .await;
        [
            (SegmentKind::Recap, answer.recap),
            (SegmentKind::Intro, answer.intro),
            (SegmentKind::Credits, answer.outro),
            (SegmentKind::AfterCredits, answer.post_credits),
        ]
        .into_iter()
        .filter_map(|(kind, found)| {
            let found = found?;
            let start = found.start_ms.or(found.start_sec.map(|s| s * 1000.0))?;
            let end = found.end_ms.or(found.end_sec.map(|s| s * 1000.0))?;
            segment(kind, start, end)
        })
        .collect()
    }

    async fn aniskip(&self, mal: u64, episode: u32) -> Vec<Segment> {
        let mut query: Vec<_> = ["op", "ed", "recap", "mixed-op", "mixed-ed"]
            .map(|kind| ("types", kind.to_owned()))
            .into();
        query.push(("episodeLength", "0".to_owned()));
        let mut answer: AniSkip = self
            .ask_skips(
                format!("aniskip|{mal}|{episode}"),
                &self.tuning.aniskip,
                &format!("v2/skip-times/{mal}/{episode}"),
                &query,
            )
            .await;
        // The merge keeps the first of each kind: plain ones go before mixed ones.
        answer
            .results
            .sort_by_key(|result| result.skip_type.starts_with("mixed-"));
        answer
            .results
            .into_iter()
            .filter_map(|result| {
                let kind = match result.skip_type.as_str() {
                    "op" | "mixed-op" => SegmentKind::Intro,
                    "ed" | "mixed-ed" => SegmentKind::Credits,
                    "recap" => SegmentKind::Recap,
                    _ => return None,
                };
                let at = result.interval;
                segment(kind, at.start_time * 1000.0, at.end_time * 1000.0)
            })
            .collect()
    }

    async fn aniskip_of_season(&self, imdb: &str, season: u32, episode: u32) -> Vec<Segment> {
        match self.anime_of_season(imdb, season).await {
            Some(Some(mal)) => self.aniskip(mal, episode).await,
            _ => Vec::new(),
        }
    }

    /// The MyAnimeList id of a season that is exactly one anime. With several parts, each counts its
    /// episodes from 1, and a number would mean two different episodes.
    async fn anime_of_season(&self, imdb: &str, season: u32) -> Option<Option<u64>> {
        let entries: Vec<Ids> = self
            .ask_skips(
                format!("ids|imdb|{imdb}"),
                &self.tuning.anime_ids,
                "api/v2/imdb",
                &[("id", imdb.to_owned())],
            )
            .await;
        let mut matches = entries.iter().filter(|ids| {
            ids.tvdb_season == Some(season.into()) && ids.media.as_deref() == Some("TV")
        });
        match (matches.next(), matches.next()) {
            (Some(only), None) => Some(only.myanimelist),
            _ => None,
        }
    }

    async fn ids_of(&self, source: &str, id: u64) -> Option<Ids> {
        self.ask_skips(
            format!("ids|{source}|{id}"),
            &self.tuning.anime_ids,
            "api/v2/ids",
            &[("source", source.to_owned()), ("id", id.to_string())],
        )
        .await
    }

    /// What a service says, from the cache when possible. Nothing when it does not know or fails.
    async fn ask_skips<T>(&self, key: String, base: &Url, path: &str, query: &[(&str, String)]) -> T
    where
        T: Serialize + DeserializeOwned + Clone + Default + Send + Sync + 'static,
    {
        let Ok(mut url) = base.join(path) else {
            return T::default();
        };
        url.query_pairs_mut().extend_pairs(query);
        let answer = self
            .cached(&format!("segments|{key}"), KEEP, "", async move |core| {
                let mut call = Call::get(url);
                call.limits.attempt = Duration::from_secs(4);
                call.limits.total = Duration::from_secs(6);
                match core.net.send(call).await.and_then(Reply::ok) {
                    Err(error) if error.code == Code::NotFound => Ok(T::default()),
                    reply => reply?.json(),
                }
            })
            .await;
        match answer {
            Ok(answer) => answer.as_ref().clone(),
            Err(error) => {
                tracing::debug!(%error, "no segments from a service");
                T::default()
            }
        }
    }
}

async fn within<T: Default>(until: Instant, service: impl Future<Output = T>) -> T {
    timeout_at(until, service).await.unwrap_or_default()
}

fn lookup<'a>(video: &Video<'a>) -> Option<Lookup<'a>> {
    let parts: Vec<&str> = video.video_id.trim().split(':').collect();
    let first = parts.first().copied()?;
    let number = |at: usize| parts.get(at)?.parse::<u32>().ok();
    let source = match first.to_ascii_lowercase().as_str() {
        "kitsu" => "kitsu",
        "mal" => "myanimelist",
        "anilist" => "anilist",
        "anidb" => "anidb",
        name => {
            let digits = name.strip_prefix("tt")?;
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            if video.kind == "movie" {
                return Some(Lookup::Movie(first));
            }
            return Some(Lookup::Episode {
                imdb: first,
                season: video.season.or_else(|| number(1))?,
                episode: video.episode.or_else(|| number(2))?,
            });
        }
    };
    let embedded = (parts.len() >= 3)
        .then(|| number(parts.len() - 1))
        .flatten();
    Some(Lookup::Anime {
        source,
        id: parts.get(1)?.parse().ok()?,
        episode: video.episode.or(embedded)?,
    })
}

fn segment(kind: SegmentKind, start: f64, end: f64) -> Option<Segment> {
    (start >= 0.0 && end > start && end.is_finite()).then(|| Segment {
        kind,
        start_ms: start.round() as u64,
        end_ms: end.round() as u64,
    })
}

/// Only titles that are the name of the part itself: `The Opening` is a scene. In the order of
/// `parts_of_chapters`.
#[allow(clippy::expect_used)] // constants, covered by the tests
static CHAPTERS: LazyLock<RegexSet> = LazyLock::new(|| {
    let song = "(\\s*[-:|(\"\u{2013}\u{2014}].*)?";
    RegexSet::new([
        r"(?i)(post|mid|after)[\s-]credits".to_owned(),
        format!(r"(?i)^\s*op(ening)?(\s*(credits|theme))?\s*\d*{song}\s*$"),
        format!(r"(?i)^\s*(ed|ending)(\s*(credits|theme))?\s*\d*{song}\s*$"),
        r"(?i)^\s*((end|closing)\s*)?credits\s*$".to_owned(),
        r"(?i)^\s*(recap|previously(\s+on.*)?)\s*$".to_owned(),
        r"(?i)^\s*intro\s*$".to_owned(),
    ])
    .expect("constant patterns")
});

/// What the chapters of a file say. They are exact: they were cut for this very file.
pub fn parts_of_chapters(chapters: &[Chapter], duration_ms: u64) -> Vec<Segment> {
    // Which pattern, first match first.
    let named: Vec<Option<usize>> = chapters
        .iter()
        .map(|chapter| CHAPTERS.matches(&chapter.title).iter().next())
        .collect();
    // Beside a real opening, "Intro" is a scene before it.
    let opening = named.contains(&Some(1));
    let ends = chapters.iter().skip(1).map(|chapter| chapter.start_ms);
    let found = chapters.iter().zip(ends.chain([duration_ms])).zip(named);
    let found = found.filter_map(|((chapter, end_ms), named)| {
        let (kind, longest_s) = match named? {
            0 => (SegmentKind::AfterCredits, u64::MAX),
            1 => (SegmentKind::Intro, 240),
            2 => (SegmentKind::Credits, 240),
            3 => (SegmentKind::Credits, 900),
            4 => (SegmentKind::Recap, 240),
            _ if opening => return None,
            _ => (SegmentKind::Intro, 240),
        };
        let long_ms = end_ms.checked_sub(chapter.start_ms)?;
        (long_ms >= 5_000 && long_ms / 1000 <= longest_s).then_some(Segment {
            kind,
            start_ms: chapter.start_ms,
            end_ms,
        })
    });
    // A single chapter is the whole file.
    if chapters.len() < 2 {
        Vec::new()
    } else {
        found.collect()
    }
}

/// One segment of each kind, the first list having priority. Credits stop where a scene starts.
pub(crate) fn merge(first: Vec<Segment>, second: Vec<Segment>) -> Vec<Segment> {
    let mut chosen: Vec<Segment> = Vec::new();
    for found in first.into_iter().chain(second) {
        if chosen.iter().all(|c| c.kind != found.kind) {
            chosen.push(found);
        }
    }
    let scene = chosen
        .iter()
        .find(|s| s.kind == SegmentKind::AfterCredits)
        .map(|s| (s.start_ms, s.end_ms));
    if let Some((start, end)) = scene {
        for credits in chosen.iter_mut().filter(|s| s.kind == SegmentKind::Credits) {
            if start < credits.end_ms && end > credits.start_ms {
                credits.end_ms = start;
            }
        }
        chosen.retain(|s| s.end_ms > s.start_ms);
    }
    chosen.sort_by_key(|s| s.start_ms);
    chosen
}

/// Where the content ends: 5 seconds before the credits, or at 90 % when nobody knows them. Credits
/// in the first half are a mistake of whoever sent them.
pub fn content_end_ms(credits_start_ms: Option<u64>, duration_ms: u64) -> u64 {
    credits_start_ms
        .filter(|start| (duration_ms / 2..duration_ms).contains(start))
        .map(|start| start.saturating_sub(5_000))
        .filter(|end| *end > 0)
        .unwrap_or(duration_ms - duration_ms / 10)
}

/// Start of the credits in these segments.
pub fn credits_start_ms(segments: &[Segment]) -> Option<u64> {
    segments
        .iter()
        .filter(|s| s.kind == SegmentKind::Credits)
        .map(|s| s.start_ms)
        .min()
}

/// When to offer the next episode. `None` for a video without a real duration.
/// `before_end_ms` 0 means at the credits.
pub fn next_shown_at_ms(segments: &[Segment], duration_ms: u64, before_end_ms: u64) -> Option<u64> {
    // Shorter videos are the clips that stand in for a missing one.
    if duration_ms < 121_000 {
        return None;
    }
    let without_credits = duration_ms.saturating_sub(before_end_ms.max(30_000));
    // Segments of a longer release can start after the end of this file.
    let credits = || {
        segments
            .iter()
            .filter(|s| s.kind == SegmentKind::Credits && s.start_ms < duration_ms)
    };
    let (Some(start), Some(end)) = (
        credits().map(|s| s.start_ms).min(),
        credits().map(|s| s.end_ms).max(),
    ) else {
        return Some(without_credits);
    };
    let scene = segments
        .iter()
        .filter(|s| {
            s.kind == SegmentKind::AfterCredits && s.start_ms >= end && s.start_ms < duration_ms
        })
        .min_by_key(|s| s.start_ms);
    let user = duration_ms.saturating_sub(before_end_ms);
    if let Some(scene) = scene {
        let after_scene = scene.end_ms.min(duration_ms).max(user);
        return Some(after_scene.min(duration_ms - 1_000));
    }
    let tail = duration_ms.saturating_sub(end);
    if tail > 5_000 && tail > before_end_ms {
        return Some(without_credits);
    }
    Some(start.min(user))
}

#[cfg(test)]
mod tests {
    use super::SegmentKind::{AfterCredits, Credits, Intro, Recap};
    use super::*;

    #[test]
    fn chapters_give_the_parts_that_bear_their_name() {
        const MINUTE: u64 = 60_000;
        let read = |list: &[(u64, &str)], minutes: u64| {
            let chapters: Vec<Chapter> = list
                .iter()
                .map(|(start_ms, title)| Chapter {
                    start_ms: *start_ms,
                    title: (*title).to_owned(),
                })
                .collect();
            let parts = parts_of_chapters(&chapters, minutes * MINUTE).into_iter();
            parts
                .map(|p| (p.kind, p.start_ms / 1000, p.end_ms / 1000))
                .collect::<Vec<_>>()
        };
        use SegmentKind::{AfterCredits, Credits, Intro, Recap};
        let anime = [
            (0, "Previously on..."),
            (60_000, "OP - Gurenge"),
            (150_000, "Part A"),
            (1_320_000, "Ending 2"),
            (1_410_000, "Preview"),
        ];
        assert_eq!(
            read(&anime, 24),
            [(Recap, 0, 60), (Intro, 60, 150), (Credits, 1320, 1410)]
        );
        // "Intro" counts only without an opening.
        let intro = [(0, "Intro"), (90_000, "Episode"), (1_380_000, "credits")];
        assert_eq!(read(&intro, 24), [(Intro, 0, 90), (Credits, 1380, 1440)]);
        let both = [(0, "Intro"), (60_000, "Opening"), (150_000, "Episode")];
        assert_eq!(read(&both, 24), [(Intro, 60, 150)]);
        let movie = [
            (0, "Movie"),
            (5_520_000, "End Credits"),
            (5_700_000, "Post-Credits Scene"),
        ];
        assert_eq!(
            read(&movie, 100),
            [(Credits, 5520, 5700), (AfterCredits, 5700, 6000)]
        );
        // Scenes, parts too short or too long, and a single chapter.
        for none in [
            &[
                (0, "The Opening"),
                (90_000, "Alternate Ending"),
                (180_000, "Chapter 3"),
            ][..],
            &[(0, "Episode"), (1_300_000, "OP"), (1_302_000, "Part B")],
            &[(0, "OP"), (300_000, "Episode")],
            &[(0, "OP")],
            &[],
        ] {
            assert_eq!(read(none, 24), [], "{none:?}");
        }
    }

    fn part(kind: SegmentKind, start_s: u64, end_s: u64) -> Segment {
        Segment {
            kind,
            start_ms: start_s * 1000,
            end_ms: end_s * 1000,
        }
    }

    fn found(video_id: &str, season: Option<u32>, episode: Option<u32>) -> Option<Lookup<'_>> {
        lookup(&Video {
            kind: "series",
            title_id: "",
            video_id,
            season,
            episode,
        })
    }

    fn anime(source: &'static str, id: u64, episode: u32) -> Option<Lookup<'static>> {
        Some(Lookup::Anime {
            source,
            id,
            episode,
        })
    }

    #[test]
    fn ids_say_which_episode_to_look_up() {
        let imdb = Some(Lookup::Episode {
            imdb: "tt1234567",
            season: 2,
            episode: 4,
        });
        assert_eq!(found("tt1234567:2:4", Some(2), Some(4)), imdb);
        assert_eq!(found("tt1234567:2:4", None, None), imdb);
        assert_eq!(
            found("mal:62322:4", Some(1), None),
            anime("myanimelist", 62322, 4)
        );
        assert_eq!(
            found("mal:63375:1:5", Some(1), Some(5)),
            anime("myanimelist", 63375, 5)
        );
        assert_eq!(found("kitsu:12345:8", None, None), anime("kitsu", 12345, 8));
    }

    #[test]
    fn unsupported_or_incomplete_ids_look_up_nothing() {
        for id in ["tmdb:123", "mal:62322", "kitsu:x:1", "tt", "ttabc:1:2", ""] {
            assert_eq!(found(id, Some(1), None), None, "{id}");
        }
    }

    #[test]
    fn the_first_service_has_priority_for_the_same_kind() {
        let first = vec![part(Intro, 90, 180)];
        let second = vec![part(Intro, 85, 175)];
        assert_eq!(merge(first.clone(), second), first);
    }

    #[test]
    fn the_second_service_fills_the_missing_kinds() {
        let first = vec![part(Intro, 90, 180)];
        let second = vec![part(Intro, 85, 175), part(Recap, 0, 60)];
        assert_eq!(
            merge(first, second),
            [part(Recap, 0, 60), part(Intro, 90, 180)]
        );
    }

    #[test]
    fn an_empty_side_changes_nothing() {
        let one = vec![part(Intro, 85, 175)];
        assert_eq!(merge(one.clone(), Vec::new()), one);
        assert_eq!(merge(Vec::new(), one.clone()), one);
        assert!(merge(Vec::new(), Vec::new()).is_empty());
    }

    #[test]
    fn a_scene_after_the_credits_survives_the_merge() {
        let merged = merge(
            vec![
                part(Recap, 0, 55),
                part(Intro, 90, 180),
                part(Credits, 1300, 1380),
            ],
            vec![part(Credits, 1280, 1380), part(AfterCredits, 1380, 1440)],
        );
        assert_eq!(
            merged,
            [
                part(Recap, 0, 55),
                part(Intro, 90, 180),
                part(Credits, 1300, 1380),
                part(AfterCredits, 1380, 1440)
            ]
        );
    }

    #[test]
    fn credits_stop_where_the_scene_starts() {
        let cut = merge(
            vec![part(Credits, 5400, 5800), part(AfterCredits, 5700, 5800)],
            Vec::new(),
        );
        assert_eq!(
            cut,
            [part(Credits, 5400, 5700), part(AfterCredits, 5700, 5800)]
        );
        let gone = merge(
            vec![part(Credits, 5700, 5750), part(AfterCredits, 5600, 5800)],
            Vec::new(),
        );
        assert_eq!(gone, [part(AfterCredits, 5600, 5800)]);
    }

    #[test]
    fn the_content_ends_five_seconds_before_the_credits() {
        let both = [part(Credits, 1620, 1750), part(Credits, 1584, 1700)];
        assert_eq!(credits_start_ms(&both), Some(1_584_000));
        assert_eq!(content_end_ms(Some(1_584_000), 1_800_000), 1_579_000);
        assert_eq!(content_end_ms(Some(1_100_000), 1_200_000), 1_095_000);
        assert_eq!(content_end_ms(Some(7_100_000), 7_200_000), 7_095_000);
    }

    #[test]
    fn without_usable_credits_the_content_ends_at_ninety_percent() {
        assert_eq!(credits_start_ms(&[part(Intro, 90, 180)]), None);
        for start in [None, Some(0), Some(3_000), Some(1_900_000)] {
            assert_eq!(content_end_ms(start, 1_800_000), 1_620_000, "{start:?}");
        }
        assert_eq!(content_end_ms(Some(1_584_000), 0), 0);
    }

    const LENGTH: u64 = 2_428_000;

    #[test]
    fn without_credits_the_next_episode_is_offered_before_the_end() {
        assert_eq!(next_shown_at_ms(&[], LENGTH, 0), Some(2_398_000));
        assert_eq!(next_shown_at_ms(&[], LENGTH, 60_000), Some(2_368_000));
        assert_eq!(next_shown_at_ms(&[], 120_999, 0), None);
    }

    #[test]
    fn credits_of_a_longer_release_are_ignored() {
        for credits in [part(Credits, 2506, 2531), part(Credits, 2428, 2531)] {
            assert_eq!(next_shown_at_ms(&[credits], LENGTH, 0), Some(2_398_000));
        }
    }

    #[test]
    fn the_next_episode_waits_for_the_scene_after_the_credits() {
        let parts = [
            part(Credits, 2350, 2400),
            part(AfterCredits, 2401, 2420),
            part(Credits, 2506, 2531),
        ];
        assert_eq!(next_shown_at_ms(&parts, LENGTH, 30_000), Some(2_420_000));
        assert_eq!(next_shown_at_ms(&parts, LENGTH, 0), Some(LENGTH - 1_000));
    }

    #[test]
    fn credits_that_end_the_file_offer_the_next_episode_as_they_start() {
        let parts = [part(Credits, 2506, 2531)];
        assert_eq!(next_shown_at_ms(&parts, 2_533_000, 0), Some(2_506_000));
        assert_eq!(next_shown_at_ms(&parts, 2_533_000, 60_000), Some(2_473_000));
    }

    #[test]
    fn something_unknown_after_the_credits_delays_the_next_episode() {
        let parts = [part(Credits, 2400, 2520)];
        assert_eq!(next_shown_at_ms(&parts, 2_600_000, 0), Some(2_570_000));
        assert_eq!(next_shown_at_ms(&parts, 2_600_000, 60_000), Some(2_540_000));
    }
}
