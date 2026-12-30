// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/watching/domain/WatchingPolicies.kt

//! Follows a playback: where it is, what was really watched, and whether the video counts as
//! watched. The messages of a player can arrive late, twice or in disorder: the result is always
//! computed from all of them, in the order of their numbers.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};
use utoipa::ToSchema;

use crate::error::{Code, Error, Result};
use crate::events::Event;
use crate::services::skip::content_end_ms;
use crate::storage::cache::DAY;
use crate::{Core, lock, now_ms};

/// Shorter videos are clips that explain a failure, not something to watch.
const MIN_REAL_MS: u64 = 121_000;
/// Stremio's rule: a video whose end was only jumped to is not a watched one.
const REALLY_WATCHED: f64 = 0.7;
/// Opened by mistake rather than started.
pub(crate) const MIN_RESUME_MS: u64 = 30_000;
/// Starting again a little before helps to remember the scene.
const RESUME_BACK_MS: u64 = 5_000;
/// Between two messages: how much faster than the clock a video may go without having jumped.
const CLOCK_ERROR: f64 = 1.1;
const CLOCK_ERROR_MS: f64 = 2_000.0;
const AFTER_LEAVING: Duration = Duration::from_secs(5);
/// A day of messages, one every five seconds.
const MAX_BEATS: u32 = 20_000;
/// 100 hours: more is a mistake of the player.
const MAX_MS: u64 = 100 * 60 * 60 * 1000;
/// Without news for this long, nobody is watching any more.
pub(crate) const IDLE: Duration = Duration::from_secs(30 * 60);

/// News of a player: every 10 seconds, and at each pause, jump and stop. For a jump, send one just
/// before and one just after.
#[derive(Debug, Clone, PartialEq, Deserialize, ToSchema)]
pub struct Beat {
    /// 1, 2, 3... for this playback. A message sent again keeps its number.
    #[schema(minimum = 1)]
    pub n: u32,
    /// Milliseconds since the playback started, pauses included, by a clock that never goes back.
    pub at_ms: u64,
    pub position_ms: u64,
    /// 0 when the player does not know it yet.
    #[serde(default)]
    pub duration_ms: u64,
    pub state: PlayerState,
    /// 1 when absent.
    #[serde(default = "normal_speed")]
    pub speed: f64,
    /// The user did something since the last message: somebody is there.
    #[serde(default)]
    pub touched: bool,
}

fn normal_speed() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum PlayerState {
    Playing,
    Paused,
    /// The video came to its end by itself.
    Ended,
    /// The user left.
    Stopped,
}

/// Where a playback stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Progress {
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Really watched since the video was last finished, each part counted once.
    pub watched_ms: u64,
    /// Counts as watched.
    pub finished: bool,
}

/// Parts of a video, sorted and apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Parts(Vec<(u64, u64)>);

impl Parts {
    pub fn parse(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }

    fn json(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn join(&mut self, other: &Self) {
        self.0.extend_from_slice(&other.0);
        self.0.sort_unstable();
        let mut joined: Vec<(u64, u64)> = Vec::with_capacity(self.0.len());
        for (from, to) in self.0.drain(..) {
            match joined.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => joined.push((from, to)),
            }
        }
        self.0 = joined;
    }

    /// How much of the video before `end` they cover.
    pub fn length(&self, end: u64) -> u64 {
        let covered = self
            .0
            .iter()
            .map(|(from, to)| to.min(&end) - from.min(&end));
        covered.sum()
    }
}

#[derive(Debug, Clone, FromRow)]
struct Message {
    n: u32,
    at_ms: i64,
    position_ms: i64,
    duration_ms: i64,
    state: PlayerState,
    speed: f64,
}

/// The parts played between messages in order. A jump plays nothing.
fn played(messages: &[Message]) -> Vec<(u64, u64)> {
    let mut parts = Vec::new();
    for pair in messages.windows(2) {
        let [from, to] = pair else { continue };
        let elapsed = (to.at_ms - from.at_ms).max(0) as f64;
        let moved = to.position_ms - from.position_ms;
        let possible = elapsed * from.speed.max(to.speed) * CLOCK_ERROR + CLOCK_ERROR_MS;
        if from.state == PlayerState::Playing && moved > 0 && moved as f64 <= possible {
            parts.push((from.position_ms as u64, to.position_ms as u64));
        }
    }
    parts
}

