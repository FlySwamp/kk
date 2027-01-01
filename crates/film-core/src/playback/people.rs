//! Plays a torrent without any account, from the people who share it, as Stremio does.
//!
//! The parts being watched come first, the rest of the file follows. A torrent that nobody watches
//! any more stops. It stays on the disk, to be watched again without receiving it again, until newer
//! ones need its place.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::SeekFrom;
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bytes::{Bytes, BytesMut};
use futures::stream::{BoxStream, StreamExt};
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::{DhtPersistenceConfig, Id20};
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ByteBufOwned, ConnectionOptions,
    DhtSessionConfig, ManagedTorrent, Session as Engine, SessionOptions, SessionPersistenceConfig,
    ValidatedTorrentMetaV1Info,
};
use reqwest::header::HeaderMap;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio::time::{Instant, sleep, timeout};
use url::{Host, Url};
use utoipa::ToSchema;

use crate::error::{Code, Error, Result};
use crate::network::client::is_public;
use crate::network::guard;
use crate::playback::play::{Format, Link};
use crate::playback::sources::{Candidate, Target};
use crate::services::debrid::select::{DebridFile, Want, is_video_name};
use crate::services::debrid::{Torrent, find_file};
use crate::user::settings::{GIVE_BACK, KEEP_VIDEOS, TORRENTS};
use crate::watching::progress::{Beat, PlayerState};
use crate::{Core, lock};

const FOLDER: &str = "torrents";
/// Which parts of which torrents are there: known again at the next start.
const MEMORY: &str = "torrents-kept";
/// The people met before, and the door they knock at.
const MET: &str = "people.json";
/// To find who has the torrent and receive its first piece. Nuvio waits as long.
const PATIENCE: Duration = Duration::from_secs(60);
/// To look at a few parts of a video kept by an earlier run.
const CHECKED: Duration = Duration::from_secs(10);
/// Without news of the player for so long, nobody watches.
const IDLE: Duration = Duration::from_secs(10 * 60);
/// Players read the end of a file first, to know how to jump in it.
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// Asked before the rest of the file: the first pictures of a heavy movie.
const HEAD_BYTES: usize = 32 * 1024 * 1024;
/// Bytes per second once nobody waits, the limit of Stremio: the rest of the home needs the network
/// too. A video that needs more gets more.
const CALM: u32 = 3_670_016;
/// Bytes per second while the page of a title is only read, once its first pictures are there. Lower,
/// the people who give would take seconds to go fast again: each one waits for its turn first.
const RESTING: u32 = 524_288;
/// Bytes per second given back at most, while watching: polite, and never felt.
const GIVEN_BACK: u32 = 200_000;
/// After a start, a jump or a wait, everything the network can give for this long.
const HURRY: Duration = Duration::from_secs(15);
const PIECE_OF_ANSWER: usize = 64 * 1024;
/// One for each part of a video being read, and for each write on the disk.
const READERS: usize = 32;
/// Where people who share meet. Many addons name none, and these make them found sooner.
const TRACKERS: [&str; 5] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
];

/// Where to look for the people who share.
#[derive(Debug, Clone, Default)]
pub enum Meeting {
    #[default]
    Everywhere,
    Only(Vec<SocketAddr>),
    Nowhere,
}

#[derive(Default)]
pub(crate) struct People {
    /// Started at the first torrent, with what `GIVE_BACK` was then.
    engine: tokio::sync::Mutex<Option<(bool, Arc<Engine>)>>,
    /// Chosen by the user. `None` is beside the database.
    folder: Mutex<Option<PathBuf>>,
    opened: Mutex<HashMap<Id20, SystemTime>>,
    /// The last one found to be the best.
    chosen: Mutex<Option<Id20>>,
    /// Those being opened, each with a number of its own: the same one may be opened again.
    opening: Mutex<HashMap<Id20, u64>>,
}

/// A torrent stays in `People::opening` as long as this lives.
struct Opening<'a> {
    people: &'a People,
    hash: Id20,
    number: u64,
}

impl<'a> Opening<'a> {
    fn new(people: &'a People, hash: Id20) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        lock(&people.opening).insert(hash, number);
        Self {
            people,
            hash,
            number,
        }
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut opening = lock(&self.people.opening);
        if opening.get(&self.hash) == Some(&self.number) {
            opening.remove(&self.hash);
        }
    }
}

impl fmt::Debug for People {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("People")
    }
}

/// A file of a torrent being shared.
#[derive(Clone)]
pub struct Shared {
    torrent: Arc<ManagedTorrent>,
    file: usize,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Shared({})", self.file)
    }
}

/// How a torrent is doing, to explain a wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Sharing {
    /// The ones we are connected to.
    pub people: u32,
    pub bytes_per_second: u64,
    pub downloaded_bytes: u64,
    /// Of the video.
    pub size_bytes: u64,
}

/// The videos received from people that stay on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptVideos {
    pub folder: PathBuf,
    pub bytes: u64,
}

impl Core {
    /// Whether torrents play without a debrid account.
    pub(crate) async fn plays_from_people(&self) -> Result<bool> {
        let somewhere = !matches!(self.tuning.meeting, Meeting::Nowhere);
        Ok(somewhere && self.settings().await?.on(TORRENTS))
    }

    /// The largest torrent that fits on the disk.
    pub(crate) fn torrent_room(&self) -> u64 {
        let folder = self.torrents_folder();
        // Not made yet: the closest one that is there is on the same disk.
        let there = folder.ancestors().find(|folder| folder.exists());
        let free = there.map(fs4::available_space).transpose();
        let free = free.ok().flatten().unwrap_or(u64::MAX);
        free.saturating_sub(self.tuning.spare)
    }

