//! A real backend on a free port, with its own empty data folder.
#![allow(dead_code, clippy::unwrap_used)]

pub mod debrid;
pub mod fake;
pub mod skips;
pub mod stage;
pub mod stremio;
pub mod tmdb;
pub mod torbox;
pub mod video;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use film_core::Core;
use film_core::playback::people::Meeting;
use film_core::storage::secret::Vault;
use futures::StreamExt;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const ORIGIN: &str = "http://ui.example";

pub struct Backend {
    pub address: SocketAddr,
    pub core: Core,
    pub dir: TempDir,
    pub token: String,
    stop: CancellationToken,
    server: JoinHandle<()>,
}

impl Backend {
    pub async fn start() -> Self {
        Self::start_in(tempfile::tempdir().unwrap()).await
    }

    pub async fn start_with(tune: impl Fn(&mut Core)) -> Self {
        Self::launch(tempfile::tempdir().unwrap(), tune).await
    }

    pub async fn start_in(dir: TempDir) -> Self {
        Self::launch(dir, |_| {}).await
    }

    async fn launch(dir: TempDir, tune: impl Fn(&mut Core)) -> Self {
        let mut core = Core::open(dir.path(), Vault::from_key(&[9; 32]))
            .await
            .unwrap();
        core.tuning.meeting = Meeting::Nowhere;
        tune(&mut core);
        let listener = film_server::bind("127.0.0.1:0".parse().unwrap(), false)
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let origins = vec![ORIGIN.parse().unwrap()];
        let serving = film_server::serve(listener, core.clone(), origins, stop.clone());
        Self {
            token: core.access_token().await.unwrap().expose().to_owned(),
            address,
            core,
            dir,
            stop,
            server: tokio::spawn(async move { serving.await.unwrap() }),
        }
    }

    /// Stops cleanly and starts again on the same data.
    pub async fn restart(self) -> Self {
        self.restart_with(|_| {}).await
    }

    pub async fn restart_with(self, tune: impl Fn(&mut Core)) -> Self {
        Self::launch(self.stop().await, tune).await
    }

    /// Stops cleanly and gives the data folder back.
    pub async fn stop(self) -> TempDir {
        self.stop.cancel();
        self.server.await.unwrap();
        self.dir
    }

    pub fn bare(&self, method: Method, path: &str) -> RequestBuilder {
        Client::new().request(method, format!("http://{}{path}", self.address))
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.bare(method, path).bearer_auth(&self.token)
    }

    pub fn request_get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    pub async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let mut request = self.request(method, path);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Installs an addon.
    pub async fn add(&self, link: &str) -> (StatusCode, Value) {
        let body = serde_json::json!({ "link": link });
        self.call(Method::POST, "/v1/addons", body).await
    }

    /// A GET that must succeed.
    pub async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }
}

/// Memory of this process, as the system counts it.
pub fn memory_mb() -> u64 {
    memory_of_mb(std::process::id())
}

pub fn memory_of_mb(id: u32) -> u64 {
    let id = id.to_string();
    let output = if cfg!(windows) {
        let query = format!("(Get-Process -Id {id}).WorkingSet64");
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &query])
            .output()
    } else {
        std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &id])
            .output()
    };
    let text = String::from_utf8(output.unwrap().stdout).unwrap();
    text.trim().parse::<u64>().unwrap() / if cfg!(windows) { 1024 * 1024 } else { 1024 }
}

/// The real program. It stops with the test, even one that fails.
pub struct Running(pub std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Files, connections and everything else a program keeps open.
pub fn handles_of(id: u32) -> u64 {
    if !cfg!(windows) {
        return std::fs::read_dir(format!("/proc/{id}/fd")).unwrap().count() as u64;
    }
    let query = format!("(Get-Process -Id {id}).HandleCount");
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &query])
        .output();
    let text = String::from_utf8(output.unwrap().stdout).unwrap();
    text.trim().parse().unwrap()
}

/// Every message of an event stream, with its time of arrival.
pub async fn messages(request: RequestBuilder) -> Vec<(Duration, Value)> {
    let start = Instant::now();
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let mut messages = Vec::new();
    while let Some(chunk) = stream.next().await {
        text.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        while let Some((message, rest)) = text.split_once(
            "

",
        ) {
            if let Some(data) = message.strip_prefix("data: ") {
                messages.push((start.elapsed(), serde_json::from_str(data).unwrap()));
            }
            text = rest.to_owned();
        }
    }
    messages
}
