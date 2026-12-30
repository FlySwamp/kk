//! What the user watched, keeps in their list and thinks of a title. "Continue", "watched" and the
//! play button are computed from the history: nothing can disagree with it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;

use crate::catalog::content::{Episode, Meta, Shape, Title};
use crate::error::{Error, Result};
use crate::events::Event;
use crate::user::settings::{CONTINUE_ORDER, UNRELEASED};
use crate::watching::continuity::{Stand, Viewed, is_released, stand};
use crate::watching::doings::{Doing, Key, lines_of, summarize};
use crate::watching::progress::{IDLE, next_rank};
use crate::{Core, lock, now_ms, random_id};

const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 200;
/// Titles looked at for "continue": many of them are finished.
const RECENT_TITLES: usize = 60;
const MAX_CONTINUE: usize = 50;
/// A list never waits longer for the page of a title.
pub(crate) const PAGE_WAIT: Duration = Duration::from_secs(2);
const PAGES_AT_ONCE: usize = 10;

/// Something to play, and where from.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Action {
    pub kind: ActionKind,
    /// To give to `/play`.
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub name: Option<String>,
    pub thumbnail: Option<String>,
    pub released_at: Option<i64>,
    /// Only for `resume`.
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// Never watched.
    Start,
    /// Left in the middle.
    Resume,
    /// The episode after the last one watched.
    Next,
    /// Everything was watched: from the beginning again.
    Again,
}

/// One title of "continue".
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Continue {
    pub title: Title,
    /// `resume` or `next`.
    pub action: Action,
    /// A player is showing it right now.
    pub playing: bool,
    /// Last time it was watched.
    pub at: i64,
}

