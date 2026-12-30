// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/calendar/CalendarPolicy.kt

//! New episodes of the series the user follows: announced once, and listed in a calendar.

use futures::StreamExt;
use serde::Serialize;
use tokio::time::Instant;
use utoipa::ToSchema;

use crate::catalog::content::{Episode, Title};
use crate::error::{Error, Result};
use crate::events::Event;
use crate::storage::cache::DAY;
use crate::user::settings::ANNOUNCE_EPISODES;
use crate::watching::lists::PAGE_WAIT;
use crate::{Core, lock, now_ms};

const PAGES_AT_ONCE: usize = 10;
/// The backend was off for longer: old news are not news.
const ANNOUNCED_FOR: i64 = 30 * DAY;
const MAX_WINDOW: i64 = 400 * DAY;
const RECENT: i64 = 14 * DAY;
const MAX_WAIT: i64 = 7 * DAY;
const AIRING_RECHECK: i64 = 2 * DAY;
const ENDED_RECHECK: i64 = 30 * DAY;

/// An episode of a series the user follows.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Release {
    pub title: Title,
    pub episode: Episode,
    pub watched: bool,
}

/// A series the user follows, and the last thing they did with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Followed {
    pub r#type: String,
    pub title_id: String,
    pub last_at: i64,
}

