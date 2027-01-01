//! The backend, inside this program: the pages call it directly. Its HTTP server also runs, on this
//! computer only, because the video player reads through it.

use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use film_core::Core;
use film_core::error::{Code, Error, Result};
use film_core::events::Event;
use film_core::playback::play::PlayRequest;
use film_core::storage::secret::Vault;
use gpui_kit::*;
use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::disks;
use crate::shell;
use crate::words;

/// What the user did last is written before the program ends, but it never hangs.
const LAST_WORDS: Duration = Duration::from_secs(3);
const LAST_READS: Duration = Duration::from_millis(200);

pub struct Engine {
    pub core: Core,
    pub folder: PathBuf,
    /// Such as `http://127.0.0.1:51234`.
    address: String,
    runtime: Runtime,
    writes: TaskTracker,
    stop: CancellationToken,
    server: Mutex<Option<JoinHandle<Result<()>>>>,
    _alone: File,
}

impl Engine {
    pub fn start() -> Result<Arc<Self>> {
        let runtime = Runtime::new()
            .map_err(|e| Error::new(Code::Internal, format!("cannot start the threads: {e}")))?;
        let folder = data_folder()?;
        std::fs::create_dir_all(&folder)
            .map_err(|e| Error::invalid(format!("{}: {e}", folder.display())))?;
        // KK closed a moment ago may still be letting its files go.
        let begun = Instant::now();
        let alone = loop {
            match film_server::alone(&folder) {
                Err(_) if begun.elapsed() < LAST_WORDS * 2 => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                lock => break lock?,
            }
        };
        let stop = CancellationToken::new();
        let (core, address, server) = runtime.block_on(async {
            let core = Core::open(&folder, Vault::open(&folder)?).await?;
            disks::settle(&core, &folder).await;
            let listener = film_server::bind(([127, 0, 0, 1], 0).into(), false).await?;
            let address = listener
                .local_addr()
                .map_err(|e| Error::invalid(format!("local address: {e}")))?;
            let serving = film_server::serve(listener, core.clone(), Vec::new(), stop.clone());
            Ok::<_, Error>((core, format!("http://{address}"), tokio::spawn(serving)))
        })?;
        Ok(Arc::new(Self {
            core,
            folder,
            address,
            runtime,
            writes: TaskTracker::new(),
            stop,
            server: Mutex::new(Some(server)),
            _alone: alone,
        }))
    }

    /// For the player: the addresses of the backend are relative to it.
    pub fn address_of(&self, url: &str) -> String {
        if url.starts_with('/') {
            format!("{}{url}", self.address)
        } else {
            url.to_owned()
        }
    }

    /// On the threads of the backend, where its functions must run.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.runtime.spawn(work)
    }

    /// Stops the interface until it is done: only while starting.
    pub fn wait<T>(&self, work: impl Future<Output = T>) -> T {
        self.runtime.block_on(work)
    }

    /// Something that must be finished before the program ends.
    pub fn write<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.writes.spawn_on(work, self.runtime.handle())
    }

    pub fn finish(&self) {
        let server = self
            .server
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.writes.close();
        self.runtime.block_on(async {
            let _ = tokio::time::timeout(LAST_WORDS, self.writes.wait()).await;
            crate::mark("written");
            self.stop.cancel();
            // A video still being read would hold the server for long: the data is what matters.
            if let Some(server) = server {
                let _ = tokio::time::timeout(LAST_READS, server).await;
            }
            let _ = tokio::time::timeout(LAST_WORDS, self.core.db.close()).await;
        });
    }
}

fn data_folder() -> Result<PathBuf> {
    std::env::var_os("FILM_DATA_DIR")
        .map(PathBuf::from)
        .or_else(film_server::usual_folder)
        .ok_or_else(|| Error::invalid("no folder for the data"))
}

/// The last good backup takes the place of a damaged database. Only when the engine did not start.
pub fn recover() -> Result<()> {
    let folder = data_folder()?;
    let runtime = Runtime::new()
        .map_err(|e| Error::new(Code::Internal, format!("cannot start the threads: {e}")))?;
    let now = chrono::Utc::now().timestamp_millis();
    runtime.block_on(film_core::storage::db::recover(&folder, now))?;
    Ok(())
}

struct Running(Arc<Engine>);
impl Global for Running {}

/// What changed in the backend, for the pages that show it.
pub struct Changes;
impl EventEmitter<Event> for Changes {}

struct Listening(Entity<Changes>);
impl Global for Listening {}

pub fn init(engine: Arc<Engine>, cx: &mut App) {
    let mut events = engine.core.events.subscribe();
    cx.set_global(Running(engine));
    let changes = cx.new(|_| Changes);
    cx.set_global(Listening(changes.clone()));
    cx.spawn(async move |cx| {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => Event::Resync,
                Err(RecvError::Closed) => return,
            };
            changes.update(cx, |_, cx| cx.emit(event));
        }
    })
    .detach();
}

pub fn engine(cx: &App) -> Arc<Engine> {
    cx.global::<Running>().0.clone()
}

pub fn on_change<V: 'static>(
    cx: &mut Context<V>,
    mut react: impl FnMut(&mut V, &Event, &mut Context<V>) + 'static,
) -> Subscription {
    let changes = cx.global::<Listening>().0.clone();
    cx.subscribe(&changes, move |this, _, event, cx| react(this, event, cx))
}

/// Asks the backend, then gives the answer to `done`. Dropping the task forgets the answer: a page
/// keeps its last task, so an older answer never replaces a newer one.
pub fn ask<V: 'static, T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
    cx: &mut Context<V>,
    work: impl FnOnce(Core) -> F,
    done: impl FnOnce(&mut V, Result<T>, &mut Context<V>) + 'static,
) -> Task<()> {
    let engine = engine(cx);
    let answer = engine.spawn(work(engine.core.clone()));
    cx.spawn(async move |this, cx| {
        let answer = answer.await.unwrap_or_else(|e| Err(broken(&e)));
        let _ = this.update(cx, |this, cx| {
            done(this, answer, cx);
            cx.notify();
        });
    })
}

/// Finds and opens the best version of a video that may be played soon. Nothing found: Play says it.
pub fn get_ready(request: PlayRequest, cx: &App) {
    let engine = engine(cx);
    let core = engine.core.clone();
    engine.spawn(async move { core.get_ready(&request).await });
}

/// Changes something in the backend. The pages that show it are told by its events; a failure is
/// said to the user.
pub fn tell<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
    cx: &mut App,
    work: impl FnOnce(Core) -> F,
) {
    let engine = engine(cx);
    let answer = engine.write(work(engine.core.clone()));
    cx.spawn(async move |cx| {
        if let Err(error) = answer.await.unwrap_or_else(|e| Err(broken(&e))) {
            cx.update(|cx| shell::say(cx, words::error(&error)));
        }
    })
    .detach();
}

fn broken(error: &tokio::task::JoinError) -> Error {
    Error::new(Code::Internal, format!("a task broke: {error}"))
}

/// An answer on its way.
#[derive(Default)]
pub enum Loaded<T> {
    #[default]
    Waiting,
    Ready(T),
    Failed(Error),
}

impl<T> Loaded<T> {
    /// What was on screen stays there when it cannot be refreshed.
    pub fn settle(&mut self, answer: Result<T>) {
        match (answer, &self) {
            (Ok(value), _) => *self = Self::Ready(value),
            (Err(_), Self::Ready(_)) => {}
            (Err(error), _) => *self = Self::Failed(error),
        }
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }
}
