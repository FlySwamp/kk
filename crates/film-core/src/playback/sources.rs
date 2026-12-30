//! Where a video can be played from: every addon is asked at once, and each answer is given as
//! soon as it arrives.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stremio_core::types::addon::{ResourcePath, ResourceResponse};
use stremio_core::types::resource::{Stream, StreamSource, Subtitles};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;
use url::Url;
use utoipa::ToSchema;

use crate::catalog::addons::Installed;
use crate::error::{Code, Error, Result};
use crate::playback::play::PlayRequest;
use crate::playback::release::Release;
use crate::{Core, lock};

/// Answers are given again without asking during this time.
const REUSED: Duration = Duration::from_secs(10 * 60);
/// Shorter when an addon failed: it may be back.
const REUSED_WITH_PROBLEMS: Duration = Duration::from_secs(60);
/// Shorter still when an addon waits for the user to show that they are a person.
const REUSED_WITH_A_CHECK: Duration = Duration::from_secs(5);
const MAX_HUNTS: usize = 100;

/// One way to play a video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Source {
    /// The same source keeps the same id, even after a restart.
    pub id: String,
    pub addon_id: String,
    pub addon_name: String,
    pub kind: SourceKind,
    /// Why `/play` cannot use it. Absent when it can.
    pub obstacle: Option<Obstacle>,
    /// Plays at once. Absent when unknown.
    pub ready: Option<bool>,
    /// As written by the addon, often on several lines.
    pub name: Option<String>,
    pub description: Option<String>,
    pub filename: Option<String>,
    /// What the names say about the video.
    pub release: Release,
    /// Sources of the same group have the same quality from one episode to the next.
    pub binge_group: Option<String>,
    /// Only for `external` and `web_page`: to open in a browser.
    pub open_url: Option<String>,
    /// Only for `youtube`.
    pub youtube_id: Option<String>,
    /// People who share the torrent, when the addon says it.
    #[serde(default)]
    pub seeders: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A video at a web address.
    Direct,
    Torrent,
    Youtube,
    /// Opens in another app or site.
    External,
    /// A web page with its own player.
    WebPage,
    Archive,
    Usenet,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Obstacle {
    /// Works once a debrid account is connected.
    NeedsDebrid,
    /// The interface can open it itself, with `open_url` or `youtube_id`.
    NeedsBrowser,
    NotSupported,
}

/// A source and what only the backend may know about it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub source: Source,
    pub target: Target,
    pub subtitles: Vec<Subtitles>,
    /// The link of its addon, which decides if a private address is acceptable.
    pub given_by: Url,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    Link {
        url: Url,
        /// Headers that the server of the video demands.
        headers: Vec<(String, String)>,
    },
    Torrent {
        hash: String,
        file_idx: Option<usize>,
        trackers: Vec<String>,
    },
    Nothing,
}

/// What one addon answered.
#[derive(Debug, Clone)]
pub struct AddonAnswer {
    pub addon_id: String,
    pub addon_name: String,
    pub result: Result<Vec<Candidate>>,
}

/// By type and video.
pub type Hunts = HashMap<(String, String), Arc<Hunt>>;

/// The search for the sources of one video. Several listeners can follow the same one.
#[derive(Debug)]
pub struct Hunt {
    /// Addons asked, in order: id and name.
    pub asked: Vec<(String, String)>,
    pub started: Instant,
    answers: Mutex<Vec<AddonAnswer>>,
    count: watch::Sender<usize>,
    /// Dropping the hunt cancels the requests.
    requests: Mutex<JoinSet<()>>,
}

impl Hunt {
    /// The answer number `n`, by order of arrival. `None` when there will be no more.
    pub async fn answer(&self, n: usize) -> Option<AddonAnswer> {
        if n >= self.asked.len() {
            return None;
        }
        let mut count = self.count.subscribe();
        count.wait_for(|count| *count > n).await.ok()?;
        lock(&self.answers).get(n).cloned()
    }

    pub fn finished(&self) -> bool {
        *self.count.borrow() == self.asked.len()
    }

    fn reusable(&self) -> bool {
        let answers = lock(&self.answers);
        let kept = match () {
            () if answers.iter().any(|a| check_page(a).is_some()) => REUSED_WITH_A_CHECK,
            () if answers.iter().any(|a| a.result.is_err()) => REUSED_WITH_PROBLEMS,
            () => REUSED,
        };
        self.started.elapsed() < kept
    }
}

