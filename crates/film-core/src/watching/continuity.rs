// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/watching/domain/SeriesContinuity.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/watching/domain/WatchingPolicies.kt

//! What to watch now in a series: the episode left in the middle, or the one after the last
//! finished. Works on ranks (the order of what the user did), never on the clock.

use std::collections::HashMap;

use crate::catalog::content::Episode;
use crate::storage::cache::DAY;

/// A new season not out yet is only shown this long before.
const NEXT_SEASON_WINDOW: i64 = 7 * DAY;

/// What the history says about one video.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Viewed {
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// Of the last playback.
    pub rank: i64,
    pub updated_at: i64,
    pub duration_ms: u64,
    /// Where to start again, when the last playback left it in the middle.
    pub resume_ms: Option<u64>,
    /// When it was last finished. Absent when it never was.
    pub finished_rank: Option<i64>,
    pub finished_times: u32,
}

impl Viewed {
    fn place(&self) -> (u32, u32) {
        (self.season.unwrap_or(0), self.episode.unwrap_or(0))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stand<'a> {
    /// Left in the middle.
    Resume(&'a Viewed),
    /// After the last one finished.
    Next(&'a Episode),
    /// Nothing watched yet.
    Start(&'a Episode),
    /// Everything was watched.
    Again(&'a Episode),
    Nothing,
}

fn season_of(episode: &Episode) -> u32 {
    episode.season.unwrap_or(0)
}

fn sorted(episodes: &[Episode]) -> Vec<&Episode> {
    let mut sorted: Vec<_> = episodes.iter().collect();
    sorted.sort_by_key(|e| (season_of(e), e.episode.unwrap_or(0)));
    sorted
}

pub fn is_released(episode: &Episode, now: i64) -> bool {
    episode.released_at.is_none_or(|at| at <= now)
}

/// Inside a season, an episode without a date is out. The first ones of the next season need a date:
/// addons announce seasons long before.
fn may_follow(season: u32, next: &Episode, now: i64, unreleased: bool) -> bool {
    if season_of(next) == season {
        return unreleased || is_released(next, now);
    }
    let limit = if unreleased { NEXT_SEASON_WINDOW } else { 0 };
    next.released_at.is_some_and(|at| at <= now + limit)
}

/// The episode after this one. `unreleased` also accepts the ones not out yet.
pub fn next_episode<'a>(
    episodes: &'a [Episode],
    video_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    now: i64,
    unreleased: bool,
) -> Option<&'a Episode> {
    let sorted = sorted(episodes);
    let by_id = sorted.iter().position(|e| e.video_id == video_id);
    let by_number = || {
        episode?;
        let same = |e: &&Episode| season_of(e) == season.unwrap_or(0) && e.episode == episode;
        sorted.iter().position(same)
    };
    // Some services count an anime as one long season, and the addon cuts it in several.
    let by_total = || {
        let main: Vec<_> = sorted.iter().filter(|e| season_of(e) > 0).collect();
        let several = main.first().map(|e| season_of(e)) != main.last().map(|e| season_of(e));
        let nth = usize::try_from(episode?.checked_sub(1)?).ok()?;
        let found = main
            .get(nth)
            .filter(|_| several && season.unwrap_or(1) == 1)?;
        sorted.iter().position(|e| e.video_id == found.video_id)
    };
    let at = by_id.or_else(by_number).or_else(by_total)?;
    let watched = season_of(sorted[at]);
    sorted[at + 1..]
        .iter()
        .find(|e| season_of(e) > 0 && may_follow(watched, e, now, unreleased))
        .copied()
}

/// The first episode to watch: the one the addon advises, or the first out.
fn first_episode<'a>(
    episodes: &'a [Episode],
    advised: Option<&str>,
    now: i64,
) -> Option<&'a Episode> {
    let released: Vec<_> = sorted(episodes)
        .into_iter()
        .filter(|e| is_released(e, now))
        .collect();
    let advised = released.iter().find(|e| Some(&*e.video_id) == advised);
    let main = || released.iter().find(|e| season_of(e) > 0);
    advised.or_else(main).or(released.first()).copied()
}

type Place = (u32, u32);

/// Season and episode of a video, from the page when it is there: a line written while the page
/// could not be read has no season.
fn places<'a>(videos: &'a [Viewed], episodes: &'a [Episode]) -> HashMap<&'a str, Place> {
    let mut places: HashMap<&str, Place> =
        videos.iter().map(|v| (&*v.video_id, v.place())).collect();
    for episode in episodes {
        if let Some(place) = places.get_mut(&*episode.video_id) {
            *place = (season_of(episode), episode.episode.unwrap_or(0));
        }
    }
    places
}

/// The last episode finished that counts: the furthest one, except when the user is watching the
/// series again.
fn last_finished<'a>(
    videos: &'a [Viewed],
    places: &HashMap<&str, Place>,
) -> Option<(&'a Viewed, i64)> {
    let finished = || videos.iter().filter_map(|v| Some((v, v.finished_rank?)));
    let latest = finished().max_by_key(|(_, rank)| *rank)?;
    if latest.0.finished_times > 1 {
        return Some(latest);
    }
    finished().max_by_key(|(video, rank)| (places[&*video.video_id], *rank))
}

