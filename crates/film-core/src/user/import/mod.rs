//! What the user did in another app (watched, left in the middle, listed), merged into our history
//! by date. Importing twice changes nothing twice.

mod nuvio;
mod stremio;

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use url::Url;
use utoipa::ToSchema;

use crate::error::Result;
use crate::events::Event;
use crate::storage::secret::Secret;
use crate::watching::lists::{check_ids, decide};
use crate::{Core, now_ms};

pub use stremio::StremioLogin;

/// Titles whose name and poster are fetched at once after an import.
const TITLES_KEPT: usize = 200;
const TITLES_AT_ONCE: usize = 8;
/// 100 hours: more is a mistake of the other app.
const MAX_MS: u64 = 100 * 60 * 60 * 1000;

/// `(id, type, title_id, video_id, rank, updated_at, finished)` of a line of the history.
type Line = (String, String, String, String, i64, i64, bool);
/// `(type, title_id, listed_at, listed_rank, dismissed_rank, refused, forgotten)`.
type Decision = (
    String,
    String,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    bool,
    bool,
);

/// Something done in another app.
#[derive(Debug, Clone)]
pub(crate) struct Past {
    pub kind: String,
    pub title_id: String,
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub at: i64,
    pub what: What,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Finished,
    /// Left in the middle.
    Left {
        position_ms: u64,
        duration_ms: u64,
    },
}

/// A title of the list of another app.
#[derive(Debug, Clone)]
pub(crate) struct Listed {
    pub kind: String,
    pub title_id: String,
    pub at: i64,
}

/// What came in.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Imported {
    pub watched: u32,
    pub in_progress: u32,
    pub listed: u32,
    pub addons: u32,
    /// Addons that could not be added, by name.
    pub addons_refused: Vec<String>,
    /// Series whose episodes could not be read: no addon knows them.
    pub unknown_series: u32,
}

/// Something that has a place in the order of what the user did.
#[derive(Debug)]
enum Place {
    Viewing(String),
    Listed(String, String),
    /// Out of "continue". It has no date of its own.
    Dismissed(String, String),
}

/// What an import adds to that order.
enum New {
    Line(String, Past),
    Listed(Listed),
}

impl New {
    /// By date. At the same one, what was left comes after what was finished.
    fn order(&self) -> (i64, bool, Option<u32>, Option<u32>, &str) {
        match self {
            Self::Line(_, p) => {
                let left = p.what != What::Finished;
                (p.at, left, p.season, p.episode, &p.video_id)
            }
            Self::Listed(l) => (l.at, false, None, None, &l.title_id),
        }
    }

    fn title(&self) -> (&str, &str) {
        match self {
            Self::Line(_, p) => (&p.kind, &p.title_id),
            Self::Listed(l) => (&l.kind, &l.title_id),
        }
    }
}

