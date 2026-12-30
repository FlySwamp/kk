//! Everything the user did, title by title. It is read from the disk once, then only the titles that
//! change are read again: lists over years of history cost nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use sqlx::{AssertSqlSafe, FromRow, SqliteConnection};

use crate::error::Result;
use crate::storage::memory::Changes;
use crate::watching::continuity::Viewed;
use crate::watching::lists::Feedback;
use crate::watching::progress::{IDLE, MIN_RESUME_MS, Parts, PlayerState, resume_ms};
use crate::watching::tastes::Taste;
use crate::{Core, lock, now_ms};

/// Beyond, reading everything again is quicker.
const MANY: usize = 200;

const VIEWINGS: &str = "SELECT type, title_id, video_id, season, episode, rank, updated_at, state,
    position_ms, duration_ms, credits_ms, seen, finished, by_hand
    FROM viewings WHERE profile_id = 1 AND rank > 0";

/// By type and id.
pub(crate) type Key = (String, String);

/// A line of the history.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct Viewing {
    pub r#type: String,
    pub title_id: String,
    pub video_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub rank: i64,
    pub updated_at: i64,
    pub state: PlayerState,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub credits_ms: Option<i64>,
    pub seen: String,
    pub finished: bool,
    pub by_hand: bool,
}

#[derive(Debug, Default, FromRow)]
struct Decision {
    r#type: String,
    title_id: String,
    listed_at: Option<i64>,
    listed_rank: Option<i64>,
    feedback: Option<Feedback>,
    feedback_at: Option<i64>,
    dismissed_rank: Option<i64>,
    forgotten: bool,
}

/// What the user did with one title.
#[derive(Debug, Clone, Default)]
pub(crate) struct Doing {
    pub videos: Vec<Viewed>,
    /// Absent when it was never opened.
    pub taste: Option<Taste>,
    /// Of the last playback.
    pub rank: i64,
    pub at: i64,
    /// The last playback was not left.
    open: bool,
    /// When it was put in the list, and its place there.
    pub listed: Option<(i64, i64)>,
    pub feedback: Option<(Feedback, i64)>,
    pub dismissed_rank: i64,
    pub forgotten: bool,
}

impl Doing {
    fn of(lines: &[Viewing], decision: Decision) -> Self {
        let last = lines.last();
        Self {
            videos: summarize(lines),
            taste: (!lines.is_empty()).then(|| Taste::of(lines)),
            rank: last.map_or(0, |line| line.rank),
            at: last.map_or(0, |line| line.updated_at),
            open: last.is_some_and(|line| {
                matches!(line.state, PlayerState::Playing | PlayerState::Paused) && !line.by_hand
            }),
            listed: decision.listed_at.zip(decision.listed_rank),
            feedback: decision.feedback.zip(decision.feedback_at),
            dismissed_rank: decision.dismissed_rank.unwrap_or(0),
            forgotten: decision.forgotten,
        }
    }

    /// Watched, listed, judged or refused: not something to suggest.
    pub fn known(&self) -> bool {
        self.rank > 0 || self.listed.is_some() || self.feedback.is_some() || self.forgotten
    }

    pub fn refused(&self) -> bool {
        self.forgotten || matches!(self.feedback, Some((Feedback::NotForMe, _)))
    }

    /// A player is showing it right now.
    pub fn playing(&self) -> bool {
        self.open && (0..IDLE.as_millis() as i64).contains(&(now_ms() - self.at))
    }

