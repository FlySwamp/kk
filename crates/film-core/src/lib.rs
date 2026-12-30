//! All the logic of the app. No incoming HTTP and nothing about display.

pub mod catalog;
pub mod error;
pub mod events;
pub mod network;
pub mod playback;
pub mod services;
pub mod sport;
pub mod storage;
pub mod user;
pub mod watching;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::Instant;
use url::Url;

use crate::error::{Code, Result};
use crate::events::Events;
use crate::network::client::Net;
use crate::services::accounts::Provider;
use crate::storage::db::Db;
use crate::storage::memory::{Changes, Memory};
use crate::storage::secret::{Secret, Vault};

/// Everything the app needs, shared by all requests.
#[derive(Debug, Clone)]
pub struct Core {
    pub db: Db,
    pub vault: Vault,
    pub net: Net,
    pub events: Events,
    /// Addons whose last request failed.
    problems: Arc<Mutex<HashMap<String, Code>>>,
    /// Cache entries being fetched again.
    refreshing: Arc<Mutex<HashSet<String>>>,
    /// Searches for sources, by type and video.
    hunts: Arc<Mutex<playback::sources::Hunts>>,
    account_problems: Arc<Mutex<HashMap<Provider, (Code, Instant)>>>,
    /// Links already opened, by source and episode.
    links: Arc<Mutex<HashMap<String, playback::play::Link>>>,
    recent_plays: Arc<Mutex<HashMap<String, (Instant, playback::play::Playback)>>>,
    sessions: Arc<Mutex<HashMap<String, Arc<playback::play::Session>>>>,
    /// Sources found for the next episodes, by type and video.
    prepared: Arc<Mutex<Prepared>>,
    people: Arc<playback::people::People>,
    /// When to look again for new episodes, by type and series.
    release_checks: Arc<Mutex<HashMap<(String, String), i64>>>,
    gates: Gates,
    /// Grows when an addon or an account changes: work begun before is then out of date.
    changes: Changes,
    /// Grows with each message of a player.
    beats: Changes,
    memory: Arc<Memory>,
    index: Arc<watching::doings::Index>,
    pub tuning: Tuning,
}

/// Waiting times and addresses. Tests change them.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// For one addon to list its sources: some search the web on demand.
    pub sources: Duration,
    /// To know which torrents are ready.
    ready: Duration,
    pub torbox: Url,
    pub realdebrid: Url,
    pub premiumize: Url,
    pub alldebrid: Url,
    pub introdb: Url,
    pub aniskip: Url,
    /// Matches the ids of anime between sites.
    pub anime_ids: Url,
    /// Every entry of the anime sites, with the series it is a season of.
    pub anime_list: Url,
    /// Which movies make a saga.
    pub wikidata: Url,
    pub tmdb: Url,
    pub stremio: Url,
    /// Bytes. Anything smaller is a clip that explains a failure, not a movie.
    pub min_video: u64,
    pub meeting: playback::people::Meeting,
    /// A torrent just opened is not left alone before this: its playback is about to start.
    pub lease: Duration,
    /// Bytes of the disk that torrents never fill: the computer needs some room to work.
    pub spare: u64,
    pub sport: sport::Sources,
}

impl Tuning {
    pub(crate) fn address(&self, provider: Provider) -> &Url {
        match provider {
            Provider::Torbox => &self.torbox,
            Provider::RealDebrid => &self.realdebrid,
            Provider::Premiumize => &self.premiumize,
            Provider::AllDebrid => &self.alldebrid,
            Provider::Tmdb => &self.tmdb,
        }
    }
}