    /// Same, once the torrents that nobody watches left the disk.
    pub(crate) fn room_to_make(&self) -> u64 {
        let watched = self.watched_torrents();
        // Busy: it is starting, and holds nothing yet.
        let engine = self.people.engine.try_lock().ok();
        let idle = engine.as_deref().and_then(Option::as_ref).map(|(_, e)| {
            e.with_torrents(|all| {
                let idle = all.filter(|(_, t)| !watched.contains(&t.info_hash()));
                idle.map(|(_, torrent)| held_by(torrent)).sum()
            })
        });
        self.torrent_room().saturating_add(idle.unwrap_or(0))
    }

    /// Finding the first people takes a moment: better before they are needed.
    pub(crate) async fn meet_people(&self) {
        if let Err(error) = self.engine().await {
            tracing::warn!(%error, "torrents cannot be read");
        }
    }

    async fn engine(&self) -> Result<Arc<Engine>> {
        let gives_back = self.settings().await?.on(GIVE_BACK);
        let mut current = self.people.engine.lock().await;
        if let Some((gave_back, engine)) = &*current {
            if *gave_back == gives_back {
                return Ok(engine.clone());
            }
            engine.stop().await;
        }
        let folder = self.torrents_folder();
        let everywhere = matches!(self.tuning.meeting, Meeting::Everywhere);
        let dht = || DhtSessionConfig {
            persistence: Some(DhtPersistenceConfig {
                // Knowing people from the last time makes the first search quicker.
                config_filename: Some(self.db.dir().join(MET)),
                ..DhtPersistenceConfig::default()
            }),
            ..DhtSessionConfig::default()
        };
        let trackers = TRACKERS.iter().filter(|_| everywhere);
        let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let door = door.map_err(not_started)?;
        let way_out = door.local_addr().map_err(not_started)?;
        let options = || SessionOptions {
            // Only a few parts of what was kept are checked: the start does not wait for the disk.
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(self.db.dir().join(MEMORY)),
            }),
            fastresume: true,
            connect: Some(ConnectionOptions {
                proxy_url: Some(format!("socks5h://{way_out}")),
                ..ConnectionOptions::default()
            }),
            dht: everywhere.then(dht),
            trackers: trackers.clone().filter_map(|t| t.parse().ok()).collect(),
            disable_trackers: !everywhere,
            // It would announce what is watched to the whole home network.
            disable_local_service_discovery: true,
            disable_upload: !gives_back,
            ratelimits: LimitsConfig {
                upload_bps: NonZeroU32::new(GIVEN_BACK),
                download_bps: None,
            },
            runtime_worker_threads: Some(READERS),
            ..SessionOptions::default()
        };
        let mut engine = Engine::new_with_opts(folder.clone(), options()).await;
        if let Err(error) = &engine {
            // Another program may hold the door of the last time: a new one, before anything is lost.
            tracing::warn!(%error, "the people met before are forgotten");
            let _ = tokio::fs::remove_file(self.db.dir().join(MET)).await;
            engine = Engine::new_with_opts(folder.clone(), options()).await;
        }
        let engine = match engine {
            Ok(engine) => engine,
            Err(error) => {
                tracing::warn!(%error, "the videos kept cannot be read again");
                self.erase_kept(&folder).await;
                Engine::new_with_opts(folder.clone(), options())
                    .await
                    .map_err(not_started)?
            }
        };
        self.know_again(&engine, &folder).await;
        let known = match &self.tuning.meeting {
            Meeting::Only(people) => people.clone(),
            _ => Vec::new(),
        };
        let stopped = engine.cancellation_token().clone().cancelled_owned();
        tokio::spawn(async move {
            tokio::select! {
                () = stopped => {}
                () = guard::stand(door, known) => {}
            }
        });
        *current = Some((gives_back, engine.clone()));
        Ok(engine)
    }

    fn torrents_folder(&self) -> PathBuf {
        let chosen = lock(&self.people.folder).clone();
        chosen.unwrap_or_else(|| self.db.dir().join(FOLDER))
    }

    async fn erase_kept(&self, folder: &Path) {
        for place in self.kept_folders(folder).await {
            let _ = tokio::fs::remove_dir_all(place).await;
        }
        let _ = tokio::fs::remove_dir_all(self.db.dir().join(MEMORY)).await;
    }

    /// The folder of each video kept: in this one, and where an earlier choice of disk left some.
    async fn kept_folders(&self, folder: &Path) -> HashSet<PathBuf> {
        let mut found = HashSet::new();
        if let Ok(mut inside) = tokio::fs::read_dir(folder).await {
            while let Ok(Some(entry)) = inside.next_entry().await {
                found.insert(entry.path());
            }
        }
        let list = self.db.dir().join(MEMORY).join("session.json");
        let list = tokio::fs::read(list).await.unwrap_or_default();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap_or_default();
        let known = list["torrents"].as_object().into_iter().flatten();
        found.extend(known.filter_map(|(_, one)| Some(one["output_folder"].as_str()?.into())));
        // The user may keep something else in a folder of their own.
        found.retain(|place| {
            let name = place.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.parse::<Id20>().is_ok())
        });
        found
    }

    /// What an earlier run kept: nobody watches it yet. What it left without a trace is erased.
    async fn know_again(&self, engine: &Arc<Engine>, folder: &Path) {
        let all: Vec<_> = engine.with_torrents(|all| all.map(|(_, t)| t.clone()).collect());
        let mut known = HashSet::new();
        for torrent in all {
            let hash = torrent.info_hash();
            known.insert(hash.as_string());
            let seen = tokio::fs::metadata(self.seen_file(hash)).await;
            let seen = seen.and_then(|about| about.modified());
            lock(&self.people.opened).insert(hash, seen.unwrap_or(SystemTime::UNIX_EPOCH));
            if torrent.is_paused() {
                continue;
            }
            // The one watched when the program stopped. It only stops once its parts are checked.
            let _ = timeout(CHECKED, torrent.wait_until_initialized()).await;
            if let Err(error) = engine.pause(&torrent).await {
                tracing::debug!(%error, "torrent not stopped");
            }
        }
        let own = self.db.dir().join(FOLDER);
        for place in HashSet::from([folder, &own]) {
            let Ok(mut inside) = tokio::fs::read_dir(place).await else {
                continue;
            };
            while let Ok(Some(entry)) = inside.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                // The user may keep something else in a folder of their own.
                if name.parse::<Id20>().is_ok() && !known.contains(&name) {
                    let _ = tokio::fs::remove_dir_all(entry.path()).await;
                }
            }
        }
    }

    /// Its date is the last time the torrent was opened.
    fn seen_file(&self, hash: Id20) -> PathBuf {
        let name = format!("{}.seen", hash.as_string());
        self.db.dir().join(MEMORY).join(name)
    }

    async fn note_opened(&self, hash: Id20) {
        lock(&self.people.opened).insert(hash, SystemTime::now());
        if let Err(error) = tokio::fs::write(self.seen_file(hash), []).await {
            tracing::debug!(%error, "torrent not noted");
        }
    }

    /// Where the videos received from people are kept from now on. Those of another folder go.
    pub async fn keep_videos_in(&self, folder: Option<PathBuf>) {
        let before = self.torrents_folder();
        let mut engine = self.people.engine.lock().await;
        lock(&self.people.folder).clone_from(&folder);
        if self.torrents_folder() == before {
            return;
        }
        // Not started yet: it finds by itself what an earlier run kept, wherever that is.
        if let Some((_, engine)) = engine.take() {
            engine.stop().await;
            self.erase_kept(&before).await;
            lock(&self.people.opened).clear();
        }
    }

    pub async fn kept_videos(&self) -> KeptVideos {
        let engine = self.people.engine.lock().await.clone();
        let folder = self.torrents_folder();
        let bytes = match engine {
            Some((_, engine)) => {
                engine.with_torrents(|all| all.map(|(_, torrent)| held_by(torrent)).sum())
            }
            // Not started: what an earlier run left.
            None => {
                let places = self.kept_folders(&folder).await;
                let read = move || places.iter().map(|place| taken_by(place)).sum();
                tokio::task::spawn_blocking(read).await.unwrap_or(0)
            }
        };
        KeptVideos { folder, bytes }
    }

    /// Everything that nobody watches leaves the disk.
    pub async fn erase_videos(&self) {
        let engine = self.people.engine.lock().await;
        if engine.is_none() {
            return self.erase_kept(&self.torrents_folder()).await;
        }
        drop(engine);
        self.tidy(u64::MAX, Duration::ZERO).await;
    }

    /// Gives the wanted video of a torrent once its first bytes are there.
    pub(crate) async fn open_shared(&self, torrent: &Torrent, want: &Want) -> Result<Link> {
        let hash: Id20 = torrent
            .hash
            .parse()
            .map_err(|_| Error::new(Code::SourceUnsupported, "not a torrent we can read"))?;
        let _opening = Opening::new(&self.people, hash);
        let opened = timeout(PATIENCE, self.join(hash, torrent, want)).await;
        // Another source may have been quicker, and nobody will watch this one.
        self.tidy_soon(self.tuning.lease * 2);
        opened.unwrap_or_else(|_| {
            Err(Error::new(
                Code::NobodyShares,
                "nobody gives this torrent for now",
            ))
        })
    }

    async fn join(&self, hash: Id20, torrent: &Torrent, want: &Want) -> Result<Link> {
        let gate = self.gates.get(&format!("torrent:{}", torrent.hash));
        let _turn = gate.lock().await;
        let engine = self.engine().await?;
        self.pace(None).await;
        self.note_opened(hash).await;
        let mut known = engine.get(TorrentIdOrHash::Hash(hash));
        if known.as_ref().is_some_and(|t| t.stats().error.is_some()) {
            let gone = engine.delete(TorrentIdOrHash::Hash(hash), true);
            gone.await.map_err(broken)?;
            known = None;
        }
        if let Some(known) = &known {
            // Of an earlier run: it may still be checked.
            known.wait_until_initialized().await.map_err(broken)?;
        }
        let kept = match known {
            Some(known) => self.keep_shared(&engine, known, want).await?,
            None => None,
        };
        let (shared, chosen) = match kept {
            Some(kept) => kept,
            None => self.add_shared(&engine, hash, torrent, want).await?,
        };
        self.wake(&shared).await?;
        if chosen.size < self.tuning.min_video {
            return Err(Error::new(Code::LinkDead, "too short to be the real video"));
        }
        // Players read the end before the first picture: it is asked at the same time.
        let end = self.shared_from(&shared, chosen.size.saturating_sub(TAIL_BYTES));
        tokio::spawn(timeout(PATIENCE, end.await?.for_each(async |_| {})));
        let mut start = self.shared_from(&shared, 0).await?;
        start.next().await.transpose()?;
        let core = self.clone();
        tokio::spawn(async move {
            let head = start
                .take(HEAD_BYTES / PIECE_OF_ANSWER)
                .for_each(async |_| {});
            let _ = timeout(PATIENCE, head).await;
            core.rest().await;
        });
        self.note_opened(hash).await;

        let name = chosen.path.rsplit('/').next().unwrap_or_default();
        let url = Url::parse(&format!("torrent:{}/{name}", torrent.hash)).map_err(broken)?;
        let now = Instant::now();
        Ok(Link {
            given_by: url.clone(),
            url,
            headers: HeaderMap::new(),
            size: Some(chosen.size),
            seekable: true,
            content_type: None,
            format: Format::File,
            checked: now,
            opened: now,
            shared: Some(shared),
        })
    }

    /// Another video of a torrent already there, most often the next episode. `None` when all of it
    /// was erased to make room.
    async fn keep_shared(
        &self,
        engine: &Arc<Engine>,
        torrent: Arc<ManagedTorrent>,
        want: &Want,
    ) -> Result<Option<(Shared, DebridFile)>> {
        let files = torrent.with_metadata(|m| files_of(&m.info));
        let files = files.map_err(broken)?;
        let (file, chosen) = choose(&files, want)?;
        let hash = torrent.info_hash();
        let watched = self.watched().into_iter().filter(|(h, _)| *h == hash);
        // The episodes already left would go on until the disk is full.
        let mut wanted: HashSet<usize> = watched
            .filter_map(|(_, want)| Some(choose(&files, &want).ok()?.0))
            .collect();
        let have = torrent.stats().file_progress.get(file).copied();
        let missing = chosen.size.saturating_sub(have.unwrap_or(0));
        if !wanted.contains(&file) && self.torrent_room() < missing {
            self.tidy_torrents(missing).await;
            let room = self.torrent_room();
            if room < missing {
                // The engine cannot erase one file: the episodes left go with the whole torrent,
                // which must then be watched by nobody.
                if !wanted.is_empty() || room.saturating_add(held_by(&torrent)) < chosen.size {
                    return Err(too_large());
                }
                let gone = engine.delete(TorrentIdOrHash::Hash(hash), true);
                gone.await.map_err(broken)?;
                return Ok(None);
            }
        }
        wanted.insert(file);
        let before = torrent.only_files().unwrap_or_default();
        if before.into_iter().collect::<HashSet<_>>() != wanted {
            let change = engine.update_only_files(&torrent, &wanted);
            change.await.map_err(broken)?;
        }
        Ok(Some((Shared { torrent, file }, chosen)))
    }

    async fn add_shared(
        &self,
        engine: &Arc<Engine>,
        hash: Id20,
        torrent: &Torrent,
        want: &Want,
    ) -> Result<(Shared, DebridFile)> {
        let trackers = torrent.trackers.iter().filter(|t| is_reachable(t));
        let torrent = Torrent {
            hash: torrent.hash.clone(),
            trackers: trackers.cloned().collect(),
        };
        let first = match &self.tuning.meeting {
            Meeting::Only(people) => Some(people.clone()),
            _ => None,
        };
        // Which file it is must be known before asking for any of them.
        let options = AddTorrentOptions {
            list_only: true,
            initial_peers: first,
            ..AddTorrentOptions::default()
        };
        let listed = engine.add_torrent(AddTorrent::from_url(torrent.magnet()), Some(options));
        let AddTorrentResponse::ListOnly(listed) = listed.await.map_err(broken)? else {
            return Err(broken("it was already there"));
        };
        if !stays_inside(&listed.info) {
            return Err(broken("a file would be written somewhere else"));
        }
        let (file, chosen) = choose(&files_of(&listed.info), want)?;
        self.tidy_torrents(chosen.size).await;
        if self.torrent_room() < chosen.size {
            return Err(too_large());
        }
        let folder = self.torrents_folder().join(hash.as_string());
        let options = AddTorrentOptions {
            only_files: Some(vec![file]),
            overwrite: true,
            output_folder: Some(folder.to_string_lossy().into_owned()),
            initial_peers: Some(listed.seen_peers),
            trackers: Some(torrent.trackers),
            ..AddTorrentOptions::default()
        };
        let added = engine.add_torrent(AddTorrent::from_bytes(listed.torrent_bytes), Some(options));
        let torrent = added.await.map_err(broken)?.into_handle();
        let torrent = torrent.ok_or_else(|| broken("not added"))?;
        torrent.wait_until_initialized().await.map_err(broken)?;
        Ok((Shared { torrent, file }, chosen))
    }

    /// A torrent left alone for a while was stopped, and may be watched again.
    pub(crate) async fn wake(&self, shared: &Shared) -> Result<()> {
        let engine = self.engine().await?;
        let id = TorrentIdOrHash::Hash(shared.torrent.info_hash());
        let same = |known: &Arc<ManagedTorrent>| Arc::ptr_eq(known, &shared.torrent);
        if !engine.get(id).as_ref().is_some_and(same) {
            return Err(Error::new(Code::LinkDead, "this torrent was put away"));
        }
        if shared.torrent.is_paused() {
            engine.unpause(&shared.torrent).await.map_err(broken)?;
        }
        Ok(())
    }

    /// The video from this byte on, each part as soon as somebody gave it.
    pub(crate) async fn shared_from(
        &self,
        shared: &Shared,
        start: u64,
    ) -> Result<BoxStream<'static, Result<Bytes>>> {
        let stream = shared.torrent.clone().stream(shared.file);
        let mut stream = stream.await.map_err(broken)?;
        stream.seek(SeekFrom::Start(start)).await.map_err(broken)?;
        let parts = futures::stream::try_unfold(stream, async |mut stream| {
            let mut part = BytesMut::with_capacity(PIECE_OF_ANSWER);
            let read = stream.read_buf(&mut part).await.map_err(broken)?;
            Ok((read > 0).then(|| (part.freeze(), stream)))
        });
        Ok(parts.boxed())
    }

    /// Bytes per second received from people, all videos together. `None` is no limit.
    pub(crate) async fn pace(&self, limit: Option<u32>) {
        let limit = limit.and_then(NonZeroU32::new);
        if let Some((_, engine)) = &*self.people.engine.lock().await
            && engine.ratelimits.get_download_bps() != limit
        {
            engine.ratelimits.set_download_bps(limit);
        }
    }

    /// Slows down when nothing is being watched. A playback sets its own pace.
    pub(crate) async fn rest(&self) {
        if lock(&self.sessions).is_empty() && lock(&self.people.opening).is_empty() {
            self.pace(Some(RESTING)).await;
        }
    }

    /// Quick while the user waits, then twice what the video needs: always ahead, without taking the
    /// whole network for a movie that may not be watched to its end.
    pub(crate) async fn follow_pace(&self, session: &str, beat: &Beat) {
        let Some(session) = lock(&self.sessions).get(session).cloned() else {
            return;
        };
        // Busy: a new link is being opened, and nothing is known of it yet.
        let size = match session.link.try_lock() {
            Ok(link) if link.shared.is_some() => link.size.unwrap_or_default(),
            _ => return,
        };
        let hurried = {
            let mut place = lock(&session.place);
            let waits = place.as_ref().is_none_or(|before| before.waits(beat));
            let hurried = match &*place {
                Some(before) if !waits => before.hurried,
                _ => Instant::now(),
            };
            *place = Some(Place {
                beat: beat.clone(),
                hurried,
            });
            hurried
        };
        let limit = (hurried.elapsed() >= HURRY).then(|| needed(size, beat));
        self.pace(limit).await;
    }

    /// The picture stopped to wait for its next part: everything the network can give, without
    /// waiting for the next news of the player.
    pub async fn hurry(&self, session: &str) {
        let Some(session) = lock(&self.sessions).get(session).cloned() else {
            return;
        };
        if let Some(place) = &mut *lock(&session.place) {
            place.hurried = Instant::now();
        }
        self.pace(None).await;
    }

    /// `not_found` when this video does not come from people.
    pub async fn sharing(&self, session: &str) -> Result<Sharing> {
        let session = self.session(session)?;
        let link = session.link.lock().await.clone();
        let shared = link
            .shared
            .ok_or_else(|| Error::not_found("a torrent read without debrid"))?;
        let stats = shared.torrent.stats();
        let have = stats.file_progress.get(shared.file).copied();
        let live = stats.live;
        let people = live.as_ref().map_or(0, |l| l.snapshot.peer_stats.live);
        let megabytes = live.map_or(0.0, |l| l.download_speed.mbps);
        Ok(Sharing {
            people,
            bytes_per_second: (megabytes * 1024.0 * 1024.0) as u64,
            downloaded_bytes: have.unwrap_or(0),
            size_bytes: link.size.unwrap_or(0),
        })
    }

    pub(crate) fn tidy_soon(&self, wait: Duration) {
        let core = self.clone();
        tokio::spawn(async move {
            sleep(wait).await;
            core.tidy_torrents(0).await;
        });
    }

    /// Several versions start together. Once one is chosen, the others would only take its share of
    /// the network. `rivals`: those tried with it. What is being opened for another video goes on.
    pub(crate) fn leave_the_others(&self, chosen: Option<&Shared>, rivals: &[String]) {
        *lock(&self.people.chosen) = chosen.map(|shared| shared.torrent.info_hash());
        let mut left: HashMap<Id20, u64> = lock(&self.people.opening).clone();
        left.retain(|hash, _| rivals.contains(&hash.as_string()));
        let core = self.clone();
        tokio::spawn(async move {
            // Some are still being opened.
            for wait in [0, 3, 8] {
                sleep(Duration::from_secs(wait)).await;
                let Some((_, engine)) = core.people.engine.lock().await.clone() else {
                    return;
                };
                let mut needed = core.watched_torrents();
                needed.extend(*lock(&core.people.chosen));
                let opening = lock(&core.people.opening).clone();
                let others = opening.iter().filter(|(hash, n)| left.get(hash) != Some(n));
                needed.extend(others.map(|(hash, _)| *hash));
                let others: Vec<_> = engine.with_torrents(|all| {
                    all.map(|(_, torrent)| torrent.clone())
                        .filter(|t| !needed.contains(&t.info_hash()) && !t.is_paused())
                        .collect()
                });
                for torrent in others {
                    if let Err(error) = engine.pause(&torrent).await {
                        tracing::debug!(%error, "torrent not stopped");
                    }
                }
            }
        });
    }

    fn watched_torrents(&self) -> HashSet<Id20> {
        self.watched().into_iter().map(|(hash, _)| hash).collect()
    }

    /// The torrents being watched, and which video of them.
    fn watched(&self) -> Vec<(Id20, Want)> {
        lock(&self.sessions)
            .values()
            .filter(|session| lock(&session.used).elapsed() < IDLE)
            .filter_map(|s| Some((hash_of(&s.candidate)?.parse().ok()?, s.want.clone())))
            .collect()
    }

    /// Stops the torrents that nobody watches. The oldest ones are erased, until what is kept is
    /// what the user allows and `needed` bytes fit on the disk.
    pub async fn tidy_torrents(&self, needed: u64) {
        self.tidy(needed, self.tuning.lease).await;
    }

    async fn tidy(&self, needed: u64, lease: Duration) {
        let allowed = self.settings().await.map(|s| s.number(KEEP_VIDEOS));
        let allowed = allowed.unwrap_or_default().saturating_mul(1_000_000_000);
        let Some((_, engine)) = self.people.engine.lock().await.clone() else {
            return;
        };
        let mut watched = self.watched_torrents();
        watched.extend(lock(&self.people.opening).keys());
        let opened = lock(&self.people.opened).clone();
        let age = |torrent: &Arc<ManagedTorrent>| {
            let at = opened.get(&torrent.info_hash());
            at.map_or(Duration::MAX, |at| at.elapsed().unwrap_or_default())
        };
        let mut idle: Vec<_> = engine.with_torrents(|all| {
            all.map(|(_, torrent)| torrent.clone())
                .filter(|t| !watched.contains(&t.info_hash()) && age(t) >= lease)
                .collect()
        });
        idle.sort_by_key(|torrent| std::cmp::Reverse(age(torrent)));
        let mut kept: u64 = idle.iter().map(held_by).sum();
        // Never more than what is left for everything else on the disk.
        let allowed = allowed.min((self.torrent_room().saturating_add(kept)) / 2);
        for torrent in idle {
            if !torrent.is_paused()
                && let Err(error) = engine.pause(&torrent).await
            {
                tracing::debug!(%error, "torrent not stopped");
            }
            if kept <= allowed && self.torrent_room() >= needed {
                continue;
            }
            kept = kept.saturating_sub(held_by(&torrent));
            let hash = torrent.info_hash();
            if let Err(error) = engine.delete(TorrentIdOrHash::Hash(hash), true).await {
                tracing::warn!(%error, "a torrent stays on the disk");
            }
            lock(&self.people.opened).remove(&hash);
            let _ = tokio::fs::remove_file(self.seen_file(hash)).await;
        }
    }

    /// The program stops.
    pub async fn leave_people(&self) {
        if let Some((_, engine)) = self.people.engine.lock().await.take() {
            engine.cancellation_token().cancel();
        }
    }
}