/// Both rules at once: playing reached the end (Nuvio), after really watching the rest (Stremio).
/// `before` is what was already seen, `played` what came after, in order.
fn is_finished(
    before: &Parts,
    played: &[(u64, u64)],
    duration_ms: u64,
    credits_ms: Option<u64>,
) -> bool {
    if duration_ms < MIN_REAL_MS {
        return false;
    }
    let end = content_end_ms(credits_ms, duration_ms);
    let mut last = 0;
    let mut seen = before.clone();
    played.iter().enumerate().any(|(n, (_, to))| {
        // Having looked at the end first does not count when only the middle plays.
        *to >= end && {
            seen.join(&Parts(played[last..=n].to_vec()));
            last = n + 1;
            seen.length(end) as f64 >= end as f64 * REALLY_WATCHED
        }
    })
}

/// Where to start again. `None` when there is no reason not to start from the beginning.
pub(crate) fn resume_ms(
    position_ms: u64,
    duration_ms: u64,
    credits_ms: Option<u64>,
) -> Option<u64> {
    let clip = (1..MIN_REAL_MS).contains(&duration_ms);
    let over = duration_ms > 0 && position_ms >= content_end_ms(credits_ms, duration_ms);
    (position_ms >= MIN_RESUME_MS && !clip && !over).then(|| position_ms - RESUME_BACK_MS)
}

/// The next number in the order of what the user does.
pub(crate) async fn next_rank(db: &mut SqliteConnection) -> Result<i64> {
    let next = sqlx::query_scalar("UPDATE ranks SET last = last + 1 RETURNING last");
    Ok(next.fetch_one(db).await?)
}

#[derive(Debug, Clone, FromRow)]
struct Followed {
    r#type: String,
    title_id: String,
    video_id: String,
    rank: i64,
    state: PlayerState,
    position_ms: i64,
    duration_ms: i64,
    credits_ms: Option<i64>,
    seen: String,
    finished: bool,
    base: String,
    base_finished: bool,
    base_n: u32,
}

const FOLLOWED: &str = "SELECT type, title_id, video_id, rank, state, position_ms, duration_ms,
    credits_ms, seen, finished, base, base_finished, base_n
    FROM viewings WHERE id = ? AND by_hand = 0";

