// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/player/PlayerStillWatching.kt

//! What comes at the end of an episode: the parts to skip, the next one, and its source found before
//! anybody asks for it.

use serde::Serialize;
use sqlx::FromRow;
use tokio::time::Instant;
use utoipa::ToSchema;

use crate::catalog::content::Episode;
use crate::error::{Code, Error, Result};
use crate::playback::play::PlayRequest;
use crate::services::skip::{
    Chapter, Segment, SegmentKind, Video, content_end_ms, credits_start_ms, merge,
    next_shown_at_ms, parts_of_chapters,
};
use crate::user::settings::{
    AUTOPLAY, COUNTDOWN, NEXT_SHOWN, PREPARE, SKIP_CREDITS, SKIP_INTRO, SKIP_RECAP, STILL_WATCHING,
};
use crate::watching::continuity::{is_released, next_episode};
use crate::{Core, lock, now_ms};

/// Long enough for slow addons to answer before the credits.
const PREPARE_BEFORE_MS: u64 = 4 * 60 * 1000;
/// Closer than this to the end of a part, it was passed.
const PASSED_MS: u64 = 1000;

/// A part of the video being played, and what to do with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ToSkip {
    #[serde(flatten)]
    pub segment: Segment,
    pub skip: Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// Jump to its end as soon as it starts.
    Automatic,
    /// Offer a button.
    Button,
    /// Do nothing.
    Off,
}

/// The episode after the one being played.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Next {
    /// Absent after the last one, and for a movie.
    pub episode: Option<Episode>,
    /// From which position to offer it. Absent while the duration is unknown.
    pub show_at_ms: Option<u64>,
    /// It starts by itself once offered for this long. Absent: only when the user asks.
    pub countdown_ms: Option<u64>,
    /// Several episodes played without anybody touching anything: ask before going on.
    pub ask_still_watching: bool,
    /// Its source is already found.
    pub ready: bool,
}

#[derive(Debug, Clone, FromRow)]
struct Playing {
    r#type: String,
    title_id: String,
    video_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    duration_ms: i64,
    chain: u32,
}