/// Some addons give a page to open in place of their links, to be sure that a person is there.
fn check_page(answer: &AddonAnswer) -> Option<&str> {
    let mut found = answer.result.as_ref().ok()?.iter().map(|c| &c.source);
    let asks = |source: &&Source| {
        let texts = [&source.name, &source.description];
        let text = texts.into_iter().flatten().any(|text| {
            let text = text.to_lowercase();
            text.contains("verif") || text.contains("captcha")
        });
        source.kind == SourceKind::External && text
    };
    found.find(asks)?.open_url.as_deref()
}

impl Core {
    /// Starts asking every addon, or joins the search already under way.
    pub async fn hunt(&self, kind: &str, video_id: &str) -> Result<Arc<Hunt>> {
        let key = (kind.to_owned(), video_id.to_owned());
        if let Some(hunt) = lock(&self.hunts).get(&key).filter(|h| h.reusable()) {
            return Ok(hunt.clone());
        }
        let path = ResourcePath::without_extra("stream", kind, video_id);
        loop {
            let changes = self.changes.now();
            if let Some(hunt) = self.start_hunt(&key, &path, changes).await? {
                return Ok(hunt);
            }
        }
    }

    /// The page where an addon wants to see that the user is a person before it gives its links.
    pub async fn human_check(&self, kind: &str, video_id: &str) -> Result<Option<String>> {
        let hunt = self.hunt(kind, video_id).await?;
        let mut n = 0;
        while let Some(answer) = hunt.answer(n).await {
            if let Some(page) = check_page(&answer) {
                return Ok(Some(page.to_owned()));
            }
            n += 1;
        }
        Ok(None)
    }

    /// Forgets the answers received before `begun`. `false` when there were none.
    pub fn forget_hunt(&self, request: &PlayRequest, begun: Instant) -> bool {
        let key = (request.r#type.clone(), request.video_id.clone());
        let mut hunts = lock(&self.hunts);
        let old = hunts.get(&key).is_some_and(|hunt| hunt.started < begun);
        if old {
            hunts.remove(&key);
        }
        old
    }

    /// `None` when an addon or an account changed while we were reading them.
    async fn start_hunt(
        &self,
        key: &(String, String),
        path: &ResourcePath,
        changes: u64,
    ) -> Result<Option<Arc<Hunt>>> {
        let addons = self.addons_for(path).await?;
        let has_debrid = self.debrid().await?.is_some();
        let plays = has_debrid || self.plays_from_people().await?;

        let mut hunts = lock(&self.hunts);
        if self.changes.now() != changes {
            return Ok(None);
        }
        // Someone else may have started it while we were reading the database.
        if let Some(hunt) = hunts.get(key).filter(|h| h.reusable()) {
            return Ok(Some(hunt.clone()));
        }
        let hunt = Arc::new(Hunt {
            asked: addons
                .iter()
                .map(|a| (a.id.clone(), a.manifest.name.clone()))
                .collect(),
            started: Instant::now(),
            answers: Mutex::default(),
            count: watch::Sender::new(0),
            requests: Mutex::default(),
        });
        for addon in addons {
            let (core, path) = (self.clone(), path.clone());
            let follower = Arc::downgrade(&hunt);
            let request = async move {
                // Followers count the answers: even a crash must give one.
                let request = core.addon_sources(&addon, &path, has_debrid, plays);
                let result = AssertUnwindSafe(request)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| {
                        Err(Error::new(
                            Code::Internal,
                            "the answer of the addon broke the backend",
                        ))
                    });
                if let Some(hunt) = follower.upgrade() {
                    lock(&hunt.answers).push(AddonAnswer {
                        addon_id: addon.id,
                        addon_name: addon.manifest.name,
                        result,
                    });
                    hunt.count.send_modify(|count| *count += 1);
                }
            };
            lock(&hunt.requests).spawn(request);
        }
        if hunts.len() >= MAX_HUNTS
            && let Some(oldest) = hunts
                .iter()
                .min_by_key(|(_, h)| h.started)
                .map(|(k, _)| k.clone())
        {
            hunts.remove(&oldest);
        }
        hunts.insert(key.clone(), hunt.clone());
        Ok(Some(hunt))
    }