/// Where the player was, and since when it needs everything.
#[derive(Debug)]
pub struct Place {
    beat: Beat,
    hurried: Instant,
}

impl Place {
    /// The user jumped, or the player stands still while it should play.
    fn waits(&self, now: &Beat) -> bool {
        const MARGIN: f64 = 3000.;
        let moved = now.position_ms as f64 - self.beat.position_ms as f64;
        let time = now.at_ms.saturating_sub(self.beat.at_ms) as f64 * self.beat.speed;
        let playing = [&self.beat, now].map(|beat| beat.state) == [PlayerState::Playing; 2];
        moved < -MARGIN || moved > time + MARGIN || (playing && time > MARGIN && moved < time / 2.)
    }
}

fn needed(size: u64, beat: &Beat) -> u32 {
    if beat.duration_ms == 0 {
        return CALM;
    }
    let each_second = size as f64 * 1000. / beat.duration_ms as f64 * beat.speed.max(1.);
    // Casting stops at the largest number.
    ((each_second * 2.) as u32).max(CALM)
}

pub(crate) fn hash_of(candidate: &Candidate) -> Option<&str> {
    match &candidate.target {
        Target::Torrent { hash, .. } => Some(hash),
        _ => None,
    }
}

/// Bytes on the disk.
fn held_by(torrent: &Arc<ManagedTorrent>) -> u64 {
    torrent.stats().file_progress.iter().sum()
}