/// What the user did with a title.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct TitleState {
    /// What the play button does. Absent when there is nothing to play.
    pub action: Option<Action>,
    pub in_library: bool,
    pub feedback: Option<Feedback>,
    /// Only the videos opened or marked.
    pub videos: Vec<VideoState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct VideoState {
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub watched: bool,
    /// How many times it was watched to the end.
    pub times: u32,
    /// Where to start again.
    pub resume_ms: Option<u64>,
    pub duration_ms: u64,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum Feedback {
    Like,
    Dislike,
    /// Never suggest it.
    NotForMe,
}

/// One playback, or one video marked as watched.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct HistoryItem {
    pub title: Title,
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub at: i64,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub finished: bool,
    /// Marked by the user, without playing it here.
    pub by_hand: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct HistoryPage {
    /// Newest first.
    pub items: Vec<HistoryItem>,
    /// To send back as `cursor` for the next page. Absent at the end.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct LibraryItem {
    pub title: Title,
    pub added_at: i64,
    /// Watched to the end: the movie, or every episode that is out.
    pub watched: bool,
    /// Started, but not finished.
    pub started: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct LibraryPage {
    /// Last added first.
    pub items: Vec<LibraryItem>,
    /// To send back as `cursor` for the next page. Absent at the end.
    pub next_cursor: Option<String>,
}

/// Which videos of a title. Nothing given: all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, ToSchema)]
pub struct Which {
    pub video_id: Option<String>,
    pub season: Option<u32>,
}

/// A line of the page of the history.
#[derive(FromRow)]
struct Line {
    r#type: String,
    title_id: String,
    video_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    rank: i64,
    updated_at: i64,
    position_ms: i64,
    duration_ms: i64,
    finished: bool,
    by_hand: bool,
}

impl Core {
    /// What to watch now, most recent first. A title appears once.
    pub async fn continue_watching(&self, limit: Option<usize>) -> Result<Vec<Continue>> {
        let settings = self.settings().await?;
        let unreleased = settings.on(UNRELEASED);
        let doings = self.doings().await?;
        let shown = |doing: &Doing| {
            // A finished movie has nothing more to give: it must not take the place of a series.
            let mut videos = doing.videos.iter();
            let goes_on = videos.any(|v| v.resume_ms.is_some() || v.episode.is_some());
            goes_on && doing.rank > doing.dismissed_rank && !doing.refused()
        };
        let mut recent: Vec<_> = doings.iter().filter(|(.., d)| shown(d)).collect();
        let last_first = |(.., doing): &(&str, &str, &Arc<Doing>)| Reverse(doing.rank);
        if recent.len() > RECENT_TITLES {
            recent.select_nth_unstable_by_key(RECENT_TITLES, last_first);
            recent.truncate(RECENT_TITLES);
        }
        recent.sort_unstable_by_key(last_first);
        let until = Instant::now() + PAGE_WAIT;
        let recent = recent
            .into_iter()
            .map(|(kind, id, doing)| (kind.to_owned(), id.to_owned(), doing.clone()))
            .collect::<Vec<_>>();
        let items = futures::stream::iter(recent)
            .map(|(kind, id, doing)| async move {
                self.to_continue(&kind, &id, &doing, unreleased, until)
                    .await
            })
            .buffered(PAGES_AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        let mut items: Vec<Continue> = items
            .into_iter()
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        if settings.word(CONTINUE_ORDER) == "new_episodes" {
            // As Stremio does: an episode that came out since counts as something that happened.
            let now = now_ms();
            items.sort_by_key(|item| {
                let released = item.action.released_at.filter(|at| *at <= now);
                Reverse(released.unwrap_or(0).max(item.at))
            });
        }
        items.truncate(limit.unwrap_or(20).min(MAX_CONTINUE));
        Ok(items)
    }

    async fn to_continue(
        &self,
        kind: &str,
        id: &str,
        doing: &Doing,
        unreleased: bool,
        until: Instant,
    ) -> Result<Option<Continue>> {
        let page = self.page_until(kind, id, until).await;
        let episodes = page.as_ref().map_or(&[][..], |page| &page.episodes);
        let stand = stand(&doing.videos, episodes, None, now_ms(), unreleased);
        if !matches!(stand, Stand::Resume(_) | Stand::Next(_)) {
            return Ok(None);
        }
        let Some(action) = to_action(&stand, episodes) else {
            return Ok(None);
        };
        Ok(Some(Continue {
            title: self.title(kind, id, page.as_deref()).await?,
            action,
            playing: doing.playing(),
            at: doing.at,
        }))
    }

    pub async fn title_state(&self, kind: &str, id: &str) -> Result<TitleState> {
        let unreleased = self.settings().await?.on(UNRELEASED);
        let doing = self.doing(kind, id).await?;
        let page = self.page(kind, id).await;
        Ok(TitleState {
            action: action_of(page.as_deref(), &doing.videos, unreleased),
            in_library: doing.listed.is_some(),
            feedback: doing.feedback.map(|(feedback, _)| feedback),
            videos: doing.videos.iter().map(VideoState::from).collect(),
        })
    }

    pub(crate) async fn doing(&self, kind: &str, id: &str) -> Result<Arc<Doing>> {
        Ok(self
            .doings()
            .await?
            .get(kind, id)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn history(&self, cursor: Option<&str>, limit: Option<i64>) -> Result<HistoryPage> {
        let (before, limit) = (before(cursor)?, page_size(limit));
        let rows: Vec<Line> = sqlx::query_as(
            "SELECT type, title_id, video_id, season, episode, rank, updated_at, position_ms,
                duration_ms, finished, by_hand
             FROM viewings WHERE profile_id = 1 AND rank > 0 AND rank < ?
             ORDER BY rank DESC LIMIT ?",
        )
        .bind(before)
        .bind(limit)
        .fetch_all(self.db.reader())
        .await?;
        let next_cursor = next_cursor(&rows, limit, |row| row.rank);
        let ids = rows.iter().map(|r| (r.r#type.clone(), r.title_id.clone()));
        let titles = self.titles(ids.collect()).await?;
        let items = rows
            .into_iter()
            .map(|row| HistoryItem {
                title: titles[&(row.r#type, row.title_id)].clone(),
                video_id: row.video_id,
                season: row.season,
                episode: row.episode,
                at: row.updated_at,
                position_ms: row.position_ms as u64,
                duration_ms: row.duration_ms as u64,
                finished: row.finished,
                by_hand: row.by_hand,
            })
            .collect();
        Ok(HistoryPage { items, next_cursor })
    }

    /// Marks videos as watched. The ones that already are do not change.
    pub async fn mark_watched(&self, kind: &str, id: &str, which: &Which) -> Result<TitleState> {
        let videos = self.which_videos(kind, id, which).await?;
        let now = now_ms();
        let mut tx = self.db.writer().begin().await?;
        // Read with the writer in hand: two clicks at once count as one. Left in the middle of
        // watching it again, marking a video closes that too.
        let done = summarize(&lines_of(&mut tx, kind, id).await?);
        let done = done
            .iter()
            .filter(|v| v.finished_rank.is_some() && v.resume_ms.is_none());
        let done: HashSet<&str> = done.map(|v| &*v.video_id).collect();
        for (video_id, season, episode) in videos {
            if done.contains(&*video_id) {
                continue;
            }
            sqlx::query(
                "INSERT INTO viewings (id, type, title_id, video_id, season, episode, rank,
                    started_at, updated_at, state, finished, by_hand)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'stopped', 1, 1)",
            )
            .bind(random_id())
            .bind(kind)
            .bind(id)
            .bind(&video_id)
            .bind(season)
            .bind(episode)
            .bind(next_rank(&mut tx).await?)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.remember_title(kind, id);
        self.watching_changed(kind, id);
        self.title_state(kind, id).await
    }

    /// Takes back what was marked by hand: how far a video was watched before is there again. When
    /// nothing was marked, as if these videos had never been opened.
    pub async fn unmark_watched(&self, kind: &str, id: &str, which: &Which) -> Result<TitleState> {
        let mut tx = self.db.writer().begin().await?;
        let marks = sqlx::query(
            "DELETE FROM viewings WHERE profile_id = 1 AND by_hand = 1 AND type = ?1 AND title_id = ?2
                AND (?3 IS NULL OR video_id = ?3) AND (?4 IS NULL OR coalesce(season, 0) = ?4)",
        )
        .bind(kind)
        .bind(id)
        .bind(&which.video_id)
        .bind(which.season)
        .execute(&mut *tx)
        .await?;
        if marks.rows_affected() == 0 {
            forget_viewings(&mut tx, Some((kind, id)), which).await?;
        }
        tx.commit().await?;
        self.watching_changed(kind, id);
        self.title_state(kind, id).await
    }

    /// Takes a title out of the history, and so out of "continue" and of the suggestions.
    pub async fn forget_title(&self, kind: &str, id: &str) -> Result<()> {
        let mut tx = self.db.writer().begin().await?;
        forget_viewings(&mut tx, Some((kind, id)), &Which::default()).await?;
        decide(&mut tx, kind, id, "forgotten = 1").await?;
        tx.commit().await?;
        self.watching_changed(kind, id);
        Ok(())
    }

    pub async fn clear_history(&self) -> Result<()> {
        let mut tx = self.db.writer().begin().await?;
        forget_viewings(&mut tx, None, &Which::default()).await?;
        tx.commit().await?;
        self.events.send(Event::Resync);
        Ok(())
    }

    /// Takes a title out of "continue" until it is watched again. The history stays.
    pub async fn dismiss(&self, kind: &str, id: &str) -> Result<()> {
        let mut tx = self.db.writer().begin().await?;
        let rank = next_rank(&mut tx).await?;
        decide(&mut tx, kind, id, &format!("dismissed_rank = {rank}")).await?;
        tx.commit().await?;
        self.watching_changed(kind, id);
        Ok(())
    }

    pub async fn library(
        &self,
        kind: Option<&str>,
        cursor: Option<&str>,
        limit: Option<i64>,
    ) -> Result<LibraryPage> {
        let (before, limit) = (before(cursor)?, page_size(limit));
        let doings = self.doings().await?;
        let mut rows: Vec<(i64, i64, Key, Arc<Doing>)> = doings
            .iter()
            .filter(|(k, ..)| kind.is_none_or(|kind| kind == *k))
            .filter_map(|(kind, id, doing)| {
                let (at, rank) = doing.listed?;
                let key = || (kind.to_owned(), id.to_owned());
                (rank < before).then(|| (rank, at, key(), doing.clone()))
            })
            .collect();
        rows.sort_unstable_by_key(|row| Reverse(row.0));
        rows.truncate(limit as usize);
        let next_cursor = next_cursor(&rows, limit, |row| row.0);
        let keys = rows.iter().map(|row| row.2.clone());
        let titles = self.titles(keys.collect()).await?;
        let until = Instant::now() + PAGE_WAIT;
        let items = futures::stream::iter(rows)
            .map(|(_, added_at, key, doing)| {
                let title = titles[&key].clone();
                let (kind, id) = key;
                async move {
                    let finished = doing.videos.iter().any(|v| v.finished_rank.is_some());
                    // Only then is the list of episodes needed.
                    let watched = finished && self.all_watched(&kind, &id, &doing, until).await;
                    Ok(LibraryItem {
                        title,
                        added_at,
                        watched,
                        started: !watched && !doing.videos.is_empty(),
                    })
                }
            })
            .buffered(PAGES_AT_ONCE)
            .collect::<Vec<Result<_>>>()
            .await;
        Ok(LibraryPage {
            items: items.into_iter().collect::<Result<_>>()?,
            next_cursor,
        })
    }

    async fn all_watched(&self, kind: &str, id: &str, doing: &Doing, until: Instant) -> bool {
        match self.page_until(kind, id, until).await {
            Some(page) if !page.episodes.is_empty() => {
                let main = page.episodes.iter().filter(|e| e.season != Some(0));
                let mut main = main.filter(|e| is_released(e, now_ms())).peekable();
                let watched = doing.watched();
                main.peek().is_some() && main.all(|e| watched.contains(&*e.video_id))
            }
            Some(_) => true,
            // Without the list of episodes, only a movie can be told.
            None => doing.videos.iter().all(|v| v.episode.is_none()),
        }
    }

    pub async fn add_to_library(&self, kind: &str, id: &str) -> Result<()> {
        check_ids(kind, id)?;
        let mut tx = self.db.writer().begin().await?;
        let rank = next_rank(&mut tx).await?;
        let now = now_ms();
        let set = format!(
            "listed_at = coalesce(listed_at, {now}), listed_rank = coalesce(listed_rank, {rank}),
             forgotten = 0"
        );
        decide(&mut tx, kind, id, &set).await?;
        tx.commit().await?;
        self.remember_title(kind, id);
        self.did(kind, id);
        self.events.send(Event::LibraryChanged);
        Ok(())
    }

    pub async fn in_library(&self, kind: &str, id: &str) -> Result<()> {
        let listed: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT listed_at FROM decisions WHERE profile_id = 1 AND type = ? AND title_id = ?",
        )
        .bind(kind)
        .bind(id)
        .fetch_optional(self.db.reader())
        .await?;
        listed
            .flatten()
            .map(|_| ())
            .ok_or_else(|| Error::not_found("this title in the list"))
    }

    pub async fn remove_from_library(&self, kind: &str, id: &str) -> Result<()> {
        let mut db = self.db.writer().acquire().await.map_err(Error::from)?;
        decide(&mut db, kind, id, "listed_at = NULL, listed_rank = NULL").await?;
        self.did(kind, id);
        self.events.send(Event::LibraryChanged);
        Ok(())
    }

    /// `None` takes the opinion back.
    pub async fn set_feedback(
        &self,
        kind: &str,
        id: &str,
        feedback: Option<Feedback>,
    ) -> Result<()> {
        check_ids(kind, id)?;
        let now = now_ms();
        let set = match feedback {
            Some(Feedback::Like) => {
                format!("feedback = 'like', feedback_at = {now}, forgotten = 0")
            }
            Some(Feedback::Dislike) => format!("feedback = 'dislike', feedback_at = {now}"),
            Some(Feedback::NotForMe) => format!("feedback = 'not_for_me', feedback_at = {now}"),
            None => "feedback = NULL, feedback_at = NULL".to_owned(),
        };
        {
            let mut db = self.db.writer().acquire().await.map_err(Error::from)?;
            decide(&mut db, kind, id, &set).await?;
        }
        self.remember_title(kind, id);
        self.did(kind, id);
        self.events.send(Event::LibraryChanged);
        Ok(())
    }

    /// The page of a title, when an addon gives it quickly enough for a list.
    pub(crate) async fn page(&self, kind: &str, id: &str) -> Option<Arc<Meta>> {
        self.page_until(kind, id, Instant::now() + PAGE_WAIT).await
    }

    /// The same for one title among many, which share the wait. What comes too late serves the next
    /// time.
    pub(crate) async fn page_until(
        &self,
        kind: &str,
        id: &str,
        until: Instant,
    ) -> Option<Arc<Meta>> {
        if let Some((page, true)) = self.page_at_hand(kind, id).await {
            return Some(page);
        }
        if Instant::now() < until {
            let page = tokio::spawn({
                let (core, kind, id) = (self.clone(), kind.to_owned(), id.to_owned());
                async move { core.meta(&kind, &id).await }
            });
            if let Ok(Ok(Ok(page))) = timeout_at(until, page).await {
                return Some(page);
            }
        }
        self.page_at_hand(kind, id).await.map(|(page, _)| page)
    }

    async fn which_videos(
        &self,
        kind: &str,
        id: &str,
        which: &Which,
    ) -> Result<Vec<(String, Option<u32>, Option<u32>)>> {
        check_ids(kind, id)?;
        let page = self.meta(kind, id).await;
        let of = |e: &Episode| (e.video_id.clone(), e.season, e.episode);
        if let Some(video_id) = &which.video_id {
            check_ids(kind, video_id)?;
            let episodes = page.as_ref().map_or(&[][..], |page| &page.episodes);
            let known = episodes.iter().find(|e| e.video_id == *video_id).map(of);
            return Ok(vec![known.unwrap_or_else(|| {
                let (season, episode) = numbers_of(video_id);
                (video_id.clone(), season, episode)
            })]);
        }
        let page = page?;
        if page.episodes.is_empty() {
            return Ok(vec![(page.default_video_id.clone(), None, None)]);
        }
        let now = now_ms();
        let asked = |e: &&Episode| match which.season {
            Some(season) => e.season.unwrap_or(0) == season,
            // The specials are not part of "I watched this series".
            None => e.season != Some(0),
        };
        let episodes = page.episodes.iter().filter(asked);
        let videos: Vec<_> = episodes.filter(|e| is_released(e, now)).map(of).collect();
        if videos.is_empty() {
            return Err(Error::not_found("an episode already out"));
        }
        Ok(videos)
    }

    /// Keeps what lists need to show this title, without making anybody wait.
    pub(crate) fn remember_title(&self, kind: &str, id: &str) {
        let (core, kind, id) = (self.clone(), kind.to_owned(), id.to_owned());
        tokio::spawn(async move { core.keep_title(&kind, &id).await });
    }

    pub(crate) async fn keep_title(&self, kind: &str, id: &str) {
        if let Ok(page) = self.meta(kind, id).await {
            self.save_title(kind, id, &page.title).await;
        }
    }

    async fn save_title(&self, kind: &str, id: &str, title: &Title) {
        let save = async {
            sqlx::query("INSERT OR REPLACE INTO titles VALUES (?, ?, ?, ?)")
                .bind(kind)
                .bind(id)
                .bind(self.vault.seal_json(&title_context(kind, id), title)?)
                .bind(now_ms())
                .execute(self.db.writer())
                .await?;
            Ok::<_, Error>(())
        };
        if let Err(error) = save.await {
            tracing::warn!(%error, "title not kept");
        }
        self.hold_title(kind, id, title);
    }

    fn hold_title(&self, kind: &str, id: &str, title: &Title) {
        let size = 200 + title.description.as_ref().map_or(0, String::len);
        let key = format!("title|{kind}|{id}");
        let title = Arc::new(title.clone());
        lock(&self.memory.pages).put(key, title, size, (i64::MAX, i64::MAX));
    }

    pub(crate) async fn known_title(&self, kind: &str, id: &str) -> Result<Option<Title>> {
        let key = format!("title|{kind}|{id}");
        if let Some((title, _)) = lock(&self.memory.pages).get::<Title>(&key, 0) {
            return Ok(Some(title.as_ref().clone()));
        }
        let sealed: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT title_sealed FROM titles WHERE type = ? AND id = ?")
                .bind(kind)
                .bind(id)
                .fetch_optional(self.db.reader())
                .await?;
        let context = title_context(kind, id);
        let title = sealed.and_then(|blob| self.vault.unseal_json::<Title>(&context, &blob).ok());
        if let Some(title) = &title {
            self.hold_title(kind, id, title);
        }
        Ok(title)
    }

    /// From its page when there is one, else as it was last seen, else its bare id: a title of the
    /// history is always shown.
    async fn title(&self, kind: &str, id: &str, page: Option<&Meta>) -> Result<Title> {
        if let Some(page) = page {
            return Ok(page.title.clone());
        }
        Ok(self
            .known_title(kind, id)
            .await?
            .unwrap_or_else(|| bare(kind, id)))
    }

    /// The same for a list, only asking the addons for the titles never seen.
    async fn titles(&self, mut ids: Vec<Key>) -> Result<HashMap<Key, Title>> {
        ids.sort_unstable();
        ids.dedup();
        let until = Instant::now() + PAGE_WAIT;
        let titles = futures::stream::iter(ids)
            .map(|(kind, id)| async move {
                let title = match self.known_title(&kind, &id).await? {
                    Some(title) if title.poster.is_some() => title,
                    // Never seen, or restored from a backup, which holds no image.
                    known => match self.page_until(&kind, &id, until).await {
                        Some(page) => {
                            if known.as_ref() != Some(&page.title) {
                                self.save_title(&kind, &id, &page.title).await;
                            }
                            page.title.clone()
                        }
                        None => known.unwrap_or_else(|| bare(&kind, &id)),
                    },
                };
                Ok(((kind, id), title))
            })
            .buffered(PAGES_AT_ONCE)
            .collect::<Vec<Result<_>>>()
            .await;
        titles.into_iter().collect()
    }

    /// To call once a change of the history of this title is saved.
    pub(crate) fn watching_changed(&self, kind: &str, id: &str) {
        self.did(kind, id);
        self.events.send(Event::WatchingChanged {
            r#type: kind.to_owned(),
            title_id: id.to_owned(),
        });
    }
}

/// Changes what is decided about a title. `set` is ours, never text of the user.
pub(crate) async fn decide(
    db: &mut SqliteConnection,
    kind: &str,
    id: &str,
    set: &str,
) -> Result<()> {
    for sql in [
        "INSERT OR IGNORE INTO decisions (type, title_id) VALUES (?, ?)".to_owned(),
        format!("UPDATE decisions SET {set} WHERE profile_id = 1 AND type = ? AND title_id = ?"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(kind)
            .bind(id)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

/// Of one title, or of all of them. A player still showing a video goes on giving news: its playback
/// starts again from zero.
async fn forget_viewings(
    db: &mut SqliteConnection,
    title: Option<(&str, &str)>,
    which: &Which,
) -> Result<()> {
    let live = now_ms() - IDLE.as_millis() as i64;
    let these = match title {
        Some(_) => {
            "profile_id = 1 AND type = ?1 AND title_id = ?2 AND (?3 IS NULL OR video_id = ?3)
             AND (?4 IS NULL OR coalesce(season, 0) = ?4)"
        }
        None => "profile_id = 1 AND ?1 IS ?1 AND ?2 IS ?2 AND ?3 IS ?3 AND ?4 IS ?4",
    };
    let playing = "(by_hand = 0 AND state IN ('playing', 'paused') AND updated_at > ?5)";
    let (kind, id) = title.unzip();
    for sql in [
        format!("DELETE FROM viewings WHERE {these} AND NOT {playing}"),
        format!(
            "UPDATE viewings SET rank = 0, seen = '[]', finished = 0, base = '[]',
                base_finished = 0, base_n =
                coalesce((SELECT max(n) FROM beats WHERE viewing_id = viewings.id), base_n)
             WHERE {these} AND {playing}"
        ),
        format!(
            "DELETE FROM beats WHERE viewing_id IN
                (SELECT id FROM viewings WHERE {these} AND rank = 0 AND ?5 IS ?5)
             AND n <= (SELECT base_n FROM viewings v WHERE v.id = viewing_id)"
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(kind)
            .bind(id)
            .bind(&which.video_id)
            .bind(which.season)
            .bind(live)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

/// What the play button of a title does.
fn action_of(page: Option<&Meta>, videos: &[Viewed], unreleased: bool) -> Option<Action> {
    let episodes = page.map_or(&[][..], |page| &page.episodes);
    let advised = page.map(|page| &*page.default_video_id);
    let stand = stand(videos, episodes, advised, now_ms(), unreleased);
    if let Some(action) = to_action(&stand, episodes) {
        return Some(action);
    }
    // A movie.
    let page = page.filter(|page| page.episodes.is_empty())?;
    let watched = videos.iter().any(|v| v.finished_rank.is_some());
    Some(Action {
        kind: if watched {
            ActionKind::Again
        } else {
            ActionKind::Start
        },
        video_id: page.default_video_id.clone(),
        season: None,
        episode: None,
        name: None,
        thumbnail: None,
        released_at: page.title.released_at,
        position_ms: None,
        duration_ms: page.title.runtime_ms,
    })
}

fn to_action(stand: &Stand, episodes: &[Episode]) -> Option<Action> {
    let (kind, episode) = match stand {
        Stand::Resume(video) => {
            let page = episodes.iter().find(|e| e.video_id == video.video_id);
            return Some(Action {
                kind: ActionKind::Resume,
                video_id: video.video_id.clone(),
                season: video.season,
                episode: video.episode,
                name: page.map(|e| e.name.clone()),
                thumbnail: page.and_then(|e| e.thumbnail.clone()),
                released_at: page.and_then(|e| e.released_at),
                position_ms: video.resume_ms,
                duration_ms: Some(video.duration_ms).filter(|ms| *ms > 0),
            });
        }
        Stand::Next(episode) => (ActionKind::Next, episode),
        Stand::Start(episode) => (ActionKind::Start, episode),
        Stand::Again(episode) => (ActionKind::Again, episode),
        Stand::Nothing => return None,
    };
    Some(Action::play(episode, kind))
}

impl Action {
    /// An episode, from its beginning.
    pub(crate) fn play(episode: &Episode, kind: ActionKind) -> Self {
        Self {
            kind,
            video_id: episode.video_id.clone(),
            season: episode.season,
            episode: episode.episode,
            name: Some(episode.name.clone()),
            thumbnail: episode.thumbnail.clone(),
            released_at: episode.released_at,
            position_ms: None,
            duration_ms: None,
        }
    }
}

impl From<&Viewed> for VideoState {
    fn from(video: &Viewed) -> Self {
        Self {
            video_id: video.video_id.clone(),
            season: video.season,
            episode: video.episode,
            watched: video.finished_rank.is_some(),
            times: video.finished_times,
            resume_ms: video.resume_ms,
            duration_ms: video.duration_ms,
            at: video.updated_at,
        }
    }
}

/// `tt1:2:3` and `tmdb:7:2:3` are the episode 3 of the season 2, `kitsu:7:3` is the episode 3.
pub(crate) fn numbers_of(video_id: &str) -> (Option<u32>, Option<u32>) {
    let parts: Vec<&str> = video_id.split(':').collect();
    let number = |text: &str| text.parse().ok();
    match parts.as_slice() {
        [_, season, episode] if video_id.starts_with("tt") => (number(season), number(episode)),
        [_, _, season, episode] => (number(season), number(episode)),
        [_, _, episode] => (None, number(episode)),
        _ => (None, None),
    }
}

/// A title nothing is known about.
pub(crate) fn bare(kind: &str, id: &str) -> Title {
    Title {
        r#type: kind.to_owned(),
        id: id.to_owned(),
        name: id.to_owned(),
        poster: None,
        poster_large: None,
        poster_shape: Shape::Poster,
        background: None,
        background_large: None,
        background_small: None,
        logo: None,
        description: None,
        release_info: None,
        released_at: None,
        runtime_ms: None,
        rating: None,
        genres: Vec::new(),
        season_count: None,
    }
}

pub(crate) fn check_ids(kind: &str, id: &str) -> Result<()> {
    let fine = |text: &str| !text.trim().is_empty() && text.len() <= 300;
    if fine(kind) && fine(id) {
        return Ok(());
    }
    Err(Error::invalid("type and id must have 1 to 300 characters"))
}

pub(crate) fn title_context(kind: &str, id: &str) -> String {
    format!("titles:{kind}:{id}")
}

fn page_size(limit: Option<i64>) -> i64 {
    limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE)
}

/// Lists go down the ranks: what is added meanwhile shifts nothing.
fn before(cursor: Option<&str>) -> Result<i64> {
    let Some(cursor) = cursor else {
        return Ok(i64::MAX);
    };
    cursor
        .parse()
        .map_err(|_| Error::invalid("cursor is not one we gave"))
}

fn next_cursor<T>(rows: &[T], limit: i64, rank: impl Fn(&T) -> i64) -> Option<String> {
    let last = rows.last().filter(|_| rows.len() as i64 == limit)?;
    Some(rank(last).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_numbers_of_an_episode() {
        for (id, numbers) in [
            ("tt1:2:3", (Some(2), Some(3))),
            ("kitsu:123:4", (None, Some(4))),
            ("tmdb:7:2:3", (Some(2), Some(3))),
            ("tmdb:7", (None, None)),
            ("tt1", (None, None)),
            ("abc", (None, None)),
        ] {
            assert_eq!(numbers_of(id), numbers, "{id}");
        }
    }
}
