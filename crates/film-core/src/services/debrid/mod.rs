//! Debrid services: they turn a torrent into a video at a web address. This file is what the rest
//! of the app sees; each service has its own module behind it.

pub mod alldebrid;
pub mod premiumize;
pub mod realdebrid;
pub mod select;
pub mod torbox;

use std::collections::{HashMap, HashSet};

use chrono::DateTime;
use reqwest::Method;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, DATE, HeaderValue};
use url::Url;

use crate::Core;
use crate::error::{Code, Error, Result};
use crate::network::client::{Call, Reply};
use crate::services::accounts::{Provider, is_refusal};
use crate::services::debrid::select::{DebridFile, Want, select_file};
use crate::storage::secret::Secret;

/// The accounts that are debrid services, best first.
const SERVICES: [Provider; 4] = [
    Provider::Torbox,
    Provider::RealDebrid,
    Provider::Premiumize,
    Provider::AllDebrid,
];

/// A torrent that was already in the account this long before our request is not ours to remove.
const JUST_ADDED_MS: i64 = 2 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Torrent {
    pub hash: String,
    pub trackers: Vec<String>,
}

impl Torrent {
    pub fn magnet(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for tracker in &self.trackers {
            query.append_pair("tr", tracker);
        }
        let trackers = query.finish();
        let separator = if trackers.is_empty() { "" } else { "&" };
        format!("magnet:?xt=urn:btih:{}{separator}{trackers}", self.hash)
    }
}

/// A video ready to be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlocked {
    pub url: Url,
    pub filename: String,
    pub size: u64,
    /// The service that gave the address.
    pub provider: Provider,
    /// The torrent we just added to the account for this, when it was not there before.
    pub added: Option<String>,
}

impl Core {
    /// The service in use: the first one with an account.
    pub async fn debrid(&self) -> Result<Option<Provider>> {
        for provider in SERVICES {
            if self.account_key(provider).await?.is_some() {
                return Ok(Some(provider));
            }
        }
        Ok(None)
    }

    /// Which of these torrents play at once. A torrent is absent when nobody can tell.
    pub async fn ready_torrents(&self, hashes: &[String]) -> Result<HashMap<String, bool>> {
        let changes = self.changes.now();
        let mut ready = HashSet::new();
        let (mut answered, mut unsure, mut failed) = (false, false, None);
        for provider in SERVICES {
            let Some(key) = self.account_key(provider).await? else {
                continue;
            };
            let result = match self.recent_refusal(provider) {
                Some(refusal) => Err(refusal),
                None => {
                    let result = match provider {
                        Provider::Torbox => torbox::ready(self, &key, hashes).await.map(Some),
                        Provider::Premiumize => {
                            premiumize::ready(self, &key, hashes).await.map(Some)
                        }
                        // Real-Debrid and AllDebrid no longer answer this question.
                        _ => Ok(None),
                    };
                    // Nothing was asked: nothing is learned about the account.
                    if self.changes.now() == changes && !matches!(result, Ok(None)) {
                        self.note_account(provider, result.as_ref().err());
                    }
                    result
                }
            };
            match result {
                Ok(Some(found)) => {
                    answered = true;
                    ready.extend(found);
                }
                Ok(None) => (answered, unsure) = (true, true),
                Err(error) => {
                    unsure |= !is_refusal(error.code);
                    failed.get_or_insert(error);
                }
            }
        }
        if !answered {
            return Err(failed.unwrap_or_else(missing));
        }
        let told = hashes.iter().filter_map(|hash| {
            let found = ready.contains(hash);
            (found || !unsure).then(|| (hash.clone(), found))
        });
        Ok(told.collect())
    }

    /// Gives the address of the wanted video. Never keeps a download going: a torrent that the
    /// service does not have is an error, `not_cached`. The next account is tried when one cannot.
    pub async fn unlock(&self, torrent: &Torrent, want: &Want) -> Result<Unlocked> {
        let changes = self.changes.now();
        let mut failed: Option<Error> = None;
        for provider in SERVICES {
            let Some(key) = self.account_key(provider).await? else {
                continue;
            };
            let error = match self.recent_refusal(provider) {
                Some(refusal) => refusal,
                None => {
                    let result = match provider {
                        Provider::Torbox => torbox::unlock(self, &key, torrent, want).await,
                        Provider::RealDebrid => realdebrid::unlock(self, &key, torrent, want).await,
                        Provider::Premiumize => premiumize::unlock(self, &key, torrent, want).await,
                        Provider::AllDebrid => alldebrid::unlock(self, &key, torrent, want).await,
                        Provider::Tmdb => Err(missing()),
                    };
                    // The answer to an old key says nothing about the new one.
                    if self.changes.now() == changes {
                        self.note_account(provider, result.as_ref().err());
                    }
                    match result {
                        Err(error) if another_may(error.code) => error,
                        result => return result,
                    }
                }
            };
            // "Not ready" says more than the trouble of another account.
            if failed.is_none() || error.code == Code::NotCached {
                failed = Some(error);
            }
        }
        Err(failed.unwrap_or_else(missing))
    }

