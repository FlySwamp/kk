//! AllDebrid, API v4, from https://docs.alldebrid.com/ (2026-12-29). It no longer tells which
//! torrents are ready before one is added: what is not ready is taken back.

use reqwest::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Core;
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Reply};
use crate::services::accounts::{Provider, Subscription};
use crate::services::debrid::select::{DebridFile, Want, is_video_name};
use crate::services::debrid::{
    JUST_ADDED_MS, Torrent, Unlocked, authorized, find_file, request, server_time, set_fields,
    video, warn_if_kept,
};
use crate::storage::secret::Secret;

/// Their folders can nest: this is far more than a torrent needs.
const MAX_DEPTH: usize = 16;

#[derive(Deserialize)]
struct Envelope<T> {
    status: String,
    data: Option<T>,
    error: Option<Failure>,
}

#[derive(Deserialize)]
struct Failure {
    code: String,
}

#[derive(Deserialize)]
struct Account {
    user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    is_premium: bool,
    /// Seconds.
    premium_until: Option<i64>,
}

#[derive(Deserialize)]
struct Magnets<T> {
    magnets: Vec<T>,
}

#[derive(Deserialize)]
struct Magnet {
    id: Option<i64>,
    #[serde(default)]
    ready: bool,
    error: Option<Failure>,
}

#[derive(Deserialize)]
struct Tree {
    #[serde(default)]
    files: Vec<Node>,
    error: Option<Failure>,
}

/// A folder has `e`, a file has `s` and `l`.
#[derive(Deserialize)]
struct Node {
    n: String,
    s: Option<u64>,
    l: Option<String>,
    e: Option<Vec<Node>>,
}

#[derive(Deserialize)]
struct Link {
    link: String,
    filename: Option<String>,
    filesize: Option<u64>,
}

pub async fn check(core: &Core, key: &Secret) -> Result<Subscription> {
    let call = call(core, Method::GET, "v4/user")?;
    let (account, _): (Account, _) = send(core, key, call).await?;
    if !account.user.is_premium {
        return Err(Error::new(
            Code::AccountPlanInsufficient,
            "the AllDebrid subscription has ended",
        ));
    }
    let end = account.user.premium_until.filter(|seconds| *seconds > 0);
    Ok(Subscription {
        expires_at: end.map(|seconds| seconds.saturating_mul(1000)),
    })
}

pub async fn unlock(core: &Core, key: &Secret, torrent: &Torrent, want: &Want) -> Result<Unlocked> {
    let magnet = torrent.magnet();
    let upload = post(core, "v4/magnet/upload", &[("magnets[]", &magnet)])?;
    let (uploaded, asked_at): (Magnets<Magnet>, _) = send(core, key, upload).await?;
    let added = uploaded.magnets.into_iter().next();
    let added = added.ok_or_else(|| Error::not_found("a magnet at AllDebrid"))?;
    if let Some(failure) = added.error {
        return Err(explain(&failure.code));
    }
    let id = added
        .id
        .ok_or_else(|| Error::not_found("a magnet at AllDebrid"))?;
    let id = id.to_string();
    // Leave the account as we found it, but never touch what the user put there.
    let ours = uploaded_at(core, key, &id)
        .await
        .zip(asked_at)
        .is_some_and(|(added, asked)| asked.saturating_sub(added).abs() < JUST_ADDED_MS);
    let result = if added.ready {
        open(core, key, &id, want).await
    } else {
        Err(Error::new(
            Code::NotCached,
            "AllDebrid does not have this torrent",
        ))
    };
    match result {
        Ok(unlocked) => Ok(Unlocked {
            added: ours.then_some(id),
            ..unlocked
        }),
        Err(error) => {
            if ours {
                warn_if_kept(delete(core, key, &id).await);
            }
            Err(error)
        }
    }
}

/// When the magnet entered the account, if they can tell.
async fn uploaded_at(core: &Core, key: &Secret, id: &str) -> Option<i64> {
    let status = post(core, "v4.1/magnet/status", &[("id", id)]).ok()?;
    let (data, _): (Value, _) = send(core, key, status).await.ok()?;
    // Alone or in a list, when one magnet is asked for.
    let magnets = data.get("magnets")?;
    let magnet = magnets.get(0).unwrap_or(magnets);
    let seconds = magnet.get("uploadDate")?.as_i64()?;
    Some(seconds.saturating_mul(1000))
}

