//! The play button: picks the best source, checks that it answers, tries the next one if not.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use percent_encoding::percent_decode_str;
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RANGE,
};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep_until, timeout_at};
use url::Url;
use utoipa::ToSchema;

use crate::error::{Attempt, Code, Error, Result};
use crate::network::client::{Call, headers_for, host_of, is_public};
use crate::playback::people::{Place, Shared, hash_of};
use crate::playback::rank::{Device, Preferences, Previous, Reason, Wish, rank, refusal};
use crate::playback::rank::{could_be_better, is_worse, still_fits};
use crate::playback::relay::Window;
use crate::playback::sources::{Candidate, Source, Target};
use crate::playback::timing::Timing;
use crate::services::debrid::Torrent;
use crate::services::debrid::select::Want;
use crate::services::skip::Segment;
use crate::storage::cache::HOUR;
use crate::user::settings::{
    ANIME_AUDIO, AUDIO, GIVE_UP, ORIGINAL, REMEMBER, RESUME, SAME_VERSION, SUBTITLE_LANGUAGES,
    SUBTITLES, Settings, TRIES,
};
use crate::watching::lists::numbers_of;
use crate::{Core, lock, now_ms, random_id};

/// Once something can be played, the slower addons have this long to offer better.
const SETTLE: Duration = Duration::from_millis(2500);
/// The same request again so soon is a double click.
const DOUBLE_CLICK: Duration = Duration::from_secs(5);
/// A link checked so recently is given again without a new check.
const CHECKED: Duration = Duration::from_secs(60);
/// Debrid links live longer (3 hours at TorBox), but Nuvio renews them after 15 minutes too.
const LINK_KEPT: Duration = Duration::from_secs(15 * 60);
/// The source played last time has this long to work again, before all of them are compared.
const REMEMBERED_TRY: Duration = Duration::from_secs(4);
/// The source found for the next episode is used if it is asked within this time.
pub(crate) const PREPARED_KEPT: Duration = Duration::from_secs(60 * 60);
const MAX_SESSIONS: usize = 50;
/// Finding who shares a torrent can take longer than opening an address...
const PEOPLE_WAIT: Duration = Duration::from_secs(30);
/// ... and nobody can tell how long: the next one is tried at the same time, the first ready wins.
/// Unless it is a worse one, which leaves the others their whole time.
const PEOPLE_AHEAD: Duration = Duration::from_secs(3);
/// For the page of the title to tell which episode this is.
const PAGE_WAIT: Duration = Duration::from_secs(3);
const PROBE_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlayRequest {
    pub r#type: String,
    pub video_id: String,
    /// Id of the movie or of the series. Useful when `video_id` does not start with it.
    pub title_id: Option<String>,
    /// Plays exactly this source, and no other if it fails.
    pub source_id: Option<String>,
    /// Sources that the player could not read: the next best one is chosen.
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub device: Device,
    /// Always go through the backend, which then renews a dead link by itself.
    #[serde(default)]
    pub relay: bool,
    /// Started by itself after the previous episode, not by the user.
    #[serde(default)]
    pub autoplay: bool,
}

impl PlayRequest {
    /// A plain press on the button.
    pub fn new(kind: &str, video_id: &str) -> Self {
        Self {
            r#type: kind.to_owned(),
            video_id: video_id.to_owned(),
            title_id: None,
            source_id: None,
            exclude: Vec::new(),
            device: Device::default(),
            relay: false,
            autoplay: false,
        }
    }