impl Core {
    /// Writes everything, or nothing. Gives how many videos finished, videos left in the middle and
    /// titles of the list are new.
    pub(crate) async fn import_past(
        &self,
        app: &str,
        past: Vec<Past>,
        listed: Vec<Listed>,
    ) -> Result<(u32, u32, u32)> {
        let now = now_ms();
        self.db.backup_now(now).await?;
        let mut tx = self.db.writer().begin().await?;
        let lines: Vec<Line> = sqlx::query_as(
            "SELECT id, type, title_id, video_id, rank, updated_at, finished FROM viewings
             WHERE profile_id = 1 AND rank > 0",
        )
        .fetch_all(&mut *tx)
        .await?;
        let decisions: Vec<Decision> = sqlx::query_as(
            "SELECT type, title_id, listed_at, listed_rank, dismissed_rank,
                    forgotten OR feedback IS 'not_for_me', forgotten
                 FROM decisions WHERE profile_id = 1",
        )
        .fetch_all(&mut *tx)
        .await?;

        // One line for each video, finished and left apart, with the latest date.
        let mut wanted: HashMap<String, Past> = HashMap::new();
        // What the user removed from the history here does not come back.
        let forgotten: HashSet<(&str, &str)> = decisions
            .iter()
            .filter(|d| d.6)
            .map(|d| (&*d.0, &*d.1))
            .collect();
        for mut p in past {
            if forgotten.contains(&(&*p.kind, &*p.title_id)) {
                continue;
            }
            if check_ids(&p.kind, &p.title_id).is_err() || check_ids(&p.kind, &p.video_id).is_err()
            {
                continue;
            }
            p.at = p.at.clamp(0, now);
            if let What::Left {
                position_ms,
                duration_ms,
            } = &mut p.what
            {
                *position_ms = (*position_ms).min(MAX_MS);
                *duration_ms = (*duration_ms).min(MAX_MS);
            }
            let id = line_id(app, &p, p.what == What::Finished);
            if wanted.get(&id).is_none_or(|known| known.at < p.at) {
                wanted.insert(id, p);
            }
        }
        let finished_here: HashSet<(&str, &str, &str)> = lines
            .iter()
            .filter(|line| line.6)
            .map(|line| (&*line.1, &*line.2, &*line.3))
            .collect();
        let known: HashMap<&str, i64> = lines.iter().map(|line| (&*line.0, line.5)).collect();
        let mut new: Vec<New> = Vec::new();
        for (id, p) in &wanted {
            let skip = match p.what {
                What::Finished => {
                    finished_here.contains(&(&p.kind, &p.title_id, &p.video_id))
                        || known.contains_key(&**id)
                }
                What::Left { .. } => {
                    let finished = wanted.get(&line_id(app, p, true));
                    // At the same date, it is being watched again.
                    finished.is_some_and(|f| f.at > p.at)
                        || known.get(&**id).is_some_and(|at| *at >= p.at)
                }
            };
            if !skip {
                new.push(New::Line(id.clone(), p.clone()));
            }
        }
        let mut taken: HashSet<(String, String)> = decisions
            .iter()
            .filter(|d| d.3.is_some() || d.5)
            .map(|d| (d.0.clone(), d.1.clone()))
            .collect();
        let mut listed = listed;
        listed.sort_by_key(|l| std::cmp::Reverse(l.at));
        for mut l in listed {
            l.at = l.at.clamp(0, now);
            if check_ids(&l.kind, &l.title_id).is_ok()
                && taken.insert((l.kind.clone(), l.title_id.clone()))
            {
                new.push(New::Listed(l));
            }
        }
        new.sort_by(|a, b| a.order().cmp(&b.order()));

        // Everything that already has a place, in that order. A line imported before and left
        // later since takes its new place.
        let moved: HashSet<&str> = new
            .iter()
            .filter_map(|n| match n {
                New::Line(id, _) => Some(&**id),
                New::Listed(_) => None,
            })
            .collect();
        let mut old: Vec<(i64, Option<i64>, Place)> = lines
            .iter()
            .filter(|line| !moved.contains(&*line.0))
            .map(|line| (line.4, Some(line.5), Place::Viewing(line.0.clone())))
            .collect();
        for (kind, id, listed_at, listed_rank, dismissed_rank, ..) in &decisions {
            if let Some(rank) = listed_rank {
                let place = Place::Listed(kind.clone(), id.clone());
                old.push((*rank, *listed_at, place));
            }
            if let Some(rank) = dismissed_rank {
                old.push((*rank, None, Place::Dismissed(kind.clone(), id.clone())));
            }
        }
        old.sort_by_key(|(rank, ..)| *rank);
        let mut before = i64::MIN;
        let dates: Vec<i64> = old
            .iter()
            .map(|(_, at, _)| {
                before = at.unwrap_or(before);
                before
            })
            .collect();
        let added: Vec<i64> = new.iter().map(|n| n.order().0).collect();
        let (old_ranks, new_ranks) = merge(&dates, &added);

        for ((rank, _, place), to) in old.iter().zip(old_ranks) {
            if *rank != to {
                move_to(&mut tx, place, to).await?;
            }
        }
        let (mut watched, mut in_progress, mut in_list) = (0, 0, 0);
        for (item, rank) in new.iter().zip(&new_ranks) {
            match item {
                New::Line(id, p) => {
                    match p.what {
                        What::Finished => watched += 1,
                        What::Left { .. } => in_progress += 1,
                    }
                    write_line(&mut tx, id, p, *rank).await?;
                }
                New::Listed(l) => {
                    in_list += 1;
                    let set = format!("listed_at = {}, listed_rank = {rank}", l.at);
                    decide(&mut tx, &l.kind, &l.title_id, &set).await?;
                }
            }
        }
        sqlx::query("UPDATE ranks SET last = max(last, ?)")
            .bind((old.len() + new.len()) as i64)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let mut seen = HashSet::new();
        let recent: Vec<(String, String)> = new
            .iter()
            .rev()
            .map(New::title)
            .filter(|title| seen.insert(*title))
            .take(TITLES_KEPT)
            .map(|(kind, id)| (kind.to_owned(), id.to_owned()))
            .collect();
        self.keep_titles(recent);
        self.events.send(Event::Resync);
        Ok((watched, in_progress, in_list))
    }