    /// Takes back out of the account a torrent that turned out to be useless.
    pub(crate) async fn give_up(&self, unlocked: &Unlocked) {
        let Some(id) = &unlocked.added else { return };
        let provider = unlocked.provider;
        let removed = async {
            let key = self.account_key(provider).await?.ok_or_else(missing)?;
            match provider {
                Provider::Torbox => {
                    let id = id
                        .parse()
                        .map_err(|_| Error::invalid("torrent of TorBox"))?;
                    torbox::delete(self, &key, id).await
                }
                Provider::RealDebrid => realdebrid::delete(self, &key, id).await,
                Provider::AllDebrid => alldebrid::delete(self, &key, id).await,
                // Premiumize adds nothing.
                Provider::Premiumize | Provider::Tmdb => Ok(()),
            }
        };
        warn_if_kept(removed.await);
    }
}

fn missing() -> Error {
    Error::new(Code::DebridMissing, "no debrid account is connected")
}

/// What another account may not suffer from.
fn another_may(code: Code) -> bool {
    is_refusal(code)
        || matches!(
            code,
            Code::AccountLimitReached | Code::UpstreamRateLimited | Code::NotCached
        )
}

fn warn_if_kept(removed: Result<()>) {
    if let Err(error) = removed {
        tracing::warn!(code = ?error.code, "a useless torrent stays in the account");
    }
}

fn request(base: &Url, method: Method, path: &str) -> Result<Call> {
    let url = base.join(path);
    let url = url.map_err(|_| Error::invalid("address of a debrid service"))?;
    Ok(Call::new(method, url))
}

async fn authorized(core: &Core, key: &Secret, mut call: Call) -> Result<Reply> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", key.expose()))
        .map_err(|_| Error::new(Code::AccountKeyInvalid, "the key has impossible characters"))?;
    value.set_sensitive(true);
    call.headers.insert(AUTHORIZATION, value);
    core.net.send(call).await
}

fn set_fields(call: &mut Call, fields: &[(&str, &str)]) {
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    body.extend_pairs(fields);
    call.headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    call.body = Some(body.finish().into());
}

/// The time of the answer on their clock.
fn server_time(reply: &Reply) -> Option<i64> {
    let time = reply.headers.get(DATE).and_then(|v| v.to_str().ok());
    let time = time.and_then(|v| DateTime::parse_from_rfc2822(v).ok());
    time.map(|t| t.timestamp_millis())
}

fn parse_time(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// The video behind the link a service gave.
fn video(provider: Provider, link: &str, path: &str, size: u64) -> Result<Unlocked> {
    let url = Url::parse(link).map_err(|_| {
        Error::new(
            Code::UpstreamInvalid,
            "the debrid service gave an address that is not one",
        )
    })?;
    Ok(Unlocked {
        url,
        filename: path.rsplit('/').next().unwrap_or(path).to_owned(),
        size,
        provider,
        added: None,
    })
}

/// The selector of Nuvio, and one more certainty: a movie torrent with a single video holds the
/// movie, even when the addon announced another file name.
pub(crate) fn find_file<'a>(files: &'a [DebridFile], want: &Want) -> Result<&'a DebridFile> {
    let only = || {
        let mut playable = files.iter().filter(|f| f.playable && !is_sample(&f.path));
        playable
            .next()
            .filter(|_| playable.next().is_none() && want.episode.is_none())
    };
    select_file(files, want).or_else(only).ok_or_else(|| {
        Error::new(
            Code::FileNotFound,
            "this torrent does not clearly hold this video",
        )
    })
}

fn is_sample(path: &str) -> bool {
    path.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word == "sample")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_magnets() {
        let mut torrent = Torrent {
            hash: "abc".to_owned(),
            trackers: vec![],
        };
        assert_eq!(torrent.magnet(), "magnet:?xt=urn:btih:abc");
        torrent.trackers = vec!["udp://a.example:1/x?y&z".to_owned()];
        assert_eq!(
            torrent.magnet(),
            "magnet:?xt=urn:btih:abc&tr=udp%3A%2F%2Fa.example%3A1%2Fx%3Fy%26z"
        );
    }

    #[test]
    fn a_single_video_is_the_movie_but_never_a_guess_for_an_episode() {
        let file = |path: &str| DebridFile {
            id: path.to_owned(),
            path: path.to_owned(),
            size: 1,
            playable: select::is_video_name(path),
        };
        let files = [
            file("x/Real.Name.mkv"),
            file("x/sample.mkv"),
            file("x/a.nfo"),
        ];
        let movie = Want {
            filenames: vec!["Announced.Name.mkv".to_owned()],
            ..Want::default()
        };
        assert_eq!(find_file(&files, &movie).unwrap().path, "x/Real.Name.mkv");
        let two = [file("Part.1.mkv"), file("Part.2.mkv")];
        assert_eq!(
            find_file(&two, &movie).unwrap_err().code,
            Code::FileNotFound
        );
        let episode = Want {
            season: Some(1),
            episode: Some(2),
            ..movie
        };
        assert_eq!(
            find_file(&files, &episode).unwrap_err().code,
            Code::FileNotFound
        );
    }
}