fn ready_gate(request: &PlayRequest) -> String {
    let source = request.source_id.as_deref().unwrap_or_default();
    format!("ready:{}:{}:{source}", request.r#type, request.video_id)
}

impl Core {
    async fn playing(&self, session: &str) -> Result<Playing> {
        let playing = sqlx::query_as(
            "SELECT type, title_id, video_id, season, episode, duration_ms, chain
             FROM viewings WHERE id = ? AND by_hand = 0",
        );
        let playing: Option<Playing> = playing
            .bind(session)
            .fetch_optional(self.db.reader())
            .await?;
        playing.ok_or_else(|| Error::new(Code::SessionGone, "this playback is over"))
    }

    /// The player read the chapters of the file: they often say where the intro and the credits are.
    pub fn set_chapters(&self, session: &str, chapters: &[Chapter], duration_ms: u64) {
        let parts = parts_of_chapters(chapters, duration_ms);
        if let Ok(open) = self.session(session)
            && !parts.is_empty()
        {
            *lock(&open.chapters) = parts;
            self.find_credits(session);
        }
    }

    /// The chapters first, the services for what they do not say. For a movie, the services know
    /// better: they tell the scenes after the credits.
    async fn parts(&self, session: &str, playing: &Playing) -> Vec<Segment> {
        let known = self.segments(&playing.video()).await;
        let chapters = self.session(session);
        let chapters = chapters.map(|open| lock(&open.chapters).clone());
        match playing.r#type == "movie" && !known.is_empty() {
            true => known,
            false => merge(chapters.unwrap_or_default(), known),
        }
    }

    /// The parts that can be skipped in the video being played.
    pub async fn parts_to_skip(&self, session: &str) -> Result<Vec<ToSkip>> {
        let playing = self.playing(session).await?;
        let settings = self.settings().await?;
        let reached: Option<i64> =
            sqlx::query_scalar("SELECT max(position_ms) FROM beats WHERE viewing_id = ?")
                .bind(session)
                .fetch_one(self.db.reader())
                .await?;
        let reached = reached.unwrap_or(0) as u64;
        let segments = self.parts(session, &playing).await;
        let to_skip = segments.into_iter().map(|segment| {
            let setting = match segment.kind {
                SegmentKind::Recap => settings.word(SKIP_RECAP),
                SegmentKind::Intro => settings.word(SKIP_INTRO),
                SegmentKind::Credits => settings.word(SKIP_CREDITS),
                SegmentKind::AfterCredits => "off",
            };
            // Coming back to a part already passed is on purpose: it is not skipped again.
            let passed = reached + PASSED_MS >= segment.end_ms;
            let skip = match setting {
                "automatic" if !passed => Skip::Automatic,
                "off" => Skip::Off,
                _ => Skip::Button,
            };
            ToSkip { segment, skip }
        });
        Ok(to_skip.collect())
    }

    pub async fn next(&self, session: &str) -> Result<Next> {
        let playing = self.playing(session).await?;
        let settings = self.settings().await?;
        let Some(episode) = self.episode_after(&playing).await else {
            return Ok(Next {
                episode: None,
                show_at_ms: None,
                countdown_ms: None,
                ask_still_watching: false,
                ready: false,
            });
        };
        let segments = self.parts(session, &playing).await;
        let before_end = match settings.word(NEXT_SHOWN) {
            "one_minute" => 60_000,
            "two_minutes" => 120_000,
            _ => 0,
        };
        let in_a_row = u64::from(playing.chain) + 1;
        let ask_still_watching = settings
            .limit(STILL_WATCHING)
            .is_some_and(|limit| in_a_row >= limit);
        let key = (playing.r#type.clone(), episode.video_id.clone());
        Ok(Next {
            show_at_ms: next_shown_at_ms(&segments, playing.duration_ms as u64, before_end),
            countdown_ms: (settings.on(AUTOPLAY) && !ask_still_watching)
                .then(|| settings.number(COUNTDOWN) * 1000),
            ask_still_watching: ask_still_watching && settings.on(AUTOPLAY),
            ready: lock(&self.prepared).contains_key(&key),
            episode: Some(episode),
        })
    }

    async fn episode_after(&self, playing: &Playing) -> Option<Episode> {
        if playing.r#type == "movie" {
            return None;
        }
        let page = self.page(&playing.r#type, &playing.title_id).await?;
        let now = now_ms();
        if playing.season == Some(0) {
            // After a special, the next special: the series itself goes on where it was.
            let specials = page.episodes.iter().filter(|e| e.season == Some(0));
            let after = specials.filter(|e| e.episode > playing.episode && is_released(e, now));
            return after.min_by_key(|e| e.episode).cloned();
        }
        let (id, season, episode) = (&playing.video_id, playing.season, playing.episode);
        next_episode(&page.episodes, id, season, episode, now, false).cloned()
    }

    /// Learns where the credits start, without making the playback wait.
    pub(crate) fn find_credits(&self, session: &str) {
        let (core, session) = (self.clone(), session.to_owned());
        tokio::spawn(async move {
            let Ok(playing) = core.playing(&session).await else {
                return;
            };
            let segments = core.parts(&session, &playing).await;
            if let Some(start) = credits_start_ms(&segments) {
                let saved = sqlx::query("UPDATE viewings SET credits_ms = ? WHERE id = ?")
                    .bind(start as i64)
                    .bind(&session)
                    .execute(core.db.writer());
                if let Err(error) = saved.await {
                    tracing::warn!(%error, "credits not kept");
                }
                core.did(&playing.r#type, &playing.title_id);
            }
        });
    }

    /// Near the end, looks for the source of the next episode: it then starts without waiting.
    pub(crate) fn prepare_next(
        &self,
        session: &str,
        position_ms: u64,
        duration_ms: u64,
        credits_ms: Option<u64>,
    ) {
        let end = content_end_ms(credits_ms, duration_ms);
        if duration_ms == 0 || position_ms + PREPARE_BEFORE_MS < end {
            return;
        }
        // Once for each playback.
        let Some(open) = lock(&self.sessions).get(session).cloned() else {
            return;
        };
        if open
            .next_asked
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let (core, session) = (self.clone(), session.to_owned());
        tokio::spawn(async move {
            if let Err(error) = core.prepare_after(&session, &open.request).await {
                tracing::info!(code = ?error.code, "next episode not prepared");
            }
        });
    }

    async fn prepare_after(&self, session: &str, current: &PlayRequest) -> Result<()> {
        if !self.settings().await?.on(PREPARE) {
            return Ok(());
        }
        let playing = self.playing(session).await?;
        let Some(episode) = self.episode_after(&playing).await else {
            return Ok(());
        };
        let request = PlayRequest {
            r#type: playing.r#type.clone(),
            video_id: episode.video_id.clone(),
            title_id: Some(playing.title_id),
            source_id: None,
            exclude: Vec::new(),
            device: current.device.clone(),
            relay: current.relay,
            autoplay: true,
        };
        self.find_ahead(&request).await
    }

    /// The user looks at the page of this video: finds what `play` would choose and opens it, so
    /// that it starts at once.
    pub async fn get_ready(&self, request: &PlayRequest) -> Result<()> {
        if !self.settings().await?.on(PREPARE) {
            return Ok(());
        }
        let gate = self.gates.get(&ready_gate(request));
        // Already on its way.
        let Ok(_turn) = gate.try_lock() else {
            return Ok(());
        };
        self.find_ahead(request).await
    }

    async fn find_ahead(&self, request: &PlayRequest) -> Result<()> {
        let found = self.find(request).await?;
        let mut prepared = lock(&self.prepared);
        prepared.retain(|_, (at, _)| at.elapsed() < crate::playback::play::PREPARED_KEPT);
        prepared.insert(
            (request.r#type.clone(), request.video_id.clone()),
            (Instant::now(), found.candidate),
        );
        Ok(())
    }

    /// Joins the search begun by `get_ready` instead of doing the same work beside it.
    pub(crate) async fn until_ready(&self, request: &PlayRequest) {
        if request.source_id.is_none() && request.exclude.is_empty() {
            let gate = self.gates.get(&ready_gate(request));
            let _turn = gate.lock().await;
        }
    }
}

impl Playing {
    fn video(&self) -> Video<'_> {
        Video {
            kind: &self.r#type,
            title_id: &self.title_id,
            video_id: &self.video_id,
            season: self.season,
            episode: self.episode,
        }
    }
}