    async fn addon_sources(
        &self,
        addon: &Installed,
        path: &ResourcePath,
        has_debrid: bool,
        plays_torrents: bool,
    ) -> Result<Vec<Candidate>> {
        let answer = tokio::time::timeout(self.tuning.sources, self.ask(addon, path)).await;
        let streams = match answer {
            Ok(Ok(ResourceResponse::Streams { streams })) => streams,
            Ok(Ok(_)) => return Err(Error::new(Code::UpstreamInvalid, "not a list of sources")),
            // An addon that does not have this title.
            Ok(Err(error)) if error.code == Code::NotFound => Vec::new(),
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                let error = Error::new(Code::UpstreamTimeout, "the addon did not answer in time");
                self.note_problem(&addon.id, Some(&error));
                return Err(error);
            }
        };
        let Some(link) = &addon.link else {
            return Ok(Vec::new());
        };
        let mut found: Vec<_> = streams
            .into_iter()
            .map(|stream| candidate(addon, link, stream, plays_torrents))
            .collect();
        if has_debrid {
            self.mark_ready(&mut found).await;
        } else if plays_torrents && found.iter().any(|c| c.source.kind == SourceKind::Torrent) {
            let core = self.clone();
            tokio::spawn(async move { core.meet_people().await });
        }
        Ok(found)
    }

    /// Without an answer of the debrid service, `ready` stays unknown.
    async fn mark_ready(&self, found: &mut [Candidate]) {
        let hash = |c: &Candidate| match &c.target {
            Target::Torrent { hash, .. } => Some(hash.clone()),
            _ => None,
        };
        let hashes: Vec<_> = found.iter().filter_map(hash).collect();
        if hashes.is_empty() {
            return;
        }
        let asked = tokio::time::timeout(self.tuning.ready, self.ready_torrents(&hashes)).await;
        if let Ok(Ok(ready)) = asked {
            for candidate in found {
                if let Some(hash) = hash(candidate) {
                    candidate.source.ready = ready.get(&hash).copied();
                }
            }
        }
    }
}

fn candidate(addon: &Installed, link: &Url, stream: Stream, plays_torrents: bool) -> Candidate {
    let hints = stream.behavior_hints;
    let headers: Vec<_> = hints
        .proxy_headers
        .map(|h| h.request.into_iter().collect())
        .unwrap_or_default();
    let mut open_url = None;
    let mut youtube_id = None;
    let (kind, target, identity) = match stream.source {
        StreamSource::Url { url } if url.scheme() == "magnet" => match parse_magnet(&url) {
            Some(target) => (SourceKind::Torrent, target, url.to_string()),
            None => (SourceKind::Unknown, Target::Nothing, url.to_string()),
        },
        StreamSource::Url { url } if matches!(url.scheme(), "http" | "https") => {
            let identity = url.to_string();
            (SourceKind::Direct, Target::Link { url, headers }, identity)
        }
        StreamSource::Url { url } => (SourceKind::Unknown, Target::Nothing, url.to_string()),
        StreamSource::Torrent {
            info_hash,
            file_idx,
            announce,
            ..
        } => {
            let hash: String = info_hash.iter().map(|byte| format!("{byte:02x}")).collect();
            let identity = format!("{hash}/{file_idx:?}");
            let target = Target::Torrent {
                hash,
                file_idx: file_idx.map(usize::from),
                trackers: announce.iter().filter_map(|a| tracker(a)).collect(),
            };
            (SourceKind::Torrent, target, identity)
        }
        StreamSource::YouTube { yt_id } => {
            youtube_id = Some(yt_id.clone());
            (SourceKind::Youtube, Target::Nothing, yt_id)
        }
        StreamSource::External { external_url, .. } => {
            open_url = external_url.map(String::from);
            let identity = open_url.clone().unwrap_or_default();
            (SourceKind::External, Target::Nothing, identity)
        }
        StreamSource::PlayerFrame { player_frame_url } => {
            open_url = Some(player_frame_url.to_string());
            (
                SourceKind::WebPage,
                Target::Nothing,
                player_frame_url.to_string(),
            )
        }
        StreamSource::Rar { urls, .. }
        | StreamSource::Zip { urls, .. }
        | StreamSource::Zip7 { urls, .. }
        | StreamSource::Tgz { urls, .. }
        | StreamSource::Tar { urls, .. } => {
            let first = urls.first().map(|u| u.url.to_string()).unwrap_or_default();
            (SourceKind::Archive, Target::Nothing, first)
        }
        StreamSource::Nzb { url, urls, .. } => {
            let first = url.or_else(|| urls.first().cloned()).map(String::from);
            (
                SourceKind::Usenet,
                Target::Nothing,
                first.unwrap_or_default(),
            )
        }
        StreamSource::None => (SourceKind::Unknown, Target::Nothing, String::new()),
    };
    // Only shown to sell a subscription to the addon.
    let texts = [&stream.name, &stream.description];
    let locked = texts.into_iter().flatten().any(|text| text.contains('🔒'));
    let obstacle = match kind {
        _ if locked => Some(Obstacle::NotSupported),
        SourceKind::Direct => None,
        SourceKind::Torrent if plays_torrents => None,
        SourceKind::Torrent => Some(Obstacle::NeedsDebrid),
        SourceKind::Youtube => Some(Obstacle::NeedsBrowser),
        SourceKind::External | SourceKind::WebPage if open_url.is_some() => {
            Some(Obstacle::NeedsBrowser)
        }
        _ => Some(Obstacle::NotSupported),
    };
    let filename = hints.filename.filter(|name| !name.trim().is_empty());
    let mut release = Release::from_texts(
        filename.as_deref(),
        stream.name.as_deref(),
        stream.description.as_deref(),
    );
    // A number given by the addon is more exact than "12.3 GB" in its text.
    release.size_bytes = hints
        .video_size
        .filter(|size| *size > 0)
        .or(release.size_bytes);
    let texts = [&stream.description, &stream.name];
    let seeders = texts.into_iter().flatten().find_map(|text| seeders(text));
    let digest = Sha256::digest(format!("{}|{kind:?}|{identity}", addon.id));
    Candidate {
        source: Source {
            id: digest
                .iter()
                .take(16)
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            addon_id: addon.id.clone(),
            addon_name: addon.manifest.name.clone(),
            kind,
            obstacle,
            ready: (kind == SourceKind::Direct).then_some(true),
            name: stream.name,
            description: stream.description,
            filename,
            release,
            binge_group: hints.binge_group,
            open_url,
            youtube_id,
            seeders,
        },
        target,
        subtitles: stream.subtitles,
        given_by: link.clone(),
    }
}

