//! The HTTP face of `film-core`.

pub mod api;
pub mod error;
mod once;
mod routes;

use std::fs::{File, TryLockError};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::HeaderValue;
use film_core::error::{Code, Error, Result};
use film_core::{Core, Gates};
use tokio::net::TcpListener;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::api::Api;

/// How long the requests in progress may take to finish once asked to stop.
const GRACE: Duration = Duration::from_secs(10);
const CHORES_EVERY: Duration = Duration::from_secs(60 * 60);
/// A player gives news of itself more often than that, even paused.
const PLAYERS_SPEAK: Duration = Duration::from_secs(30);

/// Where the data goes when nobody chooses a folder.
pub fn usual_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    Some(base?.join("film"))
}

/// Held by the backend and by the commands that change the data: a running backend would not
/// see their changes, it keeps what it read in memory.
pub fn alone(folder: &Path) -> Result<File> {
    let path = folder.join("film.lock");
    let lock =
        File::create(&path).map_err(|e| Error::invalid(format!("{}: {e}", path.display())))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => Err(Error::invalid(
            "the backend is already running on this data: stop it first",
        )),
        // Some network drives have no locks.
        Ok(()) | Err(TryLockError::Error(_)) => Ok(lock),
    }
}

pub async fn bind(address: SocketAddr, allow_network: bool) -> Result<TcpListener> {
    if !address.ip().is_loopback() && !allow_network {
        return Err(Error::invalid(format!(
            "{address} can be reached by other devices: add --allow-network if that is what you want"
        )));
    }
    TcpListener::bind(address).await.map_err(|error| {
        let reason = match error.kind() {
            std::io::ErrorKind::AddrInUse => format!(
                "port {} is already used by another program, choose another one with --listen",
                address.port()
            ),
            _ => format!("cannot listen on {address}: {error}"),
        };
        Error::new(Code::Internal, reason)
    })
}

/// Serves until `stop` is cancelled, then lets the requests in progress finish.
pub async fn serve(
    listener: TcpListener,
    core: Core,
    origins: Vec<HeaderValue>,
    stop: CancellationToken,
) -> Result<()> {
    let api = Api {
        token: core.access_token().await?.into(),
        core: core.clone(),
        origins: origins.into(),
        stop: stop.clone(),
        started: Instant::now(),
        gates: Gates::default(),
    };
    let chores = tokio::spawn(chores(core.clone()));
    let outcome = serve_router(listener, api::router(api), stop, GRACE).await;
    chores.abort();
    core.leave_people().await;
    core.db.close().await;
    outcome
}

async fn serve_router(
    listener: TcpListener,
    router: Router,
    stop: CancellationToken,
    grace: Duration,
) -> Result<()> {
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(stop.clone().cancelled_owned())
        .into_future();
    let too_long = async {
        stop.cancelled().await;
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        served = server => served.map_err(|e| Error::new(Code::Internal, format!("server: {e}"))),
        () = too_long => {
            tracing::warn!("some requests did not finish in time");
            Ok(())
        }
    }
}

/// Housekeeping, at the start then every hour.
async fn chores(core: Core) {
    let mut clock = tokio::time::interval(CHORES_EVERY);
    // A PC that slept does not do them once for each hour.
    clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        clock.tick().await;
        match core.db.backup_if_due(film_core::now_ms()).await {
            Ok(Some(_)) => tracing::info!("database backed up"),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "backup failed"),
        }
        if let Err(error) = core.refresh_old_addons().await {
            tracing::warn!(%error, "addon refresh failed");
        }
        if let Err(error) = core.announce_releases(film_core::now_ms()).await {
            tracing::warn!(%error, "new episodes not checked");
        }
        if let Err(error) = core.clean_cache().await {
            tracing::warn!(%error, "cache cleaning failed");
        }
        // The PC may have just woken up: the film on screen says first that somebody watches it.
        tokio::time::sleep(PLAYERS_SPEAK).await;
        core.tidy_torrents(0).await;
        if let Err(error) = core.clean_viewings(film_core::now_ms()).await {
            tracing::warn!(%error, "cleaning failed");
        }
        if let Err(error) = core.forget_old_answers(film_core::now_ms()).await {
            tracing::warn!(%error, "cleaning failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::routing::get;

    use super::*;

    /// Stops the server while a request that lasts `work` is in progress.
    async fn stop_during(work: Duration, grace: Duration) -> (Option<String>, Duration) {
        let listener = bind("127.0.0.1:0".parse().unwrap(), false).await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let slow = async move || {
            tokio::time::sleep(work).await;
            "finished"
        };
        let stop = CancellationToken::new();
        let server = tokio::spawn(serve_router(
            listener,
            Router::new().route("/", get(slow)),
            stop.clone(),
            grace,
        ));
        let request = tokio::spawn(async move { reqwest::get(url).await?.text().await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let start = Instant::now();
        stop.cancel();
        server.await.unwrap().unwrap();
        let took = start.elapsed();
        let answer = tokio::time::timeout(Duration::from_millis(500), request).await;
        (answer.ok().and_then(|r| r.unwrap().ok()), took)
    }

    #[tokio::test]
    async fn stopping_lets_a_request_finish() {
        let (answer, _) = stop_during(Duration::from_millis(600), GRACE).await;
        assert_eq!(answer.as_deref(), Some("finished"));
    }

    #[tokio::test]
    async fn stopping_does_not_wait_forever() {
        let (answer, took) = stop_during(Duration::from_secs(60), Duration::from_millis(300)).await;
        assert_eq!(answer, None);
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert_eq!(GRACE, Duration::from_secs(10));
    }
}
