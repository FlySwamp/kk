//! The account of Stremio: its library and its addons, read once. Nothing about the account is
//! kept.

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use http::header::{CONTENT_TYPE, HeaderValue};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stremio_core::types::api::{
    APIRequest, APIResult, AuthRequest, DatastoreCommand, DatastoreRequest,
};
use stremio_core::types::library::LibraryItem;
use stremio_core::types::profile::AuthKey;
use stremio_core::types::resource::Video;
use url::Url;

use super::{Imported, Listed, Past, What, addon_host};
use crate::Core;
use crate::catalog::content::{Episode, Meta};
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Reply};
use crate::storage::secret::Secret;
use crate::watching::lists::numbers_of;
use crate::watching::progress::MIN_RESUME_MS;

const PAGES_AT_ONCE: usize = 8;
const MAX_ANSWER: usize = 64 * 1024 * 1024;
/// The API says this when the key leads to no session.
const NO_SESSION: u64 = 1;

/// How to reach the account. No `Debug`: the address is as private as the password.
pub enum StremioLogin {
    Password { email: String, password: Secret },
    Key(Secret),
}

impl Core {
    pub async fn import_stremio(
        &self,
        login: &StremioLogin,
        with_addons: bool,
    ) -> Result<Imported> {
        let (key, ours) = match login {
            StremioLogin::Key(key) => (AuthKey(key.expose().to_owned()), false),
            StremioLogin::Password { email, password } => {
                let request = AuthRequest::Login {
                    email: email.clone(),
                    password: password.expose().to_owned(),
                    facebook: false,
                };
                let result = self.ask_stremio("login", &request).await?;
                let key = result["authKey"].as_str().ok_or_else(unexpected)?;
                (AuthKey(key.to_owned()), true)
            }
        };
        let account = self.stremio_account(&key, with_addons).await;
        if ours {
            let logout = APIRequest::Logout { auth_key: key };
            // What was read is already here.
            let _ = self.ask_stremio("logout", &logout).await;
        }
        let (items, addons) = account?;

        let mut done = Imported::default();
        // Before the series: their pages come from these.
        self.import_addons(addons, &mut done).await?;
        let pages = futures::stream::iter(items)
            .map(|item| async move {
                let page = match needs_page(&item) {
                    true => Some(self.meta(&item.r#type, &item.id).await.ok()),
                    false => None,
                };
                (item, page)
            })
            .buffered(PAGES_AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        let (mut past, mut listed) = (Vec::new(), Vec::new());
        for (item, page) in pages {
            done.unknown_series += u32::from(matches!(page, Some(None)));
            if !item.removed && !item.temp {
                listed.push(Listed {
                    kind: item.r#type.clone(),
                    title_id: item.id.clone(),
                    at: item.ctime.unwrap_or(item.mtime).timestamp_millis(),
                });
            }
            history_of(&item, page.flatten().as_deref(), &mut past);
        }
        (done.watched, done.in_progress, done.listed) =
            self.import_past("stremio", past, listed).await?;
        Ok(done)
    }

    /// The items of the library, and the link and name of each addon.
    async fn stremio_account(
        &self,
        key: &AuthKey,
        with_addons: bool,
    ) -> Result<(Vec<LibraryItem>, Vec<(String, String)>)> {
        let request = DatastoreRequest {
            auth_key: key.clone(),
            collection: "libraryItem".to_owned(),
            command: DatastoreCommand::Get {
                ids: Vec::new(),
                all: true,
            },
        };
        let result = self.ask_stremio("datastoreGet", &request).await?;
        let items = result.as_array().ok_or_else(unexpected)?;
        // A malformed item does not stop the others.
        let items = items
            .iter()
            .filter_map(|item| LibraryItem::deserialize(item).ok())
            .filter(|item| item.r#type != "other")
            .collect();
        if !with_addons {
            return Ok((items, Vec::new()));
        }
        let request = APIRequest::AddonCollectionGet {
            auth_key: key.clone(),
            update: true,
        };
        let result = self.ask_stremio("addonCollectionGet", &request).await?;
        let addons = result["addons"].as_array().ok_or_else(unexpected)?;
        let addons = addons.iter().filter_map(|addon| {
            let link = addon["transportUrl"].as_str()?;
            let host = Url::parse(link).ok()?.host_str()?.to_owned();
            // The addon of the Stremio program on that computer: not reachable from here.
            if host == "localhost" || host == "127.0.0.1" {
                return None;
            }
            let name = addon["manifest"]["name"].as_str().map(str::to_owned);
            Some((link.to_owned(), name.unwrap_or_else(|| addon_host(link))))
        });
        Ok((items, addons.collect()))
    }

    async fn ask_stremio(&self, method: &str, body: &impl Serialize) -> Result<Value> {
        let url = self.tuning.stremio.join(&format!("api/{method}"));
        let url =
            url.map_err(|_| Error::new(Code::Internal, "the Stremio address is not valid"))?;
        let mut call = Call::new(Method::POST, url);
        let json = HeaderValue::from_static("application/json");
        call.headers.insert(CONTENT_TYPE, json);
        call.body = Some(serde_json::to_vec(body)?.into());
        call.repeatable = !matches!(method, "login" | "logout");
        call.limits.attempt = Duration::from_secs(20);
        call.limits.total = Duration::from_secs(40);
        call.limits.max_bytes = MAX_ANSWER;
        let reply = self.net.send(call).await.and_then(Reply::ok)?;
        // The message of the API is not passed on: it can quote the account.
        match reply.json::<APIResult<Value>>()? {
            APIResult::Ok(result) => Ok(result),
            APIResult::Err(error) if method == "login" || error.code == NO_SESSION => Err(
                Error::new(Code::AccountKeyInvalid, "Stremio refuses this login"),
            ),
            APIResult::Err(error) => Err(Error::new(
                Code::UpstreamError,
                format!("Stremio answered error {}", error.code),
            )),
        }
    }
}

fn unexpected() -> Error {
    Error::new(Code::UpstreamInvalid, "Stremio answered something else")
}

fn in_progress(item: &LibraryItem) -> Option<&str> {
    // Stremio writes 1 to mean "this one next".
    let video = item.state.video_id.as_deref();
    video.filter(|_| item.state.time_offset >= MIN_RESUME_MS)
}

/// A movie has one video: its own.
fn is_movie(item: &LibraryItem) -> bool {
    let own = |video: &str| {
        video == item.id || Some(video) == item.behavior_hints.default_video_id.as_deref()
    };
    item.r#type != "series"
        && item.state.watched.is_none()
        && item.state.video_id.as_deref().is_none_or(own)
}

fn needs_page(item: &LibraryItem) -> bool {
    !is_movie(item) && (item.state.watched.is_some() || in_progress(item).is_some())
}

/// What was watched of an item. Finished first: at the same date, what was left comes after.
fn history_of(item: &LibraryItem, page: Option<&Meta>, past: &mut Vec<Past>) {
    let last = item.state.last_watched.unwrap_or(item.mtime);
    let at = last.timestamp_millis();
    let episodes = page.map_or(&[][..], |page| &page.episodes);
    let line = |video_id: &str, at: i64, what: What| {
        let episode = episodes.iter().find(|e| e.video_id == video_id);
        let (season, episode) = match episode {
            Some(e) => (e.season, e.episode),
            None if is_movie(item) => (None, None),
            None => numbers_of(video_id),
        };
        Past {
            kind: item.r#type.clone(),
            title_id: item.id.clone(),
            video_id: video_id.to_owned(),
            season,
            episode,
            at,
            what,
        }
    };
    if is_movie(item) {
        if item.state.times_watched > 0 || item.state.flagged_watched > 0 {
            let video = item.behavior_hints.default_video_id.as_deref();
            past.push(line(video.unwrap_or(&item.id), at, What::Finished));
        }
    } else {
        let videos: Vec<Video> = episodes.iter().filter_map(video).collect();
        // stremio-core knows the order of the bits: the specials first.
        let watched = item.state.watched_bitfield(&videos);
        let mut order: Vec<&Video> = videos.iter().collect();
        order.sort_by_key(|v| {
            let numbers = v.series_info.as_ref().map(|s| (s.season, s.episode));
            (numbers, v.released)
        });
        let mut seen = HashSet::new();
        let done = order
            .iter()
            .filter(|v| watched.get_video(&v.id) && seen.insert(&v.id));
        let done: Vec<_> = done.collect();
        // Their dates are not known: one second apart, so that the last episode is the latest.
        for (n, video) in done.iter().enumerate() {
            let before = (done.len() - 1 - n) as i64;
            past.push(line(&video.id, at - 1000 * before, What::Finished));
        }
    }
    if let Some(video) = in_progress(item) {
        let what = What::Left {
            position_ms: item.state.time_offset,
            duration_ms: item.state.duration,
        };
        past.push(line(video, at, what));
    }
}

/// An episode of our page, as stremio-core reads it.
fn video(episode: &Episode) -> Option<Video> {
    let released = episode
        .released_at
        .and_then(DateTime::<Utc>::from_timestamp_millis);
    let mut video = json!({
        "id": episode.video_id,
        "title": "",
        "released": released.map(|at| at.to_rfc3339()),
    });
    if let (Some(season), Some(number)) = (episode.season, episode.episode) {
        video["season"] = season.into();
        video["episode"] = number.into();
    }
    Video::deserialize(video).ok()
}
