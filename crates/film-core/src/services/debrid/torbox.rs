// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridProviderApis.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridApiClients.kt

//! TorBox, from its official description: https://api.torbox.app/openapi.json (2026-12-27).
//! Unlike Nuvio, torrents are added with `add_only_if_cached`: a download never starts by surprise.

use std::collections::{HashMap, HashSet};

use reqwest::Method;
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::Core;
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Reply};
use crate::services::accounts::{Provider, Subscription};
use crate::services::debrid::select::{DebridFile, Want, is_video_name};
use crate::services::debrid::{
    JUST_ADDED_MS, Torrent, Unlocked, authorized, find_file, parse_time, server_time, video,
    warn_if_kept,
};
use crate::storage::secret::Secret;

#[derive(Deserialize)]
struct Envelope<T> {
    error: Option<String>,
    data: Option<T>,
}

#[derive(Deserialize)]
struct User {
    premium_expires_at: Option<String>,
}

#[derive(Deserialize)]
struct Created {
    torrent_id: i64,
    details: Option<Item>,
}

#[derive(Deserialize)]
struct Item {
    created_at: Option<String>,
    files: Option<Vec<File>>,
}

#[derive(Deserialize)]
struct File {
    id: i64,
    name: Option<String>,
    short_name: Option<String>,
    absolute_path: Option<String>,
    mimetype: Option<String>,
    size: Option<u64>,
}

/// Is the key good, and until when.
pub async fn check(core: &Core, key: &Secret) -> Result<Subscription> {
    let (user, _): (User, _) = send(core, key, call(core, Method::GET, "user/me")?).await?;
    Ok(Subscription {
        expires_at: user.premium_expires_at.as_deref().and_then(parse_time),
    })
}

pub async fn ready(core: &Core, key: &Secret, hashes: &[String]) -> Result<HashSet<String>> {
    if hashes.is_empty() {
        return Ok(HashSet::new());
    }
    let mut call = call(core, Method::POST, "torrents/checkcached?format=object")?;
    call.repeatable = true;
    set_json(&mut call, &json!({ "hashes": hashes }))?;
    let found: HashMap<String, Value> = match send(core, key, call).await {
        Ok((found, _)) => found,
        // "None of them" is sometimes told with an empty `data`.
        Err(error) if error.code == Code::NotFound => HashMap::new(),
        Err(error) => return Err(error),
    };
    Ok(found.into_keys().map(|hash| hash.to_lowercase()).collect())
}

pub async fn unlock(core: &Core, key: &Secret, torrent: &Torrent, want: &Want) -> Result<Unlocked> {
    let mut create = call(core, Method::POST, "torrents/createtorrent")?;
    // Adding the same torrent again gives the same one.
    create.repeatable = true;
    set_form(
        &mut create,
        &[
            ("magnet", &torrent.magnet()),
            ("add_only_if_cached", "true"),
            ("details", "true"),
            ("allow_zip", "false"),
        ],
    )?;
    let (created, asked_at): (Created, _) = send(core, key, create).await?;
    let id = created.torrent_id;
    let (result, added_at) = open(core, key, id, created.details, want).await;
    // Leave the account as we found it, but never touch what the user put there.
    let ours = added_at
        .zip(asked_at)
        .is_some_and(|(added, asked)| (asked - added).abs() < JUST_ADDED_MS);
    match result {
        Ok(unlocked) => Ok(Unlocked {
            added: ours.then(|| id.to_string()),
            ..unlocked
        }),
        Err(error) => {
            if ours {
                warn_if_kept(delete(core, key, id).await);
            }
            Err(error)
        }
    }
}

/// Also tells when the torrent entered the account.
async fn open(
    core: &Core,
    key: &Secret,
    id: i64,
    details: Option<Item>,
    want: &Want,
) -> (Result<Unlocked>, Option<i64>) {
    let item = match details {
        Some(item) if item.files.as_ref().is_some_and(|f| !f.is_empty()) => item,
        _ => {
            let path = format!("torrents/myitem?id={id}&bypass_cache=true");
            let item = async { send(core, key, call(core, Method::GET, &path)?).await };
            match item.await {
                Ok((item, _)) => item,
                Err(error) => return (Err(error), None),
            }
        }
    };
    let added_at = item.created_at.as_deref().and_then(parse_time);
    let link = async {
        let files: Vec<_> = item
            .files
            .unwrap_or_default()
            .into_iter()
            .map(DebridFile::from)
            .collect();
        let file = find_file(&files, want)?;
        let mut request = call(core, Method::GET, "torrents/requestdl")?;
        // The only endpoint that wants the key in its address.
        request
            .url
            .query_pairs_mut()
            .append_pair("token", key.expose())
            .append_pair("torrent_id", &id.to_string())
            .append_pair("file_id", &file.id);
        let (link, _): (String, _) = send(core, key, request).await?;
        video(Provider::Torbox, &link, &file.path, file.size)
    };
    (link.await, added_at)
}