    pub(crate) fn title_id(&self) -> String {
        if let Some(id) = &self.title_id {
            return id.clone();
        }
        let parts: Vec<&str> = self.video_id.split(':').collect();
        match parts.as_slice() {
            [id, ..] if id.starts_with("tt") => (*id).to_owned(),
            _ if self.r#type == "movie" => self.video_id.clone(),
            [service, id, _, _] | [service, id, _] => format!("{service}:{id}"),
            _ => self.video_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Playback {
    pub session_id: String,
    /// To give to the player. Resolve it against the address of this API: it is relative when the
    /// video goes through the backend.
    pub url: String,
    pub relayed: bool,
    pub format: Format,
    pub size_bytes: Option<u64>,
    pub source: Source,
    /// Why this source.
    pub reasons: Vec<Reason>,
    /// Better placed sources that did not work.
    pub failed: Vec<Attempt>,
    /// Where the user left this video. Absent to start from the beginning.
    pub resume: Option<Resume>,
    /// Sound and subtitles to start with: the ones chosen before for this title, else the ones of
    /// the settings.
    pub tracks: Tracks,
    /// Languages of the sound to look for in the video, best first: the one chosen before, those of
    /// the settings, then the one the title was made in. A video often starts with another voice.
    pub voices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Resume {
    pub position_ms: u64,
    /// The user wants to be asked first.
    pub ask: bool,
}

/// Sound and subtitles, kept for the whole series once the user chose them in the player.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Tracks {
    /// Language of the sound: `en`, `fr-CA`... Absent: the one the video starts with.
    pub audio: Option<String>,
    /// Language of the subtitles, `off`, or `foreign_parts` for the parts in another language only.
    pub subtitles: Option<String>,
    pub audio_delay_ms: Option<i32>,
    pub subtitles_delay_ms: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// One video file.
    File,
    /// An HLS playlist.
    Hls,
}

/// A video address that answered.
#[derive(Debug, Clone)]
pub struct Link {
    /// After redirects.
    pub url: Url,
    pub given_by: Url,
    pub headers: HeaderMap,
    pub size: Option<u64>,
    /// Any part can be asked with `Range`.
    pub seekable: bool,
    pub content_type: Option<String>,
    pub format: Format,
    pub checked: Instant,
    pub(crate) opened: Instant,
    /// Set when the video comes from the people who share it: `url` is then only a name.
    pub(crate) shared: Option<Shared>,
}

/// A video being watched.
#[derive(Debug)]
pub struct Session {
    pub id: String,
    pub request: PlayRequest,
    pub candidate: Candidate,
    pub want: Want,
    pub link: tokio::sync::Mutex<Link>,
    /// The last part served by the relay.
    pub window: Mutex<Window>,
    pub used: Mutex<Instant>,
    /// What the player said last, for a video that comes from people.
    pub place: Mutex<Option<Place>>,
    /// The next episode was already looked for.
    pub next_asked: AtomicBool,
    /// Parts to skip that the chapters of this file give.
    pub(crate) chapters: Mutex<Vec<Segment>>,
    /// When the lines of the subtitles inside this file start. Empty when it has none.
    pub(crate) lines: tokio::sync::OnceCell<Vec<i64>>,
    /// What was done to the last subtitles of an addon.
    pub(crate) timing: Mutex<Option<Timing>>,
}

/// A source that answers.
pub(crate) struct Found {
    pub candidate: Candidate,
    want: Want,
    link: Link,
    reasons: Vec<Reason>,
    failed: Vec<Attempt>,
    /// The torrents tried with it.
    rivals: Vec<String>,
}

impl Core {
    pub async fn play(&self, request: &PlayRequest) -> Result<Playback> {
        let key = serde_json::to_string(request)?;
        let gate = self.gates.get(&key);
        let _turn = gate.lock().await;
        {
            let mut recent = lock(&self.recent_plays);
            recent.retain(|_, (at, _)| at.elapsed() < DOUBLE_CLICK);
            if let Some((_, playback)) = recent.get(&key) {
                return Ok(playback.clone());
            }
        }
        self.until_ready(request).await;
        let found = self.find(request).await?;
        let playback = self.start(request, found).await?;
        lock(&self.recent_plays).insert(key, (Instant::now(), playback.clone()));
        Ok(playback)
    }

    pub(crate) fn session(&self, id: &str) -> Result<Arc<Session>> {
        let session = lock(&self.sessions).get(id).cloned();
        session.ok_or_else(|| Error::new(Code::SessionGone, "this playback is over"))
    }

    /// The best source that answers.
    pub(crate) async fn find(&self, request: &PlayRequest) -> Result<Found> {
        let settings = self.settings().await?;
        let begun = Instant::now();
        let deadline = begun + Duration::from_secs(settings.number(GIVE_UP));
        let found = match self.find_among(request, &settings, deadline).await {
            // The addons gave these addresses some time ago, and they may only be too old: their
            // answers of now are worth a second round.
            Err(error)
                if error.code == Code::AllSourcesFailed
                    && request.source_id.is_none()
                    && Instant::now() < deadline
                    && self.forget_hunt(request, begun) =>
            {
                self.find_among(request, &settings, deadline).await
            }
            found => found,
        }?;
        self.leave_the_others(found.link.shared.as_ref(), &found.rivals);
        Ok(found)
    }

    async fn find_among(
        &self,
        request: &PlayRequest,
        settings: &Settings,
        deadline: Instant,
    ) -> Result<Found> {
        let hunt = self.hunt(&request.r#type, &request.video_id).await?;
        let (wish, last) = self.wish(request, settings).await?;
        let (last, lesser) = match wish.last_source {
            Some(_) => (last, None),
            None => (None, last),
        };
        let mut candidates: Vec<Candidate> = lesser.into_iter().collect();
        let mut arrived = 0;
        let mut silent: Vec<Attempt> = Vec::new();
        let mut failed: Vec<Attempt> = Vec::new();
        let mut tried: HashSet<String> = request.exclude.iter().cloned().collect();
        let mut settled = None;

        // What worked last time, or was found while the previous episode ended, most often still
        // works: no need to wait for the addons.
        let known = match last {
            Some(last) => Some((last, Reason::SameAsLastTime)),
            // The settings may have changed since it was found.
            None => self
                .prepared_for(request)
                .filter(|c| still_fits(&c.source, &wish, false))
                .map(|c| (c, Reason::Prepared)),
        };
        if let Some((candidate, reason)) = known.filter(|(c, _)| may_replay(c, request, &wish)) {
            let want = want(&candidate, &wish);
            let opening = self.open_apart(&candidate, &want);
            match timeout_at(Instant::now() + REMEMBERED_TRY, opening).await {
                Ok(Ok(link)) => {
                    return Ok(Found {
                        candidate,
                        want,
                        link,
                        reasons: vec![reason],
                        failed,
                        rivals: Vec::new(),
                    });
                }
                Ok(Err(error)) => {
                    tracing::info!(code = ?error.code, "the source already known failed");
                    tried.insert(candidate.source.id.clone());
                    failed.push(Attempt {
                        addon_name: candidate.source.addon_name,
                        source_id: Some(candidate.source.id),
                        code: error.code,
                    });
                }
                // Slow, but perhaps still the best one.
                Err(_) => {}
            }
        }

        // A source chosen by the user is the only one to try: it gets all the time.
        let max_tries = match request.source_id {
            Some(_) => 1,
            None => settings.number(TRIES) as usize,
        };
        let latest = deadline + PEOPLE_WAIT;
        let mut deadline = deadline;
        let mut tries: Vec<Try> = Vec::new();
        let mut running = FuturesUnordered::new();
        let mut all_heard = false;
        // The source just tried has this long before the next one is tried too.
        let mut next_try = Instant::now();
        loop {
            let more = tries.len() < max_tries;
            let best = best(&candidates, &wish, request, &tried).filter(|_| more);
            // The one the user chose is there: no other answer matters.
            let chosen = request.source_id.as_ref();
            let chosen = chosen.is_some_and(|id| candidates.iter().any(|c| c.source.id == *id));
            if best.is_none() && running.is_empty() && (all_heard || !more || chosen) {
                break;
            }
            let turn = best.as_ref().map_or(next_try, |(n, _)| {
                let better = tries.iter().filter(|before| {
                    before.error.is_none() && is_worse(&candidates[*n], &before.candidate, &wish)
                });
                better.map(|before| before.until).fold(next_try, Ord::max)
            });
            // Listen to the addons while there is nothing to play, or something better may come.
            let start_at = match best {
                None => deadline,
                Some(_) if all_heard || chosen => turn,
                Some(_) => turn.max(*settled.get_or_insert(hunt.started + SETTLE)),
            };
            tokio::select! {
                biased;
                Some(done) = running.next() => {
                    let (n, opened): (usize, Result<Link>) = done;
                    let error: Error = match opened {
                        Ok(link) => {
                            let rivals = tries.iter().filter_map(|t| hash_of(&t.candidate));
                            let rivals = rivals.map(str::to_owned).collect();
                            let better = tries.drain(..n).map(Try::failed);
                            failed.extend(better.collect::<Vec<_>>());
                            let Try { candidate, want, reasons, .. } = tries.swap_remove(0);
                            return Ok(Found { candidate, want, link, reasons, failed, rivals });
                        }
                        Err(error) => error,
                    };
                    let addon = &tries[n].candidate.source.addon_name;
                    tracing::info!(code = ?error.code, addon, "source failed");
                    tries[n].error = Some(error.code);
                    next_try = Instant::now();
                    // The account is the problem: every torrent would fail the same way.
                    if matches!(
                        error.code,
                        Code::AccountKeyInvalid
                            | Code::AccountPlanInsufficient
                            | Code::AccountLimitReached
                    ) {
                        let torrents = candidates
                            .iter()
                            .filter(|c| matches!(c.target, Target::Torrent { .. }));
                        tried.extend(torrents.map(|c| c.source.id.clone()));
                    }
                }
                answer = hunt.answer(arrived), if more && !all_heard => match answer {
                    None => all_heard = true,
                    Some(answer) => {
                        arrived += 1;
                        match answer.result {
                            Ok(found) => candidates.extend(found),
                            Err(error) => silent.push(Attempt {
                                addon_name: answer.addon_name,
                                source_id: None,
                                code: error.code,
                            }),
                        }
                    }
                },
                () = sleep_until(start_at.min(deadline)) => {
                    let now = Instant::now();
                    let Some((n, reasons)) = best.filter(|_| now < deadline) else {
                        break;
                    };
                    let candidate = candidates[n].clone();
                    let want = want(&candidate, &wish);
                    let shared = wish.torrent_room.is_some()
                        && matches!(candidate.target, Target::Torrent { .. });
                    if shared {
                        deadline = deadline.max((now + PEOPLE_WAIT).min(latest));
                    }
                    // A slow try leaves time for the next ones.
                    let left = u32::try_from(max_tries - tries.len()).unwrap_or(1);
                    let share = (deadline - now) / left;
                    next_try = now + if shared { share.min(PEOPLE_AHEAD) } else { share };
                    tried.insert(candidate.source.id.clone());
                    running.push({
                        let (n, core) = (tries.len(), self.clone());
                        let (candidate, want) = (candidate.clone(), want.clone());
                        async move { (n, core.open_apart(&candidate, &want).await) }
                    });
                    let until = now + share;
                    tries.push(Try { candidate, want, reasons, until, error: None });
                }
            }
        }
        failed.extend(tries.into_iter().map(Try::failed));
        Err(explain(&candidates, &wish, request, failed, silent))
    }

    /// Opens on its own task: when it is too slow for us, it still ends properly, and either its link
    /// serves next time or its torrent leaves the account.
    async fn open_apart(&self, candidate: &Candidate, want: &Want) -> Result<Link> {
        let opening = tokio::spawn({
            let (core, candidate, want) = (self.clone(), candidate.clone(), want.clone());
            async move { core.open_source(&candidate, &want).await }
        });
        opening
            .await
            .unwrap_or_else(|_| Err(Error::new(Code::Internal, "opening the source crashed")))
    }

    /// What to look for, and the source played last time for this same video.
    pub(crate) async fn wish(
        &self,
        request: &PlayRequest,
        settings: &Settings,
    ) -> Result<(Wish, Option<Candidate>)> {
        let (season, episode) = self.numbers(request).await;
        let title_id = request.title_id();
        let anime = self.is_anime(request, &title_id).await?;
        let mut preferences = Preferences::of(settings, episode.is_some(), anime);
        let tracks = self.tracks(&request.r#type, &title_id).await?;
        if let Some(language) = tracks.and_then(|tracks| tracks.audio) {
            preferences.audio.retain(|known| *known != language);
            preferences.audio.insert(0, language);
        }
        let played = self.played_sources(&request.r#type, &title_id).await?;
        let same = |line: &&Played| line.video_id == request.video_id;
        let kept_since = now_ms() - settings.number(REMEMBER) as i64 * HOUR;
        let last = played.iter().find(same);
        let last = last.filter(|line| line.updated_at > kept_since).cloned();
        let previous = played.iter().find(|line| !same(line));
        let previous = previous.filter(|_| settings.on(SAME_VERSION));
        let mut wish = Wish {
            season,
            episode,
            device: request.device.clone(),
            preferences,
            previous: previous.map(|line| Previous {
                picked: line.picked,
                ..Previous::from(&line.candidate)
            }),
            last_source: None,
            torrent_room: self.reads_torrents().await?.then(|| self.room_to_make()),
        };
        // On another screen, or with other settings, the choice of last time may be a bad one.
        let last = last.filter(|line| still_fits(&line.candidate.source, &wish, line.picked));
        // One that the user did not pick does not keep them from a better picture either: it is only
        // one among the others.
        let lesser = |line: &Played| !line.picked && could_be_better(&line.candidate.source, &wish);
        let again = last.as_ref().filter(|line| !lesser(line));
        let last_source = again.map(|line| line.candidate.source.id.clone());
        if previous.is_some_and(lesser) {
            wish.previous = None;
        }
        wish.last_source = last_source;
        Ok((wish, last.map(|line| line.candidate)))
    }

    /// The links already opened are too old to be trusted.
    pub fn forget_links(&self) {
        lock(&self.links).clear();
    }

    fn prepared_for(&self, request: &PlayRequest) -> Option<Candidate> {
        let key = (request.r#type.clone(), request.video_id.clone());
        let (at, candidate) = lock(&self.prepared).remove(&key)?;
        (at.elapsed() < PREPARED_KEPT).then_some(candidate)
    }

    pub(crate) async fn is_anime(&self, request: &PlayRequest, title_id: &str) -> Result<bool> {
        let service = title_id.split(':').next().unwrap_or_default();
        if request.r#type == "anime" || matches!(service, "kitsu" | "mal" | "anilist" | "anidb") {
            return Ok(true);
        }
        if self.is_listed_anime(title_id).await {
            return Ok(true);
        }
        let title = self.known_title(&request.r#type, title_id).await?;
        Ok(title.is_some_and(|title| title.genres.iter().any(|genre| genre == "Anime")))
    }

    /// The last sources played for this title, last first. Without the ones of an addon or an
    /// account that is gone.
    async fn played_sources(&self, kind: &str, title_id: &str) -> Result<Vec<Played>> {
        let rows: Vec<(String, String, i64, Vec<u8>, bool)> = sqlx::query_as(
            "SELECT id, video_id, updated_at, source_sealed, picked FROM viewings
             WHERE profile_id = 1 AND type = ? AND title_id = ? AND rank > 0
                AND source_sealed IS NOT NULL
             ORDER BY rank DESC LIMIT 10",
        )
        .bind(kind)
        .bind(title_id)
        .fetch_all(self.db.reader())
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let addons = self.installed().await?;
        let plays = self.debrid().await?.is_some() || self.plays_from_people().await?;
        let usable = |candidate: &Candidate| {
            let torrent = matches!(candidate.target, Target::Torrent { .. });
            let addon = addons.iter().find(|a| a.id == candidate.source.addon_id);
            // The link of an addon holds its options: changed, its old sources may be wrong.
            let same =
                addon.is_some_and(|a| a.enabled && a.link.as_ref() == Some(&candidate.given_by));
            same && (plays || !torrent)
        };
        let played = rows
            .into_iter()
            .filter_map(|(id, video_id, updated_at, sealed, picked)| {
                let candidate = self.vault.unseal_json(&source_context(&id), &sealed).ok()?;
                Some(Played {
                    video_id,
                    updated_at,
                    picked,
                    candidate,
                })
            });
        Ok(played.filter(|line| usable(&line.candidate)).collect())
    }

    /// Season and episode, as release names count them.
    async fn numbers(&self, request: &PlayRequest) -> (Option<u32>, Option<u32>) {
        let parts: Vec<&str> = request.video_id.split(':').collect();
        if parts.len() < 2 || request.r#type == "movie" {
            return (None, None);
        }
        if let [id, season, episode] = parts.as_slice()
            && id.starts_with("tt")
            && let (Ok(season), Ok(episode)) = (season.parse(), episode.parse())
        {
            return (Some(season), Some(episode));
        }
        // Other numberings (kitsu:123:4): the season they give is rarely the one of file names.
        let title = request.title_id();
        let page = tokio::time::timeout(PAGE_WAIT, self.meta(&request.r#type, &title)).await;
        let listed = page.ok().and_then(Result::ok).and_then(|meta| {
            let episode = meta
                .episodes
                .iter()
                .find(|e| e.video_id == request.video_id)?;
            episode.episode
        });
        // Without the page, the last part of the id is the number of the episode. A service that
        // also gives the season (tmdb:7:1:2) counts as the file names do.
        let (season, episode) = numbers_of(&request.video_id);
        (season, listed.or(episode))
    }

    /// Gives an address that answers, or says why there is none.
    pub(crate) async fn open_source(&self, candidate: &Candidate, want: &Want) -> Result<Link> {
        // The torrent engine knows by itself what is already open.
        if matches!(candidate.target, Target::Torrent { .. }) && self.reads_torrents().await? {
            return self.reopen_source(candidate, want).await;
        }
        let key = format!(
            "{}|{:?}|{:?}",
            candidate.source.id, want.season, want.episode
        );
        let known = lock(&self.links).get(&key).cloned();
        if let Some(link) = known {
            if link.checked.elapsed() < CHECKED {
                return Ok(link);
            }
            if link.opened.elapsed() < LINK_KEPT {
                let opened = link.opened;
                let checked = self.probe(link.url, link.headers, link.given_by).await;
                if let Ok(mut link) = checked {
                    link.opened = opened;
                    lock(&self.links).insert(key, link.clone());
                    return Ok(link);
                }
            }
            lock(&self.links).remove(&key);
        }
        let link = self.reopen_source(candidate, want).await?;
        let mut links = lock(&self.links);
        links.retain(|_, link| link.opened.elapsed() < LINK_KEPT);
        links.insert(key, link.clone());
        Ok(link)
    }

    /// Same, without trusting a link already known.
    pub(crate) async fn reopen_source(&self, candidate: &Candidate, want: &Want) -> Result<Link> {
        match &candidate.target {
            Target::Link { url, headers } => {
                let mut map = HeaderMap::new();
                for (name, value) in headers {
                    let name = HeaderName::try_from(name.as_str());
                    let value = HeaderValue::try_from(value.as_str());
                    if let (Ok(name), Ok(value)) = (name, value)
                        && name != RANGE
                    {
                        map.insert(name, value);
                    }
                }
                self.probe(url.clone(), map, candidate.given_by.clone())
                    .await
            }
            Target::Torrent { hash, trackers, .. } => {
                let torrent = Torrent {
                    hash: hash.clone(),
                    trackers: trackers.clone(),
                };
                if self.reads_torrents().await? {
                    return self.open_shared(&torrent, want).await;
                }
                let unlocked = self.unlock(&torrent, want).await?;
                let given_by = self.tuning.address(unlocked.provider).clone();
                let url = unlocked.url.clone();
                let link = self.probe(url, HeaderMap::new(), given_by).await;
                if link.is_err() {
                    self.give_up(&unlocked).await;
                }
                link
            }
            Target::Nothing => Err(Error::new(Code::SourceUnsupported, "nothing to open")),
        }
    }

    /// Torrents are read from the people who share them: no debrid service does it better.
    async fn reads_torrents(&self) -> Result<bool> {
        Ok(self.debrid().await?.is_none() && self.plays_from_people().await?)
    }

    /// Reads the first bytes: a link is good when a video really comes out of it.
    async fn probe(&self, url: Url, headers: HeaderMap, given_by: Url) -> Result<Link> {
        let host = host_of(&url);
        let dead = |why: &str| Error::new(Code::LinkDead, format!("{host}: {why}"));
        let mut call = Call::get(url);
        call.given_by = Some(given_by.clone());
        call.headers = headers;
        let range = format!("bytes=0-{}", PROBE_BYTES - 1);
        call.headers.insert(
            RANGE,
            HeaderValue::try_from(range).map_err(|_| dead("range"))?,
        );
        let mut response = self.net.open(call.clone()).await?;
        let mut headers = headers_for(response.url(), &call);
        headers.remove(RANGE);
        let status = response.status();
        if status.is_server_error() || status.as_u16() == 429 {
            return Err(Error::new(
                Code::UpstreamError,
                format!("{host} answered {}", status.as_u16()),
            ));
        }
        if !status.is_success() {
            return Err(dead(&format!("answered {}", status.as_u16())));
        }
        let text = |name: HeaderName| {
            let value = response.headers().get(name)?.to_str().ok()?;
            Some(value.to_owned())
        };
        let partial = status.as_u16() == 206;
        let size: Option<u64> = if partial {
            text(CONTENT_RANGE).and_then(|range| range.rsplit('/').next()?.parse().ok())
        } else {
            text(CONTENT_LENGTH).and_then(|length| length.parse().ok())
        };
        let content_type = text(CONTENT_TYPE).map(|t| t.to_lowercase());
        let url = response.url().clone();
        let mut start = Vec::new();
        while start.len() < 16 {
            match response.chunk().await {
                Ok(Some(chunk)) => start.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(_) => return Err(dead("the video stopped at once")),
            }
        }
        let hls = start.starts_with(b"#EXTM3U");
        let page = content_type.as_deref().is_some_and(|t| {
            t.starts_with("text/html")
                || t.starts_with("application/json")
                || t.starts_with("image/")
        });
        if start.is_empty() || (page && !hls) {
            return Err(dead("not a video"));
        }
        // Debrid services and addons serve short clips such as "downloading" or "wrong key".
        if !hls && size.is_some_and(|size| size < self.tuning.min_video) {
            return Err(dead("too short to be the real video"));
        }
        let now = Instant::now();
        Ok(Link {
            url,
            given_by,
            headers,
            size,
            seekable: partial && size.is_some(),
            content_type,
            format: if hls { Format::Hls } else { Format::File },
            checked: now,
            opened: now,
            shared: None,
        })
    }

    async fn start(&self, request: &PlayRequest, found: Found) -> Result<Playback> {
        let Found {
            candidate,
            want,
            link,
            reasons,
            failed,
            ..
        } = found;
        let id = random_id();
        let relayed = request.relay || must_relay(&candidate, &link);
        if link.shared.is_some() {
            self.pace(None).await;
        }
        let url = if relayed {
            self.media_path(&id, None)?
        } else {
            link.url.to_string()
        };
        // A disk that is full does not stop a movie: it is only not followed.
        let saved = self.save_start(&id, request, &candidate, &want).await;
        if let Err(error) = &saved {
            tracing::warn!(%error, "this playback will not be followed");
        }
        let (resume, tracks) = saved.unwrap_or_default();
        let voices = self.voices(request, tracks.audio.clone()).await;
        let playback = Playback {
            session_id: id.clone(),
            url,
            relayed,
            format: link.format,
            size_bytes: link.size,
            source: candidate.source.clone(),
            reasons,
            failed,
            resume,
            tracks,
            voices: voices.unwrap_or_default(),
        };
        let session = Session {
            id: id.clone(),
            request: request.clone(),
            candidate,
            want,
            link: tokio::sync::Mutex::new(link),
            window: Mutex::default(),
            used: Mutex::new(Instant::now()),
            place: Mutex::default(),
            next_asked: AtomicBool::new(false),
            chapters: Mutex::default(),
            lines: tokio::sync::OnceCell::new(),
            timing: Mutex::default(),
        };
        let mut sessions = lock(&self.sessions);
        if sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = sessions
                .values()
                .min_by_key(|s| *lock(&s.used))
                .map(|s| s.id.clone())
        {
            sessions.remove(&oldest);
        }
        sessions.insert(id, Arc::new(session));
        Ok(playback)
    }

    /// Opens the line of the history that the news of the player will fill.
    async fn save_start(
        &self,
        id: &str,
        request: &PlayRequest,
        candidate: &Candidate,
        want: &Want,
    ) -> Result<(Option<Resume>, Tracks)> {
        let (kind, title_id) = (&request.r#type, request.title_id());
        let page = self.numbers_shown(request, &title_id).await;
        let (season, episode) = page.unwrap_or((want.season, want.episode));
        let now = now_ms();
        let sealed = self.vault.seal_json(&source_context(id), candidate)?;
        sqlx::query(
            "INSERT INTO viewings (id, type, title_id, video_id, season, episode, started_at,
                updated_at, chain, source_sealed, picked)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, iif(?8, 1 + coalesce(
                (SELECT chain FROM viewings WHERE profile_id = 1 ORDER BY rank DESC LIMIT 1), 0), 0),
                ?9, ?10)",
        )
        .bind(id)
        .bind(kind)
        .bind(&title_id)
        .bind(&request.video_id)
        .bind(season)
        .bind(episode)
        .bind(now)
        .bind(request.autoplay)
        .bind(sealed)
        .bind(request.source_id.is_some())
        .execute(self.db.writer())
        .await?;
        self.remember_title(kind, &title_id);
        self.find_credits(id);
        let settings = self.settings().await?;
        let doing = self.doing(kind, &title_id).await?;
        let video = doing.videos.iter().find(|v| v.video_id == request.video_id);
        let resume = video.and_then(|v| v.resume_ms).map(|position_ms| Resume {
            position_ms,
            ask: settings.word(RESUME) == "ask",
        });
        let mut tracks = self.tracks(kind, &title_id).await?.unwrap_or_default();
        if tracks.subtitles.is_none() {
            tracks.subtitles = match settings.word(SUBTITLES) {
                "always" => settings.list(SUBTITLE_LANGUAGES).into_iter().next(),
                other => Some(other.to_owned()),
            };
        }
        Ok((resume.filter(|_| settings.word(RESUME) != "never"), tracks))
    }

    /// Season and episode as the page of the title shows them, which file names may not follow.
    async fn numbers_shown(
        &self,
        request: &PlayRequest,
        title_id: &str,
    ) -> Option<(Option<u32>, Option<u32>)> {
        if request.r#type == "movie" || request.video_id == title_id {
            return Some((None, None));
        }
        if request.video_id.starts_with("tt") {
            return None;
        }
        let page = self.page(&request.r#type, title_id).await?;
        let shown = page
            .episodes
            .iter()
            .find(|e| e.video_id == request.video_id)?;
        Some((shown.season, shown.episode))
    }

    async fn voices(&self, request: &PlayRequest, chosen: Option<String>) -> Result<Vec<String>> {
        let anime = self.is_anime(request, &request.title_id()).await?;
        let wanted = self.settings().await?;
        let wanted = wanted.list(if anime { ANIME_AUDIO } else { AUDIO });
        let original = self.original_language(request).await;
        let named = |language: String| match language.as_str() {
            ORIGINAL => original.clone(),
            _ => Some(language),
        };
        let mut voices: Vec<String> = Vec::new();
        for language in chosen.into_iter().chain(wanted).filter_map(named) {
            if !voices.contains(&language) {
                voices.push(language);
            }
        }
        // Better than a voice nobody asked for.
        voices.extend(original.filter(|language| !voices.contains(language)));
        Ok(voices)
    }

    /// Sound and subtitles chosen for this title.
    pub(crate) async fn tracks(&self, kind: &str, title_id: &str) -> Result<Option<Tracks>> {
        let tracks: Option<Option<String>> = sqlx::query_scalar(
            "SELECT tracks FROM decisions WHERE profile_id = 1 AND type = ? AND title_id = ?",
        )
        .bind(kind)
        .bind(title_id)
        .fetch_optional(self.db.reader())
        .await?;
        Ok(tracks
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// Keeps what the user chose in the player for all the episodes of this title.
    pub async fn set_tracks(&self, session: &str, tracks: &Tracks) -> Result<()> {
        let language = |text: &Option<String>| text.as_ref().is_none_or(|t| t.len() <= 35);
        let delay = |ms: Option<i32>| ms.is_none_or(|ms| ms.abs() <= 10 * 60 * 1000);
        if !language(&tracks.audio)
            || !language(&tracks.subtitles)
            || !delay(tracks.audio_delay_ms)
            || !delay(tracks.subtitles_delay_ms)
        {
            return Err(Error::invalid("a language or a delay is out of range"));
        }
        let title: Option<(String, String)> =
            sqlx::query_as("SELECT type, title_id FROM viewings WHERE id = ?")
                .bind(session)
                .fetch_optional(self.db.reader())
                .await?;
        let (kind, id) =
            title.ok_or_else(|| Error::new(Code::SessionGone, "this playback is over"))?;
        sqlx::query(
            "INSERT INTO decisions (type, title_id, tracks) VALUES (?, ?, ?)
             ON CONFLICT DO UPDATE SET tracks = excluded.tracks",
        )
        .bind(kind)
        .bind(id)
        .bind(serde_json::to_string(tracks)?)
        .execute(self.db.writer())
        .await?;
        Ok(())
    }
}

/// A source being opened, in the order of preference.
struct Try {
    candidate: Candidate,
    want: Want,
    reasons: Vec<Reason>,
    /// The end of its share of the time.
    until: Instant,
    /// Absent as long as it may still answer.
    error: Option<Code>,
}

impl Try {
    fn failed(self) -> Attempt {
        Attempt {
            addon_name: self.candidate.source.addon_name,
            source_id: Some(self.candidate.source.id),
            code: self.error.unwrap_or(Code::UpstreamTimeout),
        }
    }
}

/// A source played before.
#[derive(Clone)]
struct Played {
    video_id: String,
    updated_at: i64,
    picked: bool,
    candidate: Candidate,
}

fn source_context(viewing: &str) -> String {
    format!("viewings.source:{viewing}")
}

/// Whether a source already known can still be used as it is.
fn may_replay(known: &Candidate, request: &PlayRequest, wish: &Wish) -> bool {
    request.source_id.is_none()
        && !request.exclude.contains(&known.source.id)
        && refusal(&known.source, wish).is_none()
}

/// The best source not tried yet.
fn best(
    candidates: &[Candidate],
    wish: &Wish,
    request: &PlayRequest,
    tried: &HashSet<String>,
) -> Option<(usize, Vec<Reason>)> {
    if let Some(asked) = &request.source_id {
        let n = candidates.iter().position(|c| c.source.id == *asked)?;
        let source = &candidates[n].source;
        // The user knows better than a file name, but cannot make a torrent play without debrid.
        let possible = source.obstacle.is_none() && !tried.contains(asked);
        return possible.then(|| (n, vec![Reason::AskedByUser]));
    }
    rank(candidates, wish, tried).into_iter().next()
}

fn want(candidate: &Candidate, wish: &Wish) -> Want {
    let file_idx = match candidate.target {
        Target::Torrent { file_idx, .. } => file_idx,
        _ => None,
    };
    Want {
        filenames: candidate.source.filename.iter().cloned().collect(),
        season: wish.season,
        episode: wish.episode,
        file_idx,
    }
}

/// Whether the address of a video holds an option of its addon, which may be a key. Options hide
/// in the path or in the query, alone (`/KEY/`) or together (`a=1|key=KEY`, `{"key":"KEY"}`).
pub fn repeats_a_secret(link: &Url, video: &Url) -> bool {
    let plain = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
    let video = plain(video.as_str());
    let options = format!(
        "{}/{}",
        plain(link.path()),
        plain(link.query().unwrap_or(""))
    );
    options
        .split(|c: char| !(c.is_alphanumeric() || "-_.~+".contains(c)))
        .filter(|option| option.len() >= 8 && *option != "manifest.json")
        .any(|option| video.contains(option))
}

/// When the player cannot, or must not, read the address itself.
fn must_relay(candidate: &Candidate, link: &Link) -> bool {
    let private = match link.url.host() {
        Some(url::Host::Ipv4(ip)) => !is_public(ip.into()),
        Some(url::Host::Ipv6(ip)) => !is_public(ip.into()),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => true,
    };
    !link.headers.is_empty() || private || repeats_a_secret(&candidate.given_by, &link.url)
}

/// Says why nothing plays, source by source.
fn explain(
    candidates: &[Candidate],
    wish: &Wish,
    request: &PlayRequest,
    failed: Vec<Attempt>,
    silent: Vec<Attempt>,
) -> Error {
    let refused: Vec<Attempt> = candidates
        .iter()
        .filter(|c| {
            request
                .source_id
                .as_ref()
                .is_none_or(|id| *id == c.source.id)
        })
        .filter_map(|c| {
            Some(Attempt {
                addon_name: c.source.addon_name.clone(),
                source_id: Some(c.source.id.clone()),
                code: refusal(&c.source, wish)?,
            })
        })
        .collect();
    let all = |code: Code| !refused.is_empty() && refused.iter().all(|a| a.code == code);
    let (code, message) = if !failed.is_empty() {
        (Code::AllSourcesFailed, "none of the sources tried works")
    } else if refused.is_empty() {
        (Code::NoSources, "no source was found for this video")
    } else if refused.iter().any(|a| a.code == Code::DebridMissing) {
        (
            Code::DebridMissing,
            "the sources found are torrents, which need a debrid account or playback.torrents_without_debrid",
        )
    } else if all(Code::StorageFull) {
        (
            Code::StorageFull,
            "none of the sources found fits on the disk",
        )
    } else if all(Code::HiddenBySettings) {
        (
            Code::HiddenBySettings,
            "the settings hide every source found",
        )
    } else if all(Code::NotCached) {
        (
            Code::NotCached,
            "the debrid service has none of these torrents ready",
        )
    } else {
        (
            Code::NoSources,
            "none of the sources found can be played here",
        )
    };
    let mut error = Error::new(code, message);
    let seen: HashSet<_> = failed.iter().filter_map(|a| a.source_id.clone()).collect();
    let refused = refused
        .into_iter()
        .filter(|a| a.source_id.as_ref().is_none_or(|id| !seen.contains(id)));
    error.attempts = failed
        .into_iter()
        .chain(silent)
        .chain(refused)
        .take(100)
        .collect();
    error
}