    /// Ids of the videos watched to the end.
    pub fn watched(&self) -> HashSet<&str> {
        let watched = self.videos.iter().filter(|v| v.finished_rank.is_some());
        watched.map(|v| &*v.video_id).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Doings(HashMap<String, HashMap<String, Arc<Doing>>>);

impl Doings {
    pub fn get(&self, kind: &str, id: &str) -> Option<&Arc<Doing>> {
        self.0.get(kind)?.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str, &Arc<Doing>)> {
        let kinds = self.0.iter();
        kinds.flat_map(|(kind, titles)| titles.iter().map(move |(id, d)| (&**kind, &**id, d)))
    }

    pub fn known(&self, kind: &str, id: &str) -> bool {
        self.get(kind, id).is_some_and(|doing| doing.known())
    }

    fn put(&mut self, (kind, id): Key, doing: Option<Doing>) {
        let titles = self.0.entry(kind).or_default();
        match doing {
            Some(doing) => titles.insert(id, Arc::new(doing)),
            None => titles.remove(&id),
        };
    }
}

#[derive(Debug, Default)]
pub(crate) struct Index {
    /// With the number of times everything had changed when it was read.
    held: tokio::sync::Mutex<Option<(u64, Arc<Doings>)>>,
    /// Titles changed since, each with a number that tells its changes apart.
    changed: Mutex<HashMap<Key, u64>>,
    count: Changes,
}

impl Core {
    /// To call once a change of this title is saved.
    pub(crate) fn did(&self, kind: &str, id: &str) {
        self.index.count.add();
        let key = (kind.to_owned(), id.to_owned());
        lock(&self.index.changed).insert(key, self.index.count.now());
    }

    pub(crate) async fn doings(&self) -> Result<Arc<Doings>> {
        // Held while reading: whoever comes meanwhile gets the new one.
        let mut held = self.index.held.lock().await;
        let version = self.events.resyncs.now();
        let changed: Vec<(Key, u64)> = {
            let changed = lock(&self.index.changed);
            changed.iter().map(|(key, n)| (key.clone(), *n)).collect()
        };
        let current = held.as_mut().filter(|(v, _)| *v == version);
        if let Some((_, doings)) = current.filter(|_| changed.len() <= MANY) {
            if !changed.is_empty() {
                let mut read = Vec::with_capacity(changed.len());
                for (key, _) in &changed {
                    read.push(self.read_doings(Some(key)).await?.remove(key));
                }
                self.is_read(&changed);
                let doings = Arc::make_mut(doings);
                for ((key, _), doing) in changed.into_iter().zip(read) {
                    doings.put(key, doing);
                }
            }
            return Ok(doings.clone());
        }
        let mut doings = Doings::default();
        for (key, doing) in self.read_doings(None).await? {
            doings.put(key, Some(doing));
        }
        self.is_read(&changed);
        let doings = Arc::new(doings);
        *held = Some((version, doings.clone()));
        Ok(doings)
    }

    /// Only once they are read: a reader that is stopped before leaves them for the next one. What
    /// changed again meanwhile has another number, and stays.
    fn is_read(&self, changes: &[(Key, u64)]) {
        let mut changed = lock(&self.index.changed);
        for (key, n) in changes {
            if changed.get(key) == Some(n) {
                changed.remove(key);
            }
        }
    }

    /// All the titles, or only one.
    async fn read_doings(&self, only: Option<&Key>) -> Result<HashMap<Key, Doing>> {
        let these = only.map_or("", |_| "AND type = ? AND title_id = ?");
        let viewings = format!("{VIEWINGS} {these} ORDER BY rank");
        let decisions = format!(
            "SELECT type, title_id, listed_at, listed_rank, feedback, feedback_at, dismissed_rank,
                forgotten
             FROM decisions WHERE profile_id = 1 {these}"
        );
        let mut viewings = sqlx::query_as(AssertSqlSafe(viewings));
        let mut decisions = sqlx::query_as(AssertSqlSafe(decisions));
        if let Some((kind, id)) = only {
            viewings = viewings.bind(kind).bind(id);
            decisions = decisions.bind(kind).bind(id);
        }
        // One transaction: both show the same moment.
        let mut tx = self.db.reader().begin().await?;
        let viewings: Vec<Viewing> = viewings.fetch_all(&mut *tx).await?;
        let decisions: Vec<Decision> = decisions.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut titles: HashMap<Key, (Vec<Viewing>, Decision)> = HashMap::new();
        for line in viewings {
            let key = (line.r#type.clone(), line.title_id.clone());
            titles.entry(key).or_default().0.push(line);
        }
        for decision in decisions {
            let key = (decision.r#type.clone(), decision.title_id.clone());
            titles.entry(key).or_default().1 = decision;
        }
        let doings = titles
            .into_iter()
            .map(|(key, (lines, decision))| (key, Doing::of(&lines, decision)));
        Ok(doings.collect())
    }
}

/// The lines of one title as they are now, for whoever is about to write.
pub(crate) async fn lines_of(
    db: &mut SqliteConnection,
    kind: &str,
    id: &str,
) -> Result<Vec<Viewing>> {
    let sql = format!("{VIEWINGS} AND type = ? AND title_id = ? ORDER BY rank");
    let lines = sqlx::query_as(AssertSqlSafe(sql)).bind(kind).bind(id);
    Ok(lines.fetch_all(db).await?)
}

/// One entry for each video, from the lines of a title in the order of what the user did.
pub(crate) fn summarize(viewings: &[Viewing]) -> Vec<Viewed> {
    let mut videos: Vec<Viewed> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for line in viewings {
        let place = *places.entry(&line.video_id).or_insert_with(|| {
            videos.push(Viewed {
                video_id: line.video_id.clone(),
                ..Viewed::default()
            });
            videos.len() - 1
        });
        let video = &mut videos[place];
        video.season = line.season.or(video.season);
        video.episode = line.episode.or(video.episode);
        video.rank = line.rank;
        video.updated_at = line.updated_at;
        if line.duration_ms > 0 {
            video.duration_ms = line.duration_ms as u64;
        }
        if line.finished {
            video.finished_rank = Some(line.rank);
            video.finished_times += 1;
            video.resume_ms = None;
        } else {
            let position = line.position_ms as u64;
            // Opened and closed at once: the place where the user was before stays.
            let hardly_opened = position < MIN_RESUME_MS
                && Parts::parse(&line.seen).length(u64::MAX) < MIN_RESUME_MS;
            if !hardly_opened {
                let credits = line.credits_ms.map(|ms| ms as u64);
                video.resume_ms = resume_ms(position, line.duration_ms as u64, credits);
            }
        }
    }
    videos
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(video_id: &str, rank: i64, position_s: i64, finished: bool) -> Viewing {
        Viewing {
            r#type: "series".to_owned(),
            title_id: "tt1".to_owned(),
            video_id: video_id.to_owned(),
            season: Some(1),
            episode: Some(1),
            rank,
            updated_at: rank,
            state: PlayerState::Stopped,
            position_ms: position_s * 1000,
            duration_ms: 3_600_000,
            credits_ms: None,
            seen: "[]".to_owned(),
            finished,
            by_hand: false,
        }
    }

    #[test]
    fn a_video_is_the_sum_of_its_playbacks() {
        let lines = [
            line("a", 1, 3500, true),
            line("b", 2, 600, false),
            line("a", 3, 1200, false),
        ];
        let videos = summarize(&lines);
        assert_eq!(videos.len(), 2);
        let a = &videos[0];
        assert_eq!((a.finished_rank, a.finished_times), (Some(1), 1));
        assert_eq!(a.resume_ms, Some(1_195_000), "being watched again");
        assert_eq!(videos[1].finished_rank, None);
        // Opened by mistake after having finished it.
        let videos = summarize(&[line("a", 1, 3500, true), line("a", 2, 3, false)]);
        assert_eq!((videos[0].resume_ms, videos[0].finished_times), (None, 1));
        let videos = summarize(&[line("a", 1, 1200, false), line("a", 2, 3, false)]);
        assert_eq!(videos[0].resume_ms, Some(1_195_000));
        let videos = summarize(&[line("a", 1, 1200, false), line("a", 2, 3500, false)]);
        assert_eq!(videos[0].resume_ms, None, "in the credits");
    }
}