impl Core {
    /// Series in the list, or watched. Not the ones refused or forgotten.
    pub(crate) async fn followed(&self) -> Result<Vec<Followed>> {
        let doings = self.doings().await?;
        let followed = doings.iter().filter_map(|(kind, id, doing)| {
            let last_at = doing.listed.map_or(0, |(at, _)| at).max(doing.at);
            let series = kind != "movie" && last_at > 0 && !doing.refused();
            series.then(|| Followed {
                r#type: kind.to_owned(),
                title_id: id.to_owned(),
                last_at,
            })
        });
        let mut followed: Vec<Followed> = followed.collect();
        followed.sort_unstable_by(|a, b| (&a.r#type, &a.title_id).cmp(&(&b.r#type, &b.title_id)));
        Ok(followed)
    }

    /// Announces the episodes that came out since the user last watched their series, each only
    /// once, whatever happens to the backend in between.
    pub async fn announce_releases(&self, now: i64) -> Result<()> {
        let announce = self.settings().await?.on(ANNOUNCE_EPISODES);
        let followed = self.followed().await?;
        let due: Vec<Followed> = {
            let checks = lock(&self.release_checks);
            let is_due = |series: &Followed| {
                let key = (series.r#type.clone(), series.title_id.clone());
                checks.get(&key).is_none_or(|at| *at <= now)
            };
            followed.into_iter().filter(is_due).collect()
        };
        let mut pages = futures::stream::iter(due)
            .map(|series| async move {
                let page = self.meta(&series.r#type, &series.title_id).await;
                (series, page)
            })
            .buffer_unordered(PAGES_AT_ONCE);
        while let Some((series, page)) = pages.next().await {
            // Without its page, it is tried again next time.
            let Ok(page) = page else { continue };
            let since = series.last_at.max(now - ANNOUNCED_FOR);
            let out = |e: &&Episode| e.released_at.is_some_and(|at| at > since && at <= now);
            let main = page.episodes.iter().filter(|e| e.season != Some(0));
            let released: Vec<&Episode> = main.filter(out).collect();
            let (new, first) = self.news(&series, &released, now).await?;
            if let Some(video_id) = first.filter(|_| announce) {
                self.events.send(Event::NewEpisodes {
                    r#type: series.r#type.clone(),
                    title_id: series.title_id.clone(),
                    video_id,
                    count: new,
                });
            }
            // An old page was given while a new one is on its way: the next look decides.
            let at_hand = self.page_at_hand(&series.r#type, &series.title_id).await;
            if !at_hand.is_some_and(|(_, fresh)| fresh) {
                continue;
            }
            let next = next_check(&page.episodes, now);
            lock(&self.release_checks).insert((series.r#type, series.title_id), next);
        }
        Ok(())
    }

    /// How many of these were never announced, and the first of them. Never again after that.
    async fn news(
        &self,
        series: &Followed,
        episodes: &[&Episode],
        now: i64,
    ) -> Result<(u32, Option<String>)> {
        let (mut new, mut first) = (0, None);
        if episodes.is_empty() {
            return Ok((new, first));
        }
        let mut tx = self.db.writer().begin().await?;
        for episode in episodes {
            let done = sqlx::query(
                "INSERT OR IGNORE INTO announced (type, title_id, video_id, announced_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&series.r#type)
            .bind(&series.title_id)
            .bind(&episode.video_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if done.rows_affected() > 0 {
                new += 1;
                first.get_or_insert_with(|| episode.video_id.clone());
            }
        }
        tx.commit().await?;
        Ok((new, first))
    }

    /// Episodes of the followed series that come out between two dates, in order.
    pub async fn calendar(&self, from: Option<i64>, to: Option<i64>) -> Result<Vec<Release>> {
        let from = from.unwrap_or_else(|| now_ms() - 7 * DAY);
        let to = to.unwrap_or_else(|| from.saturating_add(37 * DAY));
        if to < from || to.saturating_sub(from) > MAX_WINDOW {
            return Err(Error::invalid("to must come after from, within 400 days"));
        }
        self.releases(self.followed().await?, from, to).await
    }

    /// Episodes of these series that come out between two dates, in order.
    pub(crate) async fn releases(
        &self,
        series: Vec<Followed>,
        from: i64,
        to: i64,
    ) -> Result<Vec<Release>> {
        let until = Instant::now() + PAGE_WAIT;
        let found = futures::stream::iter(series)
            .map(|series| async move {
                let (kind, id) = (&series.r#type, &series.title_id);
                let page = self.page_until(kind, id, until).await?;
                let within =
                    |e: &&Episode| e.released_at.is_some_and(|at| (from..=to).contains(&at));
                let episodes: Vec<Episode> = page.episodes.iter().filter(within).cloned().collect();
                if episodes.is_empty() {
                    return None;
                }
                let doing = self.doing(&series.r#type, &series.title_id).await;
                let doing = doing.unwrap_or_default();
                let watched = doing.watched();
                let releases = episodes.into_iter().map(|episode| Release {
                    title: page.title.clone(),
                    watched: watched.contains(&*episode.video_id),
                    episode,
                });
                Some(releases.collect::<Vec<_>>())
            })
            .buffered(PAGES_AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        let mut releases: Vec<Release> = found.into_iter().flatten().flatten().collect();
        releases.sort_by_key(|r| r.episode.released_at);
        Ok(releases)
    }
}

/// When to look at a series again: at its next episode, often while it is on air, rarely once it
/// has ended.
fn next_check(episodes: &[Episode], now: i64) -> i64 {
    let dates = || episodes.iter().filter_map(|e| e.released_at);
    let upcoming = dates().filter(|at| *at > now).min();
    let latest = dates().filter(|at| *at <= now).max();
    match (upcoming, latest) {
        (Some(at), _) => at.min(now + MAX_WAIT),
        (None, Some(at)) if at >= now - RECENT => now + AIRING_RECHECK,
        (None, Some(at)) if at >= now - 365 * DAY => now + MAX_WAIT,
        (None, Some(_)) => now + ENDED_RECHECK,
        (None, None) => now + 2 * MAX_WAIT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_series_is_looked_at_when_something_can_happen() {
        let now = 10_000 * DAY;
        let at = |days: &[i64]| {
            let episodes: Vec<_> = days
                .iter()
                .map(|days| Episode {
                    video_id: String::new(),
                    season: Some(1),
                    episode: Some(1),
                    name: String::new(),
                    overview: None,
                    thumbnail: None,
                    released_at: Some(now + days * DAY),
                    rating: None,
                })
                .collect();
            (next_check(&episodes, now) - now) / DAY
        };
        assert_eq!(at(&[-9, 3, 10]), 3, "the day of the next episode");
        assert_eq!(at(&[-9, 60]), 7);
        assert_eq!(at(&[-9, -3]), 2, "on air");
        assert_eq!(at(&[-90]), 7);
        assert_eq!(at(&[-900]), 30, "ended");
        assert_eq!(at(&[]), 14);
    }
}