/// `👤 481` for Torrentio and those that copy it, `🌱 12` or `Seeders: 12` for others.
fn seeders(text: &str) -> Option<u32> {
    let after = ["👤", "👥", "🌱", "Seeders:", "Seeds:"]
        .iter()
        .find_map(|mark| text.split_once(mark))?
        .1
        .trim_start();
    let digits = after.find(|c: char| !c.is_ascii_digit());
    after[..digits.unwrap_or(after.len())].parse().ok()
}

fn parse_magnet(url: &Url) -> Option<Target> {
    let pairs: Vec<_> = url.query_pairs().collect();
    let hash = pairs
        .iter()
        .filter(|(name, _)| name == "xt")
        .find_map(|(_, value)| value.strip_prefix("urn:btih:"))?
        .to_lowercase();
    let hex = hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    let base32 = hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_alphanumeric());
    (hex || base32).then(|| Target::Torrent {
        hash,
        file_idx: None,
        trackers: pairs
            .iter()
            .filter(|(name, _)| name == "tr")
            .filter_map(|(_, value)| tracker(value))
            .collect(),
    })
}

// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridMagnetBuilder.kt
fn tracker(source: &str) -> Option<String> {
    let source = source.trim();
    if source.to_lowercase().starts_with("dht:") {
        return None;
    }
    let url = source.strip_prefix("tracker:").unwrap_or(source).trim();
    (!url.is_empty()).then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_magnets() {
        let hash = "49F59B05B48DD1A5D8DAB97830A11DBA048AD0B7";
        let magnet =
            format!("magnet:?xt=urn:btih:{hash}&dn=x&tr=udp%3A%2F%2Ft.example%3A1&tr=dht%3Ax");
        let target = parse_magnet(&Url::parse(&magnet).unwrap());
        assert_eq!(
            target,
            Some(Target::Torrent {
                hash: hash.to_lowercase(),
                file_idx: None,
                trackers: vec!["udp://t.example:1".to_owned()],
            })
        );
        for bad in [
            "magnet:?dn=x",
            "magnet:?xt=urn:btih:zz",
            "magnet:?xt=urn:sha1:abc",
        ] {
            assert_eq!(parse_magnet(&Url::parse(bad).unwrap()), None);
        }
    }

    #[test]
    fn reads_how_many_people_share_a_torrent() {
        for (text, count) in [
            ("Name.mkv\n👤 481 💾 322.93 MB ⚙️ NyaaSi", Some(481)),
            ("🌱12", Some(12)),
            ("Seeders: 7 | 2 GB", Some(7)),
            ("👤 many", None),
            ("2 GB", None),
            ("👤 99999999999999", None),
        ] {
            assert_eq!(seeders(text), count, "{text}");
        }
    }

    #[test]
    fn reads_trackers() {
        assert_eq!(tracker(" tracker:udp://a:1 ").as_deref(), Some("udp://a:1"));
        assert_eq!(
            tracker("http://a/announce").as_deref(),
            Some("http://a/announce")
        );
        assert_eq!(tracker("dht:abc"), None);
        assert_eq!(tracker("tracker: "), None);
    }
}
