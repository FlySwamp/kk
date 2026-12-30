// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridProviderApis.kt
// Porté de NuvioDesktop@56d73f7 : composeApp/src/commonMain/kotlin/com/nuvio/app/features/debrid/DebridApiClients.kt

//! Premiumize, from https://www.premiumize.me/api (2026-12-29). Its links come without adding
//! anything to the account.

use std::collections::HashSet;

use reqwest::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::Core;
use crate::error::{Code, Error, Result};
use crate::services::accounts::{Provider, Subscription};
use crate::services::debrid::select::{DebridFile, Want, is_video_name};
use crate::services::debrid::{
    Torrent, Unlocked, authorized, find_file, request, set_fields, video,
};
use crate::storage::secret::Secret;

/// Errors come with the status 200: `status` tells them apart.
#[derive(Deserialize)]
struct Status {
    status: String,
    code: Option<String>,
}

#[derive(Deserialize)]
struct User {
    /// Seconds. Absent for a free account.
    premium_until: Option<i64>,
}

#[derive(Deserialize)]
struct Cached {
    response: Vec<bool>,
}

#[derive(Deserialize)]
struct Direct {
    content: Vec<File>,
}

#[derive(Deserialize)]
struct File {
    path: String,
    /// A number or a string, as they please.
    size: Option<serde_json::Value>,
    link: Option<String>,
}

pub async fn check(core: &Core, key: &Secret) -> Result<Subscription> {
    let user: User = send(core, key, Method::GET, "account/info", &[]).await?;
    let expires_at = user
        .premium_until
        .map(|seconds| seconds.saturating_mul(1000));
    if expires_at.is_none_or(|end| end < crate::now_ms()) {
        return Err(Error::new(
            Code::AccountPlanInsufficient,
            "the Premiumize subscription has ended",
        ));
    }
    Ok(Subscription { expires_at })
}

pub async fn ready(core: &Core, key: &Secret, hashes: &[String]) -> Result<HashSet<String>> {
    if hashes.is_empty() {
        return Ok(HashSet::new());
    }
    let fields: Vec<_> = hashes.iter().map(|h| ("items[]", h.as_str())).collect();
    let cached: Cached = send(core, key, Method::POST, "cache/check", &fields).await?;
    let found = hashes.iter().zip(cached.response).filter(|(_, yes)| *yes);
    Ok(found.map(|(hash, _)| hash.clone()).collect())
}

pub async fn unlock(core: &Core, key: &Secret, torrent: &Torrent, want: &Want) -> Result<Unlocked> {
    let hash = std::slice::from_ref(&torrent.hash);
    if ready(core, key, hash).await?.is_empty() {
        return Err(Error::new(
            Code::NotCached,
            "Premiumize does not have this torrent",
        ));
    }
    let magnet = torrent.magnet();
    let fields = [("src", magnet.as_str())];
    let direct: Direct = send(core, key, Method::POST, "transfer/directdl", &fields).await?;
    let files: Vec<_> = direct
        .content
        .iter()
        .enumerate()
        .map(|(n, file)| DebridFile {
            id: n.to_string(),
            path: file.path.clone(),
            playable: is_video_name(&file.path),
            size: file.size.as_ref().map_or(0, |size| {
                let text = size.as_str().and_then(|s| s.parse().ok());
                size.as_u64().or(text).unwrap_or(0)
            }),
        })
        .collect();
    let file = find_file(&files, want)?;
    let chosen = file.id.parse::<usize>().ok();
    let link = chosen.and_then(|n| direct.content.get(n)?.link.as_deref());
    let link = link.ok_or_else(|| Error::not_found("a link at Premiumize"))?;
    video(Provider::Premiumize, link, &file.path, file.size)
}

/// Every one of our requests only reads: sending it twice does no harm.
async fn send<T: DeserializeOwned>(
    core: &Core,
    key: &Secret,
    method: Method,
    path: &str,
    fields: &[(&str, &str)],
) -> Result<T> {
    let path = format!("api/{path}");
    let mut call = request(&core.tuning.premiumize, method, &path)?;
    call.repeatable = true;
    if !fields.is_empty() {
        set_fields(&mut call, fields);
    }
    let reply = authorized(core, key, call).await?.ok()?;
    let status: Status = reply.json()?;
    if status.status == "success" {
        return reply.json();
    }
    Err(explain(status.code.as_deref().unwrap_or_default()))
}

/// Their error codes, and whether asking again may help.
fn explain(code: &str) -> Error {
    let (code, may_pass) = match code {
        "authentication_failed" => (Code::AccountKeyInvalid, false),
        "permission_denied" => (Code::AccountPlanInsufficient, false),
        "account_limit_reached" | "service_limit_reached" => (Code::AccountLimitReached, false),
        "rate_limit_reached" => (Code::UpstreamRateLimited, true),
        "not_found" => (Code::NotFound, false),
        "service_unsupported" | "permanent_error" => (Code::SourceRefused, false),
        "invalid_request" => (Code::UpstreamError, false),
        _ => (Code::UpstreamError, true),
    };
    let mut error = Error::new(code, "Premiumize refused the request");
    error.retryable &= may_pass;
    error
}