async fn open(core: &Core, key: &Secret, id: &str, want: &Want) -> Result<Unlocked> {
    let list = post(core, "v4/magnet/files", &[("id[]", id)])?;
    let (list, _): (Magnets<Tree>, _) = send(core, key, list).await?;
    let tree = list.magnets.into_iter().next();
    let tree = tree.ok_or_else(|| Error::not_found("files at AllDebrid"))?;
    if let Some(failure) = tree.error {
        return Err(explain(&failure.code));
    }
    let (mut files, mut links) = (Vec::new(), Vec::new());
    flatten(tree.files, "", 0, &mut files, &mut links);
    let file = find_file(&files, want)?;
    let chosen = file.id.parse::<usize>().ok();
    let link = chosen.and_then(|n| links.get(n));
    let link = link.ok_or_else(|| Error::not_found("a link at AllDebrid"))?;
    let unlock = post(core, "v4/link/unlock", &[("link", link)])?;
    let (link, _): (Link, _) = send(core, key, unlock).await?;
    let name = link.filename.as_deref().unwrap_or(&file.path);
    let size = link.filesize.unwrap_or(file.size);
    video(Provider::AllDebrid, &link.link, name, size)
}

fn flatten(
    nodes: Vec<Node>,
    folder: &str,
    depth: usize,
    files: &mut Vec<DebridFile>,
    links: &mut Vec<String>,
) {
    for node in nodes {
        let path = format!("{folder}{}", node.n);
        if let Some(inside) = node.e {
            if depth < MAX_DEPTH {
                flatten(inside, &format!("{path}/"), depth + 1, files, links);
            }
        } else if let Some(link) = node.l {
            files.push(DebridFile {
                id: links.len().to_string(),
                playable: is_video_name(&path),
                path,
                size: node.s.unwrap_or(0),
            });
            links.push(link);
        }
    }
}

pub async fn delete(core: &Core, key: &Secret, id: &str) -> Result<()> {
    let delete = post(core, "v4/magnet/delete", &[("id", id)])?;
    let (_, _): (Value, _) = send(core, key, delete).await?;
    Ok(())
}

fn call(core: &Core, method: Method, path: &str) -> Result<Call> {
    let mut call = request(&core.tuning.alldebrid, method, path)?;
    call.final_answer =
        |reply| envelope(reply).is_some_and(|code| code != Code::UpstreamRateLimited);
    Ok(call)
}

/// Adding the same magnet again gives the same one, the rest only reads or removes.
fn post(core: &Core, path: &str, fields: &[(&str, &str)]) -> Result<Call> {
    let mut call = call(core, Method::POST, path)?;
    call.repeatable = true;
    set_fields(&mut call, fields);
    Ok(call)
}

/// Sends, and also gives the time of the answer on their clock.
async fn send<T: DeserializeOwned>(
    core: &Core,
    key: &Secret,
    call: Call,
) -> Result<(T, Option<i64>)> {
    let reply = authorized(core, key, call).await?;
    // Their rate limit answers 429 or 503, with or without words.
    if matches!(reply.status.as_u16(), 429 | 503) {
        return Err(Error::new(
            Code::UpstreamRateLimited,
            "AllDebrid asks to slow down",
        ));
    }
    let time = server_time(&reply);
    let answer: Envelope<T> = match reply.json() {
        Ok(answer) => answer,
        Err(error) => return Err(reply.ok().err().unwrap_or(error)),
    };
    if let Some(failure) = answer.error {
        return Err(explain(&failure.code));
    }
    let data = answer.data.filter(|_| answer.status == "success");
    let data = data.ok_or_else(|| Error::not_found("data at AllDebrid"))?;
    Ok((data, time))
}

fn envelope(reply: &Reply) -> Option<Code> {
    let answer = serde_json::from_slice::<Envelope<Value>>(&reply.body).ok()?;
    Some(explain(&answer.error?.code).code)
}

/// Their error codes, from the "errors" part of their documentation.
fn explain(name: &str) -> Error {
    let code = match name {
        "AUTH_MISSING_APIKEY" | "AUTH_BAD_APIKEY" | "AUTH_USER_BANNED" => Code::AccountKeyInvalid,
        "AUTH_BLOCKED"
        | "MUST_BE_PREMIUM"
        | "MAGNET_MUST_BE_PREMIUM"
        | "MAGNET_NO_SERVER"
        | "FREE_TRIAL_LIMIT_REACHED" => Code::AccountPlanInsufficient,
        "MAGNET_TOO_MANY_ACTIVE"
        | "MAGNET_TOO_MANY"
        | "LINK_TOO_MANY_DOWNLOADS"
        | "LINK_HOST_LIMIT_REACHED" => Code::AccountLimitReached,
        "MAGNET_INVALID_URI" | "LINK_DOWN" | "LINK_NOT_SUPPORTED" | "LINK_PASS_PROTECTED" => {
            Code::SourceRefused
        }
        "MAGNET_INVALID_ID" => Code::NotFound,
        _ => Code::UpstreamError,
    };
    let mut error = Error::new(code, "AllDebrid refused the request");
    error.retryable &= code == Code::UpstreamError;
    error
}