/// The same, read from the disk. Files are as long as the whole video from the start: only what is
/// written in them counts.
fn taken_by(folder: &Path) -> u64 {
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let size = |path: PathBuf| match path.is_dir() {
        true => taken_by(&path),
        false => std::fs::File::open(path)
            .and_then(|file| fs4::FileExt::allocated_size(&file))
            .unwrap_or(0),
    };
    inside.map(|entry| size(entry.path())).sum()
}

fn too_large() -> Error {
    Error::new(Code::StorageFull, "this video does not fit on the disk")
}

fn not_started(error: impl fmt::Display) -> Error {
    tracing::warn!(%error, "the torrent engine does not start");
    Error::new(Code::Internal, "the torrent engine does not start")
}

/// The reason is for the log: it can hold an address.
fn broken(reason: impl fmt::Display) -> Error {
    tracing::debug!(%reason, "torrent");
    Error::new(Code::LinkDead, "this torrent cannot be read")
}

fn files_of(info: &ValidatedTorrentMetaV1Info<ByteBufOwned>) -> Vec<DebridFile> {
    let file = |(n, path, size): (usize, String, u64)| DebridFile {
        id: n.to_string(),
        playable: is_video_name(&path),
        path: path.replace('\\', "/"),
        size,
    };
    let files = info.iter_file_details().enumerate();
    files
        .map(|(n, f)| file((n, f.filename.to_string(), f.len)))
        .collect()
}

