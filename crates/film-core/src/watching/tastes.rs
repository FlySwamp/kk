//! What the history says about the tastes of the user. Nothing is stored: the same history always
//! gives the same tastes.

use std::collections::HashMap;

use crate::storage::cache::DAY;
use crate::watching::doings::Viewing;
use crate::watching::progress::Parts;

/// Left after so little, without coming back for so long: it was not liked.
const DROPPED_SHARE: f64 = 0.2;
const DROPPED_AFTER: i64 = 14 * DAY;
/// So many episodes in so little time: it is loved.
const BINGE: usize = 3;
const BINGE_TIME: i64 = 2 * DAY;

/// For one title.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taste {
    /// Videos watched to the end.
    pub finished: u32,
    pub rewatched: bool,
    pub binged: bool,
    /// Only a little of what was opened was watched.
    pub little: bool,
    pub last_at: i64,
}

impl Taste {
    pub fn dropped(&self, now: i64) -> bool {
        self.little && now - self.last_at > DROPPED_AFTER
    }

    /// `lines` are the ones of a title, in the order of what the user did.
    pub(crate) fn of(lines: &[Viewing]) -> Self {
        let mut finished: HashMap<&str, u32> = HashMap::new();
        let mut ends: Vec<i64> = Vec::new();
        for line in lines.iter().filter(|line| line.finished) {
            let times = finished.entry(&line.video_id).or_default();
            *times += 1;
            if *times == 1 && !line.by_hand {
                ends.push(line.updated_at);
            }
        }
        ends.sort_unstable();
        let binged = ends
            .windows(BINGE)
            .any(|run| run[BINGE - 1] - run[0] <= BINGE_TIME);
        Self {
            rewatched: finished.values().any(|times| *times > 1),
            binged,
            little: finished.is_empty() && watched_little(lines),
            finished: finished.len() as u32,
            last_at: lines.iter().map(|l| l.updated_at).max().unwrap_or(0),
        }
    }
}

fn watched_little(lines: &[Viewing]) -> bool {
    let mut seen: HashMap<&str, (Parts, u64)> = HashMap::new();
    for line in lines {
        let (parts, duration) = seen.entry(&line.video_id).or_default();
        parts.join(&Parts::parse(&line.seen));
        *duration = (*duration).max(line.duration_ms as u64);
    }
    let watched: u64 = seen.values().map(|(parts, _)| parts.length(u64::MAX)).sum();
    let opened: u64 = seen.values().map(|(_, duration)| duration).sum();
    (watched as f64) < opened as f64 * DROPPED_SHARE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watching::progress::PlayerState;

    const NOW: i64 = 1_000 * DAY;
    const HOUR: i64 = 60 * 60 * 1000;

    /// Watched `percent` of an hour, `days` ago.
    fn line(title: &str, episode: u32, percent: i64, days: i64) -> Viewing {
        Viewing {
            r#type: "series".to_owned(),
            title_id: title.to_owned(),
            video_id: format!("{title}:1:{episode}"),
            season: Some(1),
            episode: Some(episode),
            rank: NOW - days,
            updated_at: NOW - days * DAY,
            state: PlayerState::Stopped,
            position_ms: HOUR / 100 * percent,
            duration_ms: HOUR,
            credits_ms: None,
            seen: format!("[[0,{}]]", HOUR / 100 * percent),
            finished: percent >= 90,
            by_hand: false,
        }
    }

    fn only(lines: &[Viewing]) -> Taste {
        Taste::of(lines)
    }

    #[test]
    fn dropped_means_little_watched_and_long_ago() {
        assert!(only(&[line("a", 1, 10, 20)]).dropped(NOW));
        assert!(
            !only(&[line("a", 1, 10, 5)]).dropped(NOW),
            "too soon to tell"
        );
        assert!(
            !only(&[line("a", 1, 40, 20)]).dropped(NOW),
            "watched enough"
        );
        let returned = [line("a", 1, 15, 20), line("a", 2, 95, 19)];
        assert!(!only(&returned).dropped(NOW));
        let in_parts = [line("a", 1, 10, 30), line("a", 2, 10, 20)];
        assert!(only(&in_parts).dropped(NOW), "two episodes hardly started");
        let mut by_hand = line("a", 1, 0, 20);
        (by_hand.finished, by_hand.by_hand) = (true, true);
        assert!(!only(&[by_hand]).dropped(NOW));
    }

    #[test]
    fn three_episodes_in_two_days_is_a_binge() {
        let run = |days: [i64; 3]| {
            let lines: Vec<_> = (1..=3)
                .zip(days)
                .map(|(e, d)| line("a", e, 100, d))
                .collect();
            only(&lines)
        };
        assert!(run([12, 11, 10]).binged);
        assert!(!run([13, 11, 10]).binged);
        let mut marked: Vec<_> = (1..=3).map(|e| line("a", e, 100, 1)).collect();
        marked.iter_mut().for_each(|l| l.by_hand = true);
        assert!(!only(&marked).binged, "marked in one click");
        assert_eq!(only(&marked).finished, 3);
        let same = [
            line("a", 1, 100, 3),
            line("a", 1, 100, 2),
            line("a", 1, 100, 1),
        ];
        let same = only(&same);
        assert!(same.rewatched && !same.binged);
    }
}