/// A video left in the middle is stale once it, or a later one, was finished after.
fn still_worth_resuming(
    resume: &Viewed,
    finished: Option<(&Viewed, i64)>,
    places: &HashMap<&str, Place>,
) -> bool {
    let place = |video: &Viewed| places[&*video.video_id];
    finished.is_none_or(|(video, rank)| place(video) < place(resume) || resume.rank > rank)
}

pub fn stand<'a>(
    videos: &'a [Viewed],
    episodes: &'a [Episode],
    advised: Option<&str>,
    now: i64,
    unreleased: bool,
) -> Stand<'a> {
    let resume = videos
        .iter()
        .filter(|v| v.resume_ms.is_some())
        .max_by_key(|v| v.rank);
    let places = places(videos, episodes);
    let finished = last_finished(videos, &places);
    if let Some(resume) = resume.filter(|r| still_worth_resuming(r, finished, &places)) {
        return Stand::Resume(resume);
    }
    let first = first_episode(episodes, advised, now);
    let Some((last, _)) = finished else {
        return first.map_or(Stand::Nothing, Stand::Start);
    };
    let next = next_episode(
        episodes,
        &last.video_id,
        last.season,
        last.episode,
        now,
        unreleased,
    );
    match next {
        Some(next) => Stand::Next(next),
        None => first_episode(episodes, None, now).map_or(Stand::Nothing, Stand::Again),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000 * DAY;

    /// `(season, episode, days from now)`. No date when absent.
    fn episodes(list: &[(u32, u32, Option<i64>)]) -> Vec<Episode> {
        let episode = |(season, episode, days): &(u32, u32, Option<i64>)| Episode {
            video_id: format!("tt1:{season}:{episode}"),
            season: Some(*season),
            episode: Some(*episode),
            name: String::new(),
            overview: None,
            thumbnail: None,
            released_at: days.map(|days| NOW + days * DAY),
            rating: None,
        };
        list.iter().map(episode).collect()
    }

    fn series() -> Vec<Episode> {
        let mut list = vec![(0, 1, Some(-900))];
        for season in 1..=2 {
            list.extend((1..=3).map(|e| (season, e, Some(-500 + i64::from(season * 10 + e)))));
        }
        episodes(&list)
    }

    fn finished(season: u32, episode: u32, rank: i64) -> Viewed {
        Viewed {
            video_id: format!("tt1:{season}:{episode}"),
            season: Some(season),
            episode: Some(episode),
            rank,
            finished_rank: Some(rank),
            finished_times: 1,
            ..Viewed::default()
        }
    }

    fn left(season: u32, episode: u32, rank: i64) -> Viewed {
        Viewed {
            rank,
            resume_ms: Some(1),
            finished_rank: None,
            finished_times: 0,
            ..finished(season, episode, rank)
        }
    }

    /// `resume tt1:1:2`, `next tt1:1:3`...
    fn stands(videos: &[Viewed], episodes: &[Episode], unreleased: bool) -> String {
        match stand(videos, episodes, None, NOW, unreleased) {
            Stand::Resume(v) => format!("resume {}", v.video_id),
            Stand::Next(e) => format!("next {}", e.video_id),
            Stand::Start(e) => format!("start {}", e.video_id),
            Stand::Again(e) => format!("again {}", e.video_id),
            Stand::Nothing => "nothing".to_owned(),
        }
    }

    #[test]
    fn a_new_series_starts_at_its_first_main_episode() {
        let series = series();
        assert_eq!(stands(&[], &series, false), "start tt1:1:1");
        let advised = stand(&[], &series, Some("tt1:2:1"), NOW, false);
        assert!(matches!(advised, Stand::Start(e) if e.video_id == "tt1:2:1"));
        let special = episodes(&[(0, 1, Some(-1))]);
        assert_eq!(stands(&[], &special, false), "start tt1:0:1");
        let soon = episodes(&[(1, 1, Some(3))]);
        assert_eq!(stands(&[], &soon, false), "nothing");
        assert_eq!(stands(&[], &[], false), "nothing");
    }

    #[test]
    fn the_next_episode_follows_the_furthest_finished_one() {
        let series = series();
        assert_eq!(stands(&[finished(1, 1, 1)], &series, false), "next tt1:1:2");
        assert_eq!(stands(&[finished(1, 3, 1)], &series, false), "next tt1:2:1");
        // An episode skipped before, watched now for the first time, does not bring back there.
        let filled = [finished(2, 1, 5), finished(1, 2, 9)];
        assert_eq!(stands(&filled, &series, false), "next tt1:2:2");
        let after_special = [finished(0, 1, 9), finished(1, 1, 5)];
        assert_eq!(stands(&after_special, &series, false), "next tt1:1:2");
        assert_eq!(stands(&[finished(0, 1, 9)], &series, false), "next tt1:1:1");
    }

    #[test]
    fn a_video_left_in_the_middle_comes_first_unless_it_is_stale() {
        let series = series();
        let newer = [finished(1, 1, 1), left(1, 2, 2)];
        assert_eq!(stands(&newer, &series, false), "resume tt1:1:2");
        let stale = [left(1, 2, 1), finished(1, 3, 2)];
        assert_eq!(stands(&stale, &series, false), "next tt1:2:1");
        // Watching an earlier one again does not make the later one stale.
        let ahead = [left(2, 2, 1), finished(1, 1, 2)];
        assert_eq!(stands(&ahead, &series, false), "resume tt1:2:2");
        let two = [left(1, 1, 1), left(2, 1, 2)];
        assert_eq!(stands(&two, &series, false), "resume tt1:2:1");
    }

    #[test]
    fn a_finished_series_can_be_watched_again_step_by_step() {
        let series = series();
        let mut all: Vec<_> = (1..=2)
            .flat_map(|s| (1..=3).map(move |e| finished(s, e, i64::from(s * 10 + e))))
            .collect();
        assert_eq!(stands(&all, &series, false), "again tt1:1:1");
        // First episode started again, then finished again.
        (all[0].rank, all[0].resume_ms) = (100, Some(1));
        assert_eq!(stands(&all, &series, false), "resume tt1:1:1");
        all[0].resume_ms = None;
        (all[0].finished_rank, all[0].finished_times) = (Some(100), 2);
        assert_eq!(stands(&all, &series, false), "next tt1:1:2");
        // A new season comes out in the meantime: the user is still at the beginning.
        let mut longer = series.clone();
        longer.extend(episodes(&[(3, 1, Some(-1))]));
        assert_eq!(stands(&all, &longer, false), "next tt1:1:2");
        assert_eq!(stands(&all[1..], &longer, false), "next tt1:3:1");
    }

    #[test]
    fn episodes_not_out_yet_wait_for_their_date() {
        let season = episodes(&[(1, 1, Some(-9)), (1, 2, Some(3)), (1, 3, None)]);
        let watched = [finished(1, 1, 1)];
        // Without a date, an episode of the same season counts as out.
        assert_eq!(stands(&watched, &season, false), "next tt1:1:3");
        assert_eq!(stands(&watched, &season, true), "next tt1:1:2");
        let last = episodes(&[(1, 1, Some(-9)), (1, 2, Some(3))]);
        assert_eq!(stands(&watched, &last, false), "again tt1:1:1");
        assert_eq!(stands(&watched, &last, true), "next tt1:1:2");
    }

    #[test]
    fn a_new_season_needs_a_date_and_is_shown_a_week_before() {
        let watched = [finished(1, 1, 1)];
        let with = |days| episodes(&[(1, 1, Some(-9)), (2, 1, days)]);
        for (days, now, soon) in [
            (Some(-1), "next tt1:2:1", "next tt1:2:1"),
            (Some(6), "again tt1:1:1", "next tt1:2:1"),
            (Some(8), "again tt1:1:1", "again tt1:1:1"),
            (None, "again tt1:1:1", "again tt1:1:1"),
        ] {
            assert_eq!(stands(&watched, &with(days), false), now, "{days:?}");
            assert_eq!(stands(&watched, &with(days), true), soon, "{days:?}");
        }
    }

    #[test]
    fn an_episode_is_found_by_id_then_by_number_then_by_its_total_number() {
        let series = series();
        let next = |id: &str, season, episode| {
            let next = next_episode(&series, id, season, episode, NOW, false);
            next.map(|e| e.video_id.clone())
        };
        assert_eq!(next("tt1:1:2", None, None).as_deref(), Some("tt1:1:3"));
        assert_eq!(next("x", Some(1), Some(2)).as_deref(), Some("tt1:1:3"));
        assert_eq!(next("x", Some(1), Some(5)).as_deref(), Some("tt1:2:3"));
        assert_eq!(next("x", Some(1), Some(6)), None, "the very last");
        assert_eq!(next("x", Some(4), Some(1)), None);
        assert_eq!(next("x", None, None), None);
    }
}