/// Whether each file is written in the folder of the torrent: on Windows, `C:name` is elsewhere.
fn stays_inside(info: &ValidatedTorrentMetaV1Info<ByteBufOwned>) -> bool {
    let plain = |part: &str| {
        let mut parts = Path::new(part).components();
        matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
    };
    let mut files = info.iter_file_details();
    files.all(|file| file.filename.iter_components().all(|part| plain(&part)))
}

fn choose(files: &[DebridFile], want: &Want) -> Result<(usize, DebridFile)> {
    let chosen = find_file(files, want)?.clone();
    let place = chosen.id.parse().map_err(broken)?;
    Ok((place, chosen))
}

/// An addon must not make us knock at the doors of the home network.
fn is_reachable(tracker: &str) -> bool {
    let Ok(url) = Url::parse(tracker) else {
        return false;
    };
    matches!(url.scheme(), "udp" | "http" | "https")
        && match url.host() {
            // Of a `udp:` address, only the text is known.
            Some(Host::Domain(name)) => match name.trim_matches(['[', ']']).parse() {
                Ok(ip) => is_public(ip),
                Err(_) => {
                    let name = name.to_lowercase();
                    let inside = [".local", ".internal", ".lan", ".home", ".localhost"];
                    name.contains('.') && !inside.iter().any(|end| name.ends_with(end))
                }
            },
            Some(Host::Ipv4(ip)) => is_public(ip.into()),
            Some(Host::Ipv6(ip)) => is_public(ip.into()),
            None => false,
        }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::playback::play::{PlayRequest, Session};
    use crate::storage::secret::Vault;

    async fn core(folder: &tempfile::TempDir, people: Vec<SocketAddr>) -> Core {
        let vault = Vault::from_key(&[9; 32]);
        let mut core = Core::open(folder.path(), vault).await.unwrap();
        core.tuning.meeting = Meeting::Only(people);
        core.tuning.min_video = 1000;
        core
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_is_looked_for_in_the_home_network() {
        let folder = tempfile::tempdir().unwrap();
        let engine = core(&folder, vec![]).await.engine().await.unwrap();
        let home = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // As a tracker that lies would say.
        let options = AddTorrentOptions {
            list_only: true,
            initial_peers: Some(vec![home.local_addr().unwrap()]),
            ..AddTorrentOptions::default()
        };
        let torrent = AddTorrent::from_url("0123456789abcdef0123456789abcdef01234567");
        tokio::select! {
            listed = engine.add_torrent(torrent, Some(options)) => assert!(listed.is_err()),
            _ = home.accept() => panic!("somebody came"),
        }
    }

    fn episode(n: u32) -> Want {
        Want {
            season: Some(1),
            episode: Some(n),
            ..Want::default()
        }
    }

    /// Somebody watches this episode of this torrent.
    fn watch(core: &Core, hash: &str, n: u32, link: Link) {
        let mut candidate = crate::playback::rank::tests::candidate("Show.S01");
        candidate.target = Target::Torrent {
            hash: hash.to_owned(),
            file_idx: None,
            trackers: vec![],
        };
        let session = Session {
            id: "watching".to_owned(),
            request: PlayRequest::new("series", "tt9:1:1"),
            candidate,
            want: episode(n),
            link: tokio::sync::Mutex::new(link),
            window: Mutex::default(),
            used: Mutex::new(Instant::now()),
            place: Mutex::default(),
            next_asked: false.into(),
            chapters: Mutex::default(),
            lines: tokio::sync::OnceCell::new(),
            timing: Mutex::default(),
        };
        lock(&core.sessions).insert(session.id.clone(), Arc::new(session));
    }

    /// Four episodes that somebody gives.
    async fn share_a_season() -> (tempfile::TempDir, Arc<Engine>, Torrent) {
        let given = tempfile::tempdir().unwrap();
        let season = given.path().join("season");
        std::fs::create_dir(&season).unwrap();
        for n in 1..=4 {
            let video = vec![n; 1_000_000];
            std::fs::write(season.join(format!("Show.S01E0{n}.mkv")), video).unwrap();
        }
        let options = SessionOptions {
            listen: Some(librqbit::ListenerOptions {
                listen_addr: "127.0.0.1:0".parse().unwrap(),
                ..librqbit::ListenerOptions::default()
            }),
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            ..SessionOptions::default()
        };
        let sharer = Engine::new_with_opts(given.path().to_owned(), options);
        let sharer = sharer.await.unwrap();
        // Smaller than an episode: receiving one does not bring the next.
        let pieces = librqbit::CreateTorrentOptions {
            piece_length: Some(64 * 1024),
            ..librqbit::CreateTorrentOptions::default()
        };
        let shared = sharer.create_and_serve_torrent(&season, pieces);
        let hash = shared.await.ok().unwrap().0.info_hash().as_string();
        let torrent = Torrent {
            hash,
            trackers: vec![],
        };
        (given, sharer, torrent)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_video_already_received_plays_after_a_restart_without_anybody() {
        let (_given, sharer, torrent) = share_a_season().await;
        let folder = tempfile::tempdir().unwrap();
        let first = core(&folder, vec![sharer.listen_addr().unwrap()]).await;
        let read = async |core: &Core, n: u32| {
            let link = core.open_shared(&torrent, &episode(n)).await?;
            let parts = core.shared_from(link.shared.as_ref().unwrap(), 0).await?;
            let parts: Vec<_> = parts.collect().await;
            Ok::<_, Error>(
                parts
                    .into_iter()
                    .map(|part| part.unwrap().len())
                    .sum::<usize>(),
            )
        };
        assert_eq!(read(&first, 1).await.unwrap(), 1_000_000);
        first.leave_people().await;
        first.db.close().await;
        sharer.stop().await;
        // Left by a version that remembered nothing.
        let lost = folder
            .path()
            .join(FOLDER)
            .join("0123456789abcdef0123456789abcdef01234567");
        std::fs::create_dir_all(&lost).unwrap();

        let mut again = core(&folder, vec![]).await;
        again.tuning.lease = Duration::ZERO;
        assert_eq!(
            read(&again, 1).await.unwrap(),
            1_000_000,
            "nobody gives it any more"
        );
        assert!(!lost.exists());
        assert!(again.kept_videos().await.bytes >= 1_000_000);
        again.tidy_torrents(0).await;
        assert!(
            again.kept_videos().await.bytes >= 1_000_000,
            "the settings keep it"
        );
        let nothing = BTreeMap::from([(KEEP_VIDEOS.to_owned(), serde_json::json!(0))]);
        again.change_settings(&nothing).await.unwrap();
        again.tidy_torrents(0).await;
        assert_eq!(again.kept_videos().await.bytes, 0);
        again.leave_people().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_season_keeps_only_the_episodes_being_watched() {
        let (_given, sharer, torrent) = share_a_season().await;
        let hash = torrent.hash.clone();
        let folder = tempfile::tempdir().unwrap();
        let mut core = core(&folder, vec![sharer.listen_addr().unwrap()]).await;
        core.tuning.spare = 0;
        let asked = |link: &Link| {
            let shared = link.shared.as_ref().unwrap();
            shared.torrent.only_files().unwrap().len()
        };
        core.open_shared(&torrent, &episode(1)).await.unwrap();
        let second = core.open_shared(&torrent, &episode(2)).await.unwrap();
        assert_eq!(asked(&second), 1, "the first one was left");
        watch(&core, &hash, 2, second);
        let third = core.open_shared(&torrent, &episode(3)).await.unwrap();
        assert_eq!(asked(&third), 2, "the second one is being watched");
        let all = core.shared_from(third.shared.as_ref().unwrap(), 0).await;
        all.unwrap()
            .for_each(async |part| drop(part.unwrap()))
            .await;

        let mut full = core.clone();
        full.tuning.spare = u64::MAX;
        let engine = core.engine().await.unwrap();
        core.pace(Some(CALM)).await;
        core.hurry("watching").await;
        let limit = engine.ratelimits.get_download_bps();
        assert_eq!(limit, None, "the picture waits: full speed");
        let there = || engine.get(TorrentIdOrHash::Hash(hash.parse().unwrap()));
        let refused = full.open_shared(&torrent, &episode(4)).await;
        assert_eq!(refused.unwrap_err().code, Code::StorageFull);
        assert!(there().is_some(), "somebody watches it");
        assert_eq!(full.room_to_make(), 0);
        lock(&core.sessions).clear();
        assert!(full.room_to_make() >= 1_000_000, "nobody any more");
        let refused = full.open_shared(&torrent, &episode(4)).await;
        assert_eq!(refused.unwrap_err().code, Code::StorageFull);
        assert!(there().is_none(), "the episodes left gave their room back");
        let last = core.open_shared(&torrent, &episode(4)).await.unwrap();
        assert_eq!(asked(&last), 1);
        // Files still open would stay on the disk after the test.
        let hash = TorrentIdOrHash::Hash(hash.parse().unwrap());
        engine.delete(hash, true).await.unwrap();
    }

    #[test]
    fn everything_is_asked_only_while_the_user_waits() {
        let beat = |at_ms, position_ms, state| Beat {
            n: 1,
            at_ms,
            position_ms,
            duration_ms: 6_000_000,
            state,
            speed: 1.,
            touched: false,
        };
        let (playing, paused) = (PlayerState::Playing, PlayerState::Paused);
        let place = |state| Place {
            beat: beat(10_000, 60_000, state),
            hurried: Instant::now(),
        };
        assert!(!place(playing).waits(&beat(20_000, 70_000, playing)));
        assert!(!place(playing).waits(&beat(20_000, 62_000, paused)));
        assert!(!place(paused).waits(&beat(90_000, 60_000, playing)));
        assert!(
            place(playing).waits(&beat(11_000, 900_000, playing)),
            "a jump"
        );
        assert!(
            place(playing).waits(&beat(20_000, 5_000, playing)),
            "a jump back"
        );
        assert!(
            place(playing).waits(&beat(20_000, 61_000, playing)),
            "stands still"
        );

        // 100 minutes: 1 GB is calm, 60 GB needs 10 MB each second.
        assert_eq!(needed(1_000_000_000, &beat(0, 0, playing)), CALM);
        assert_eq!(needed(60_000_000_000, &beat(0, 0, playing)), 20_000_000);
    }

    /// On Windows, `C:name` is in the current folder of that disk.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_writes_only_in_its_folder() {
        let (_given, sharer, torrent) = share_a_season().await;
        let known = sharer.get(TorrentIdOrHash::Hash(torrent.hash.parse().unwrap()));
        let good = known.unwrap().with_metadata(|m| m.torrent_bytes.to_vec());
        let good = good.unwrap();
        let name = b"Show.S01E02";
        let at = good.windows(name.len()).position(|part| part == name);
        let mut bad = good.clone();
        bad[at.unwrap() + 1] = b':';
        for (bytes, inside) in [(good, true), (bad, false)] {
            let options = AddTorrentOptions {
                list_only: true,
                ..AddTorrentOptions::default()
            };
            let listed = sharer.add_torrent(AddTorrent::from_bytes(bytes), Some(options));
            let AddTorrentResponse::ListOnly(listed) = listed.await.unwrap() else {
                panic!("only listed");
            };
            assert_eq!(stays_inside(&listed.info), inside);
        }
    }

    #[test]
    fn trackers_of_the_home_network_are_left_out() {
        for (tracker, reachable) in [
            ("udp://tracker.example.org:1337/announce", true),
            ("https://tracker.example.org/announce", true),
            ("udp://8.8.8.8:80", true),
            ("udp://192.168.1.1:80", false),
            ("http://127.0.0.1/announce", false),
            ("udp://[::1]:80", false),
            ("http://169.254.169.254/latest", false),
            ("http://router/announce", false),
            ("http://nas.local/announce", false),
            ("file:///etc/passwd", false),
            ("nothing", false),
        ] {
            assert_eq!(is_reachable(tracker), reachable, "{tracker}");
        }
    }
}
