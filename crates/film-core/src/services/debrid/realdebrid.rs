// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridProviderApis.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridApiClients.kt

//! Real-Debrid, from https://api.real-debrid.com/ (2026-12-29). It no longer tells which torrents
//! are ready: one is added, and taken back if it is not downloaded at once.

use std::time::Duration;

use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::Core;
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Reply};
use crate::services::accounts::{Provider, Subscription};
use crate::services::debrid::select::{DebridFile, Want, is_video_name};
use crate::services::debrid::{
    Torrent, Unlocked, authorized, find_file, parse_time, request, set_fields, video, warn_if_kept,
};
use crate::storage::secret::Secret;

/// How many times, and how often, a torrent is looked at before it counts as not ready.
const LOOKS: u32 = 6;
const BETWEEN_LOOKS: Duration = Duration::from_millis(500);

#[derive(Deserialize)]
struct User {
    #[serde(rename = "type")]
    kind: Option<String>,
    expiration: Option<String>,
}

#[derive(Deserialize)]
struct Added {
    id: String,
}

#[derive(Deserialize)]
struct Info {
    status: String,
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    links: Vec<String>,
}

#[derive(Deserialize)]
struct File {
    id: i64,
    path: String,
    bytes: Option<u64>,
}

#[derive(Deserialize)]
struct Link {
    filename: Option<String>,
    filesize: Option<u64>,
    download: String,
}

#[derive(Deserialize)]
struct Failure {
    error_code: Option<i64>,
}

pub async fn check(core: &Core, key: &Secret) -> Result<Subscription> {
    let user: User = get(core, key, "user").await?;
    if user.kind.as_deref() != Some("premium") {
        return Err(Error::new(
            Code::AccountPlanInsufficient,
            "the Real-Debrid subscription has ended",
        ));
    }
    Ok(Subscription {
        expires_at: user.expiration.as_deref().and_then(parse_time),
    })
}

// shortcut: each opening adds its own copy to the account, as Nuvio does; look for one already
// there if the copies bother. A request dropped half way leaves its torrent too.
pub async fn unlock(core: &Core, key: &Secret, torrent: &Torrent, want: &Want) -> Result<Unlocked> {
    let mut add = call(core, Method::POST, "torrents/addMagnet")?;
    set_fields(&mut add, &[("magnet", &torrent.magnet())]);
    let added: Added = send(core, key, add).await?.json()?;
    match open(core, key, &added.id, want).await {
        Ok(unlocked) => Ok(Unlocked {
            added: Some(added.id),
            ..unlocked
        }),
        Err(error) => {
            warn_if_kept(delete(core, key, &added.id).await);
            Err(error)
        }
    }
}

async fn open(core: &Core, key: &Secret, id: &str, want: &Want) -> Result<Unlocked> {
    let info = wait(core, key, id, &["waiting_files_selection", "downloaded"]).await?;
    let files: Vec<_> = info.files.into_iter().map(DebridFile::from).collect();
    let file = find_file(&files, want)?;
    let mut select = call(core, Method::POST, &format!("torrents/selectFiles/{id}"))?;
    select.repeatable = true;
    set_fields(&mut select, &[("files", &file.id)]);
    send(core, key, select).await?;
    let info = wait(core, key, id, &["downloaded"]).await?;
    let link = info.links.first().ok_or_else(not_ready)?;
    let mut unrestrict = call(core, Method::POST, "unrestrict/link")?;
    unrestrict.repeatable = true;
    set_fields(&mut unrestrict, &[("link", link)]);
    let link: Link = send(core, key, unrestrict).await?.json()?;
    let name = link.filename.as_deref().unwrap_or(&file.path);
    let size = link.filesize.unwrap_or(file.size);
    video(Provider::RealDebrid, &link.download, name, size)
}

/// Looks at the torrent until it is in one of the wanted states.
async fn wait(core: &Core, key: &Secret, id: &str, wanted: &[&str]) -> Result<Info> {
    for look in 0..LOOKS {
        if look > 0 {
            tokio::time::sleep(BETWEEN_LOOKS).await;
        }
        let info: Info = get(core, key, &format!("torrents/info/{id}")).await?;
        match info.status.as_str() {
            status if wanted.contains(&status) => return Ok(info),
            "magnet_conversion" | "waiting_files_selection" | "queued" => {}
            "magnet_error" | "error" | "virus" | "dead" => {
                return Err(Error::new(
                    Code::SourceRefused,
                    "Real-Debrid cannot read this torrent",
                ));
            }
            _ => break,
        }
    }
    Err(not_ready())
}

fn not_ready() -> Error {
    Error::new(Code::NotCached, "Real-Debrid does not have this torrent")
}

pub async fn delete(core: &Core, key: &Secret, id: &str) -> Result<()> {
    let delete = call(core, Method::DELETE, &format!("torrents/delete/{id}"))?;
    send(core, key, delete).await.map(|_| ())
}

impl From<File> for DebridFile {
    fn from(file: File) -> Self {
        let path = file.path.trim_start_matches('/').to_owned();
        Self {
            id: file.id.to_string(),
            playable: is_video_name(&path),
            path,
            size: file.bytes.unwrap_or(0),
        }
    }
}

fn call(core: &Core, method: Method, path: &str) -> Result<Call> {
    let path = format!("rest/1.0/{path}");
    let mut call = request(&core.tuning.realdebrid, method, &path)?;
    call.final_answer =
        |reply| code_of(reply).is_some_and(|code| code != Code::UpstreamRateLimited);
    Ok(call)
}

async fn get<T: serde::de::DeserializeOwned>(core: &Core, key: &Secret, path: &str) -> Result<T> {
    send(core, key, call(core, Method::GET, path)?)
        .await?
        .json()
}

async fn send(core: &Core, key: &Secret, call: Call) -> Result<Reply> {
    let reply = authorized(core, key, call).await?;
    if reply.status.is_success() {
        return Ok(reply);
    }
    match code_of(&reply) {
        Some(code) => {
            let status = reply.status.as_u16();
            let mut error = Error::new(code, format!("Real-Debrid answered {status}"));
            error.retryable &= !reply.status.is_client_error() || code == Code::UpstreamRateLimited;
            Err(error)
        }
        None => reply.ok(),
    }
}

/// Their numeric error codes. `None` when the failure is on their side and may pass.
fn code_of(reply: &Reply) -> Option<Code> {
    if reply.status.is_success() {
        return None;
    }
    let failure = serde_json::from_slice::<Failure>(&reply.body).ok();
    let number = failure.and_then(|f| f.error_code);
    Some(match (number, reply.status.as_u16()) {
        (Some(5 | 34), _) | (_, 429) => Code::UpstreamRateLimited,
        (Some(8 | 10..=13), _) => Code::AccountKeyInvalid,
        (Some(9 | 14 | 15 | 20), _) => Code::AccountPlanInsufficient,
        (Some(18 | 21 | 22 | 23 | 36), _) => Code::AccountLimitReached,
        // Already downloading in the account: not ready.
        (Some(33), _) => Code::NotCached,
        (Some(16 | 24 | 28 | 29 | 30 | 35), _) => Code::SourceRefused,
        (Some(7), _) => Code::NotFound,
        (_, 401) => Code::AccountKeyInvalid,
        (_, 403) => Code::AccountPlanInsufficient,
        _ if reply.status.is_client_error()
            && serde_json::from_slice::<Value>(&reply.body).is_ok() =>
        {
            Code::UpstreamError
        }
        _ => return None,
    })
}