impl Core {
    pub async fn progress(&self, session: &str, beat: &Beat) -> Result<Progress> {
        let sane = beat.position_ms <= MAX_MS && beat.duration_ms <= MAX_MS && beat.at_ms < 1 << 53;
        if !sane || !(0.0..=16.0).contains(&beat.speed) || !(1..=MAX_BEATS * 10).contains(&beat.n) {
            return Err(Error::invalid(
                "n, at_ms, position_ms, duration_ms or speed is out of range",
            ));
        }
        if let Some(session) = lock(&self.sessions).get(session) {
            *lock(&session.used) = tokio::time::Instant::now();
        }
        self.follow_pace(session, beat).await;
        let mut tx = self.db.writer().begin().await?;
        let before = followed(&mut tx, session).await?;
        let mut all = earlier_parts(&mut tx, session, &before).await?;
        let new = beat.n > before.base_n && save_beat(&mut tx, session, beat).await?;
        if !new {
            all.join(&Parts::parse(&before.seen));
            return Ok(standing(&before, &all));
        }
        // In order, as nearly always, the last two messages are enough. Else all of them are read
        // again.
        let mut messages = messages_of(&mut tx, session, 2).await?;
        let in_order = messages.last().is_some_and(|last| last.n == beat.n);
        if !in_order {
            messages = messages_of(&mut tx, session, MAX_BEATS).await?;
        }
        let mut after = before.clone();
        if let Some(last) = messages.last() {
            (after.state, after.position_ms) = (last.state, last.position_ms);
        }
        // Once left, a playback stays left: the messages still on their way only complete it.
        if before.state == PlayerState::Stopped {
            after.state = PlayerState::Stopped;
        }
        // A late message changes what was watched, not the order of what the user did.
        // Nor does a player on pause: what the user removed or put aside meanwhile stays so.
        let alive = beat.state == PlayerState::Playing || after.position_ms != before.position_ms;
        let (mut seen, finished) = if in_order {
            if alive {
                after.rank = next_rank(&mut tx).await?;
            }
            (Parts::parse(&before.seen), before.finished)
        } else {
            (Parts::parse(&before.base), before.base_finished)
        };
        let known = messages.iter().rev().map(|m| m.duration_ms);
        after.duration_ms = known
            .into_iter()
            .find(|d| *d > 0)
            .unwrap_or(before.duration_ms);
        let played = played(&messages);
        all.join(&seen);
        let credits_ms = before.credits_ms.map(|ms| ms as u64);
        after.finished =
            finished || is_finished(&all, &played, after.duration_ms as u64, credits_ms);
        let played = Parts(played);
        seen.join(&played);
        all.join(&played);
        let progress = standing(&after, &all);
        sqlx::query(
            "UPDATE viewings SET rank = ?, updated_at = ?, state = ?, position_ms = ?,
                duration_ms = ?, seen = ?, finished = ?, chain = iif(?, 0, chain) WHERE id = ?",
        )
        .bind(after.rank)
        .bind(now_ms())
        .bind(after.state)
        .bind(after.position_ms)
        .bind(after.duration_ms)
        .bind(seen.json()?)
        .bind(after.finished)
        .bind(beat.touched)
        .bind(session)
        .execute(&mut *tx)
        .await?;
        if before.rank == 0 && after.rank > 0 {
            // Watching it again: the user changed their mind.
            sqlx::query("UPDATE decisions SET forgotten = 0 WHERE type = ? AND title_id = ?")
                .bind(&before.r#type)
                .bind(&before.title_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.did(&before.r#type, &before.title_id);
        self.beats.add();
        self.prepare_next(
            session,
            progress.position_ms,
            progress.duration_ms,
            credits_ms,
        );
        let left = |state| matches!(state, PlayerState::Ended | PlayerState::Stopped);
        if (before.rank == 0) != (after.rank == 0)
            || before.finished != after.finished
            || left(before.state) != left(after.state)
        {
            self.events.send(Event::WatchingChanged {
                r#type: before.r#type,
                title_id: before.title_id,
            });
        }
        Ok(progress)
    }

    /// The user left the player. Messages still on their way are accepted.
    pub async fn stop(&self, session: &str, last: Option<&Beat>) -> Result<Progress> {
        let progress = match last {
            Some(last) => {
                let last = Beat {
                    state: PlayerState::Stopped,
                    ..last.clone()
                };
                self.progress(session, &last).await
            }
            None => self.leave(session).await,
        };
        // Even when nothing could be written: a playback that is not followed ends too.
        lock(&self.sessions).remove(session);
        self.rest().await;
        // Time for the next episode to start. After that, nothing is received or given any more.
        self.tidy_soon(AFTER_LEAVING);
        self.tidy_soon(self.tuning.lease * 2);
        lock(&self.recent_plays).retain(|_, (_, playback)| playback.session_id != session);
        progress
    }

    /// The player says nothing more. Its last message may still be on its way, with its own number.
    async fn leave(&self, session: &str) -> Result<Progress> {
        let mut tx = self.db.writer().begin().await?;
        let viewing = followed(&mut tx, session).await?;
        let mut all = earlier_parts(&mut tx, session, &viewing).await?;
        all.join(&Parts::parse(&viewing.seen));
        sqlx::query("UPDATE viewings SET state = 'stopped' WHERE id = ?")
            .bind(session)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.watching_changed(&viewing.r#type, &viewing.title_id);
        Ok(standing(&viewing, &all))
    }

    /// The details of old playbacks are not needed any more, only their result.
    pub async fn clean_viewings(&self, now: i64) -> Result<()> {
        let old = now - DAY;
        let mut tx = self.db.writer().begin().await?;
        for query in [
            "DELETE FROM viewings WHERE rank = 0 AND started_at < ?",
            "UPDATE viewings SET base = seen, base_finished = finished,
                base_n = (SELECT max(n) FROM beats WHERE viewing_id = viewings.id)
             WHERE updated_at < ? AND id IN (SELECT viewing_id FROM beats)",
            "DELETE FROM beats
             WHERE viewing_id IN (SELECT id FROM viewings WHERE updated_at < ?)",
        ] {
            sqlx::query(query).bind(old).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// The last messages, in order.
async fn messages_of(db: &mut SqliteConnection, session: &str, count: u32) -> Result<Vec<Message>> {
    let mut messages: Vec<Message> = sqlx::query_as(
        "SELECT n, at_ms, position_ms, duration_ms, state, speed FROM beats
         WHERE viewing_id = ? ORDER BY n DESC LIMIT ?",
    )
    .bind(session)
    .bind(count)
    .fetch_all(db)
    .await?;
    messages.reverse();
    Ok(messages)
}

async fn followed(db: &mut SqliteConnection, session: &str) -> Result<Followed> {
    let viewing = sqlx::query_as(FOLLOWED).bind(session);
    let viewing: Option<Followed> = viewing.fetch_optional(db).await?;
    viewing.ok_or_else(|| Error::new(Code::SessionGone, "this playback is over"))
}

/// What other playbacks showed of this video since it was last finished: a movie seen in two
/// evenings is watched.
async fn earlier_parts(db: &mut SqliteConnection, id: &str, viewing: &Followed) -> Result<Parts> {
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT seen, finished FROM viewings
         WHERE profile_id = 1 AND type = ? AND title_id = ? AND video_id = ? AND id <> ?
         ORDER BY rank DESC",
    )
    .bind(&viewing.r#type)
    .bind(&viewing.title_id)
    .bind(&viewing.video_id)
    .bind(id)
    .fetch_all(db)
    .await?;
    let mut parts = Parts::default();
    for (seen, _) in rows.iter().take_while(|(_, finished)| !finished) {
        parts.join(&Parts::parse(seen));
    }
    Ok(parts)
}

/// `false` when this message was already there.
async fn save_beat(db: &mut SqliteConnection, id: &str, beat: &Beat) -> Result<bool> {
    // Some players go back to 0 at the end.
    let position_ms = match beat.state {
        PlayerState::Ended => beat.position_ms.max(beat.duration_ms),
        _ => beat.position_ms,
    };
    let done = sqlx::query(
        "INSERT OR IGNORE INTO beats (viewing_id, n, at_ms, position_ms, duration_ms, state, speed)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
         WHERE (SELECT count(*) FROM beats WHERE viewing_id = ?1) < ?8",
    )
    .bind(id)
    .bind(beat.n)
    .bind(beat.at_ms as i64)
    .bind(position_ms as i64)
    .bind(beat.duration_ms as i64)
    .bind(beat.state)
    .bind(beat.speed)
    .bind(MAX_BEATS)
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

fn standing(viewing: &Followed, seen: &Parts) -> Progress {
    Progress {
        position_ms: viewing.position_ms as u64,
        duration_ms: viewing.duration_ms as u64,
        watched_ms: seen.length(u64::MAX),
        finished: viewing.finished,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR_MS: u64 = 60 * 60 * 1000;

    fn parts(list: &[(u64, u64)]) -> Parts {
        let mut parts = Parts::default();
        parts.join(&Parts(list.to_vec()));
        parts
    }

    fn message(at_s: i64, position_s: i64, state: PlayerState) -> Message {
        Message {
            n: 0,
            at_ms: at_s * 1000,
            position_ms: position_s * 1000,
            duration_ms: 0,
            state,
            speed: 1.0,
        }
    }

    #[test]
    fn parts_are_joined_and_counted_once() {
        let all = parts(&[(50, 60), (0, 10), (10, 20), (15, 30), (55, 58)]);
        assert_eq!(all, Parts(vec![(0, 30), (50, 60)]));
        assert_eq!(all.length(u64::MAX), 40);
        assert_eq!(all.length(55), 35);
        assert_eq!(all.length(40), 30);
        assert_eq!(Parts::parse(&all.json().unwrap()), all);
        assert_eq!(Parts::parse("broken"), Parts::default());
    }

    #[test]
    fn only_what_plays_is_watched() {
        use PlayerState::{Paused, Playing};
        let seconds = |messages: &[Message]| parts(&played(messages)).length(u64::MAX) / 1000;
        let play = |list: &[(i64, i64)]| -> Vec<Message> {
            let beats = list.iter().map(|(at, pos)| message(*at, *pos, Playing));
            beats.collect()
        };
        assert_eq!(seconds(&play(&[(0, 0), (10, 10), (20, 20)])), 20);
        assert_eq!(
            seconds(&play(&[(0, 0), (10, 10), (10, 900), (20, 910)])),
            20
        );
        assert_eq!(seconds(&play(&[(0, 500), (10, 480)])), 0, "going back");
        assert_eq!(seconds(&play(&[(0, 0), (10, 10), (10, 0), (20, 10)])), 10);
        let mut paused = play(&[(0, 0), (10, 10), (600, 10), (610, 20)]);
        paused[1].state = Paused;
        assert_eq!(seconds(&paused), 20);
        let mut fast = play(&[(0, 0), (10, 20)]);
        assert_eq!(seconds(&fast), 0, "twice too far for the normal speed");
        fast[0].speed = 2.0;
        assert_eq!(seconds(&fast), 20);
    }

    #[test]
    fn finished_means_the_end_was_reached_by_watching() {
        let hour = HOUR_MS;
        let percent = |n: u64| hour / 100 * n;
        let done = |played: &[(u64, u64)]| is_finished(&Parts::default(), played, hour, None);
        assert!(done(&[(0, hour)]));
        assert!(done(&[(0, percent(90))]));
        assert!(!done(&[(0, percent(80))]));
        assert!(!done(&[(0, 60_000), (percent(95), hour)]), "jumped there");
        assert!(
            done(&[(0, percent(50)), (percent(65), hour)]),
            "skipped a part"
        );
        let end_first = [(percent(95), hour), (0, percent(75))];
        assert!(!done(&end_first), "still in the middle");
        assert!(done(&[
            end_first[0],
            end_first[1],
            (percent(75), percent(90))
        ]));
        // The credits decide when they are known, early or late.
        let with = |played, credits| {
            is_finished(
                &Parts::default(),
                &[(0, percent(played))],
                hour,
                Some(percent(credits)),
            )
        };
        assert!(with(80, 80));
        assert!(!with(92, 97));
        let clip = [(0, 100_000)];
        assert!(!is_finished(&Parts::default(), &clip, 100_000, None));
        assert!(!is_finished(&Parts::default(), &[(0, hour)], 0, None));
        // The beginning was seen another evening.
        let before = parts(&[(0, percent(50))]);
        assert!(is_finished(
            &before,
            &[(percent(50), percent(90))],
            hour,
            None
        ));
        assert!(!is_finished(
            &before,
            &[(percent(50), percent(80))],
            hour,
            None
        ));
    }

    #[test]
    fn resumes_a_little_before_except_at_the_start_and_in_the_credits() {
        let hour = HOUR_MS;
        assert_eq!(resume_ms(1_200_000, hour, None), Some(1_195_000));
        assert_eq!(
            resume_ms(1_200_000, 0, None),
            Some(1_195_000),
            "no duration"
        );
        assert_eq!(resume_ms(20_000, hour, None), None, "hardly started");
        assert_eq!(resume_ms(hour / 100 * 95, hour, None), None, "credits");
        assert_eq!(
            resume_ms(hour / 100 * 65, hour, Some(hour / 100 * 60)),
            None
        );
        let mistake = Some(hour / 100 * 40);
        assert!(resume_ms(hour / 2, hour, mistake).is_some());
        assert_eq!(resume_ms(60_000, 100_000, None), None, "clip");
    }
}