impl Default for Tuning {
    #[allow(clippy::expect_used)] // constants, read once at startup
    fn default() -> Self {
        Self {
            sources: Duration::from_secs(20),
            ready: Duration::from_secs(4),
            torbox: Url::parse("https://api.torbox.app/").expect("constant address"),
            realdebrid: Url::parse("https://api.real-debrid.com/").expect("constant address"),
            premiumize: Url::parse("https://www.premiumize.me/").expect("constant address"),
            alldebrid: Url::parse("https://api.alldebrid.com/").expect("constant address"),
            introdb: Url::parse("https://api.introdb.app/").expect("constant address"),
            aniskip: Url::parse("https://api.aniskip.com/").expect("constant address"),
            anime_ids: Url::parse("https://arm.haglund.dev/").expect("constant address"),
            anime_list: Url::parse(
                "https://raw.githubusercontent.com/Fribb/anime-lists/master/anime-list-mini.json",
            )
            .expect("constant address"),
            wikidata: Url::parse("https://query.wikidata.org/sparql").expect("constant address"),
            tmdb: Url::parse("https://api.themoviedb.org/").expect("constant address"),
            stremio: Url::parse("https://api.strem.io/").expect("constant address"),
            min_video: 5_000_000,
            meeting: playback::people::Meeting::default(),
            lease: Duration::from_secs(20),
            spare: 2_000_000_000,
            sport: sport::Sources::default(),
        }
    }
}

impl Core {
    pub async fn open(dir: &Path, vault: Vault) -> Result<Self> {
        let net = Net::new()?;
        network::stremio::StremioEnv::install(&net);
        let core = Self {
            db: Db::open(dir).await?,
            vault,
            net,
            events: Events::default(),
            problems: Arc::default(),
            refreshing: Arc::default(),
            hunts: Arc::default(),
            account_problems: Arc::default(),
            links: Arc::default(),
            recent_plays: Arc::default(),
            sessions: Arc::default(),
            prepared: Arc::default(),
            people: Arc::default(),
            release_checks: Arc::default(),
            gates: Gates::default(),
            changes: Changes::default(),
            beats: Changes::default(),
            memory: Arc::default(),
            index: Arc::default(),
            tuning: Tuning::default(),
        };
        // Fails right away when the master key is not the one this database was made with.
        core.access_token().await?;
        Ok(core)
    }

    /// An addon or an account changed: forgets the searches and the links that depend on it.
    fn start_over(&self) {
        self.changes.add();
        lock(&self.hunts).clear();
        lock(&self.links).clear();
        lock(&self.prepared).clear();
    }

    /// The token interfaces must send. Created the first time.
    pub async fn access_token(&self) -> Result<Secret> {
        const NAME: &str = "access_token";
        if let Some(token) = self.state(NAME).await? {
            return Ok(token);
        }
        let token = Secret::new(random_id() + &random_id());
        self.set_state(NAME, &token).await?;
        Ok(token)
    }

    /// Small values the app keeps for itself, encrypted.
    async fn state(&self, name: &str) -> Result<Option<Secret>> {
        let sealed: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT value_sealed FROM app_state WHERE key = ?")
                .bind(name)
                .fetch_optional(self.db.reader())
                .await?;
        sealed
            .map(|blob| self.vault.unseal_text(&format!("app_state:{name}"), &blob))
            .transpose()
    }

    async fn set_state(&self, name: &str, value: &Secret) -> Result<()> {
        let sealed = self
            .vault
            .seal(&format!("app_state:{name}"), value.expose().as_bytes())?;
        sqlx::query("INSERT OR REPLACE INTO app_state (key, value_sealed) VALUES (?, ?)")
            .bind(name)
            .bind(sealed)
            .execute(self.db.writer())
            .await?;
        Ok(())
    }
}

type Prepared = HashMap<(String, String), (Instant, playback::sources::Candidate)>;
type Gate = tokio::sync::Mutex<()>;

/// Lets the same thing be done by one request at a time: the second one waits for the first.
#[derive(Debug, Clone, Default)]
pub struct Gates(Arc<Mutex<HashMap<String, Weak<Gate>>>>);

impl Gates {
    pub fn get(&self, name: &str) -> Arc<Gate> {
        let mut gates = lock(&self.0);
        gates.retain(|_, gate| gate.strong_count() > 0);
        let gate = gates.get(name).and_then(Weak::upgrade).unwrap_or_default();
        gates.insert(name.to_owned(), Arc::downgrade(&gate));
        gate
    }
}

/// 128 random bits.
pub fn random_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// Unix time in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A panic elsewhere does not make the data of a lock unusable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