    fn keep_titles(&self, titles: Vec<(String, String)>) {
        let core = self.clone();
        tokio::spawn(async move {
            futures::stream::iter(titles)
                .map(|(kind, id)| {
                    let core = core.clone();
                    async move { core.keep_title(&kind, &id).await }
                })
                .buffer_unordered(TITLES_AT_ONCE)
                .collect::<()>()
                .await;
        });
    }

    /// Adds these addons one after the other, in their order.
    async fn import_addons(
        &self,
        addons: Vec<(String, String)>,
        done: &mut Imported,
    ) -> Result<()> {
        let installed = self.installed().await?;
        let mut known: HashSet<String> = installed.iter().map(|a| a.id.clone()).collect();
        for (link, name) in addons {
            match self.add_addon(&Secret::new(link)).await {
                Ok(addon) => done.addons += u32::from(known.insert(addon.id)),
                Err(_) => done.addons_refused.push(name),
            }
        }
        Ok(())
    }
}

/// The only part of an addon link that may be shown.
fn addon_host(link: &str) -> String {
    let host = Url::parse(link)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    host.unwrap_or_else(|| "?".to_owned())
}

/// Always the same for the same thing: a second import finds it.
fn line_id(app: &str, p: &Past, finished: bool) -> String {
    let what = if finished { "finished" } else { "left" };
    let text = format!("{app}|{}|{}|{}|{what}", p.kind, p.title_id, p.video_id);
    let digest = Sha256::digest(text.as_bytes());
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// New ranks from 1. `old` are the dates of what is there, in its order, which does not change;
/// `new` are sorted dates. Each new one goes before the first old one that is later.
fn merge(old: &[i64], new: &[i64]) -> (Vec<i64>, Vec<i64>) {
    let mut old_ranks = Vec::with_capacity(old.len());
    let mut new_ranks = Vec::with_capacity(new.len());
    let mut rank = 0;
    for date in old {
        while new.get(new_ranks.len()).is_some_and(|at| at < date) {
            rank += 1;
            new_ranks.push(rank);
        }
        rank += 1;
        old_ranks.push(rank);
    }
    while new_ranks.len() < new.len() {
        rank += 1;
        new_ranks.push(rank);
    }
    (old_ranks, new_ranks)
}

async fn move_to(db: &mut SqliteConnection, place: &Place, rank: i64) -> Result<()> {
    let query = match place {
        Place::Viewing(id) => sqlx::query("UPDATE viewings SET rank = ? WHERE id = ?")
            .bind(rank)
            .bind(id),
        Place::Listed(kind, id) => sqlx::query(
            "UPDATE decisions SET listed_rank = ?
             WHERE profile_id = 1 AND type = ? AND title_id = ?",
        )
        .bind(rank)
        .bind(kind)
        .bind(id),
        Place::Dismissed(kind, id) => sqlx::query(
            "UPDATE decisions SET dismissed_rank = ?
             WHERE profile_id = 1 AND type = ? AND title_id = ?",
        )
        .bind(rank)
        .bind(kind)
        .bind(id),
    };
    query.execute(db).await?;
    Ok(())
}

async fn write_line(db: &mut SqliteConnection, id: &str, p: &Past, rank: i64) -> Result<()> {
    let (finished, position_ms, duration_ms) = match p.what {
        What::Finished => (true, 0, 0),
        What::Left {
            position_ms,
            duration_ms,
        } => (false, position_ms, duration_ms),
    };
    let seen = match finished {
        true => "[]".to_owned(),
        false => format!("[[0,{position_ms}]]"),
    };
    sqlx::query(
        "INSERT INTO viewings (id, type, title_id, video_id, season, episode, rank, started_at,
            updated_at, state, position_ms, duration_ms, seen, base, finished, by_hand)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, 'stopped', ?9, ?10, ?11, ?11, ?12, ?12)
         ON CONFLICT (id) DO UPDATE SET rank = ?7, updated_at = ?8, position_ms = ?9,
            duration_ms = ?10, seen = ?11, base = ?11",
    )
    .bind(id)
    .bind(&p.kind)
    .bind(&p.title_id)
    .bind(&p.video_id)
    .bind(p.season)
    .bind(p.episode)
    .bind(rank)
    .bind(p.at)
    .bind(position_ms as i64)
    .bind(duration_ms as i64)
    .bind(seen)
    .bind(finished)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::storage::secret::Vault;

    #[test]
    fn new_things_go_by_date_and_old_ones_keep_their_order() {
        // The third old one is dated before the second: a clock was wrong.
        let (old, new) = merge(&[10, 30, 20, 40], &[5, 10, 35, 50]);
        assert_eq!(old, [2, 4, 5, 7]);
        assert_eq!(new, [1, 3, 6, 8]);
    }

    fn past(n: u32, at: i64) -> Past {
        Past {
            kind: "movie".to_owned(),
            title_id: format!("tt{n}"),
            video_id: format!("tt{n}"),
            season: None,
            episode: None,
            at,
            what: What::Finished,
        }
    }

    async fn core(dir: &std::path::Path) -> Core {
        Core::open(dir, Vault::from_key(&[1; 32])).await.unwrap()
    }

    #[tokio::test]
    async fn a_dismissed_title_stays_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let core = core(dir.path()).await;
        core.import_past("a", vec![past(1, 100)], Vec::new())
            .await
            .unwrap();
        core.dismiss("movie", "tt1").await.unwrap();
        // Older than the dismissal, then newer than it.
        core.import_past("a", vec![past(2, 50), past(3, 200)], Vec::new())
            .await
            .unwrap();
        let ranks: Vec<(String, i64)> =
            sqlx::query_as("SELECT title_id, rank FROM viewings ORDER BY rank")
                .fetch_all(core.db.reader())
                .await
                .unwrap();
        let ranks: Vec<_> = ranks.iter().map(|(id, rank)| (&**id, *rank)).collect();
        assert_eq!(ranks, [("tt2", 1), ("tt1", 2), ("tt3", 4)]);
        let (dismissed, last): (i64, i64) =
            sqlx::query_as("SELECT dismissed_rank, (SELECT last FROM ranks) FROM decisions")
                .fetch_one(core.db.reader())
                .await
                .unwrap();
        assert_eq!((dismissed, last), (3, 4));
    }

    #[tokio::test]
    #[ignore = "speed, in release: cargo test --release -p film-core twenty_thousand -- --ignored"]
    async fn twenty_thousand_lines_come_in_under_three_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let core = core(dir.path()).await;
        // Half of them go between lines already there: all of those move.
        let half = |from: u32| (from..20_000).step_by(2).map(|n| past(n, i64::from(n)));
        core.import_past("a", half(1).collect(), Vec::new())
            .await
            .unwrap();
        let start = Instant::now();
        let done = core
            .import_past("a", half(0).collect(), Vec::new())
            .await
            .unwrap();
        let alone = start.elapsed();
        assert_eq!(done, (10_000, 0, 0));
        let start = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let fresh = self::core(dir.path()).await;
        let all = (0..20_000).map(|n| past(n, i64::from(n))).collect();
        fresh.import_past("a", all, Vec::new()).await.unwrap();
        println!("merge {alone:?}, fresh {:?}", start.elapsed());
        assert!(alone.as_secs() < 3 && start.elapsed().as_secs() < 3);
    }
}