pub async fn delete(core: &Core, key: &Secret, id: i64) -> Result<()> {
    let mut control = call(core, Method::POST, "torrents/controltorrent")?;
    set_json(
        &mut control,
        &json!({"operation": "delete", "torrent_id": id}),
    )?;
    let reply = authorized(core, key, control).await?;
    explain::<Value>(&reply).map(|_| ())
}

impl From<File> for DebridFile {
    fn from(file: File) -> Self {
        let path = [file.name, file.short_name, file.absolute_path]
            .into_iter()
            .flatten()
            .find(|name| !name.trim().is_empty())
            .unwrap_or_default();
        let video = file
            .mimetype
            .is_some_and(|m| m.to_lowercase().starts_with("video/"));
        Self {
            id: file.id.to_string(),
            playable: video || is_video_name(&path),
            path,
            size: file.size.unwrap_or(0),
        }
    }
}

fn call(core: &Core, method: Method, path: &str) -> Result<Call> {
    let url = core
        .tuning
        .torbox
        .join("v1/api/")
        .and_then(|base| base.join(path));
    let mut call = Call::new(
        method,
        url.map_err(|_| Error::invalid("address of TorBox"))?,
    );
    call.final_answer =
        |reply| envelope(reply).is_some_and(|code| code != Code::UpstreamRateLimited);
    Ok(call)
}

/// Sends, and also gives the time of the answer on their clock.
async fn send<T: DeserializeOwned>(
    core: &Core,
    key: &Secret,
    call: Call,
) -> Result<(T, Option<i64>)> {
    let reply = authorized(core, key, call).await?;
    let time = server_time(&reply);
    let data = explain(&reply)?.ok_or_else(|| Error::not_found("data at TorBox"))?;
    Ok((data, time))
}

fn explain<T: DeserializeOwned>(reply: &Reply) -> Result<Option<T>> {
    if reply.status.is_success() {
        return Ok(reply.json::<Envelope<T>>()?.data);
    }
    match envelope(reply) {
        Some(code) => {
            let mut error = Error::new(code, format!("TorBox answered {}", reply.status.as_u16()));
            error.retryable &= !reply.status.is_client_error() || code == Code::UpstreamRateLimited;
            Err(error)
        }
        None => Err(match reply.clone().ok() {
            Err(error) => error,
            Ok(_) => Error::new(Code::UpstreamInvalid, "unexpected answer of TorBox"),
        }),
    }
}

/// The meaning of their error codes: https://api-docs.torbox.app/docs/errors
/// `None` when the failure is on their side and may pass.
fn envelope(reply: &Reply) -> Option<Code> {
    if reply.status.is_success() {
        return None;
    }
    let error = serde_json::from_slice::<Envelope<Value>>(&reply.body)
        .ok()?
        .error?;
    Some(match error.as_str() {
        "NO_AUTH" | "BAD_TOKEN" | "AUTH_ERROR" => Code::AccountKeyInvalid,
        "PLAN_RESTRICTED_FEATURE" | "UPGRADE_REQUIRED" => Code::AccountPlanInsufficient,
        "MONTHLY_LIMIT"
        | "COOLDOWN_LIMIT"
        | "ACTIVE_LIMIT"
        | "DOWNLOAD_LIMIT_REACHED"
        | "DAILY_BANDWIDTH_LIMIT_EXCEEDED" => Code::AccountLimitReached,
        "RATE_LIMIT_EXCEEDED" => Code::UpstreamRateLimited,
        "DOWNLOAD_NOT_CACHED" => Code::NotCached,
        // Too large concerns this torrent: smaller ones still work.
        "ITEM_NOT_ALLOWED" | "BOZO_TORRENT" | "INVALID_HASH" | "DOWNLOAD_TOO_LARGE" => {
            Code::SourceRefused
        }
        "ITEM_NOT_FOUND" | "NOT_OWNER" => Code::NotFound,
        _ if reply.status.is_client_error() => Code::UpstreamError,
        _ => return None,
    })
}

fn set_json(call: &mut Call, body: &Value) -> Result<()> {
    call.headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    call.body = Some(serde_json::to_vec(body)?.into());
    Ok(())
}

fn set_form(call: &mut Call, fields: &[(&str, &str)]) -> Result<()> {
    let boundary = crate::random_id();
    let mut body = String::new();
    for (name, value) in fields {
        body += &format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        );
    }
    body += &format!("--{boundary}--\r\n");
    let kind = HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
        .map_err(|_| Error::new(Code::Internal, "form boundary"))?;
    call.headers.insert(CONTENT_TYPE, kind);
    call.body = Some(body.into());
    Ok(())
}
