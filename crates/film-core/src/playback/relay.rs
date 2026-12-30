//! Serves a video through the backend: when its server demands special headers, or when its
//! address must stay secret. Keeps the last part served, so that going back a little downloads
//! nothing, and replaces a link that dies in the middle of the movie.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures::stream::{BoxStream, StreamExt, TryStreamExt};
use reqwest::header::{CONTENT_TYPE, HeaderValue, RANGE};
use reqwest::{Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use url::Url;

use crate::error::{Code, Error, Result};
use crate::network::client::{Call, headers_for, host_of, retry_after};
use crate::playback::play::{Format, Link, Session};
use crate::{Core, lock, now_ms};

const CHUNK: u64 = 256 * 1024;
/// 64 MiB for each video being watched.
const WINDOW_CHUNKS: usize = 256;
/// The memory of a video paused this long is given back.
const WINDOW_IDLE: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: u32 = 5;
/// When the server says "too many requests": how many times we wait, and how long at most. Players
/// give up on a video that stays silent much longer.
const MAX_WAITS: u32 = 2;
const MAX_WAIT: Duration = Duration::from_secs(15);
const ADDRESS_VALID_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

/// The last chunks served.
#[derive(Debug, Default)]
pub struct Window {
    chunks: HashMap<u64, Bytes>,
    order: VecDeque<u64>,
}

impl Window {
    fn keep(&mut self, index: u64, chunk: Bytes) {
        if self.chunks.insert(index, chunk).is_none() {
            self.order.push_back(index);
        }
        while self.order.len() > WINDOW_CHUNKS {
            if let Some(oldest) = self.order.pop_front() {
                self.chunks.remove(&oldest);
            }
        }
    }
}

pub struct Media {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: BoxStream<'static, Result<Bytes>>,
}

/// Proof that we made this address, and what it leads to.
#[derive(Serialize, Deserialize)]
struct Pass<T> {
    until: i64,
    what: T,
}

impl Core {
    /// `url`: a part of an HLS playlist. Absent for the video itself.
    pub(crate) fn media_path(&self, session: &str, url: Option<Url>) -> Result<String> {
        let pass = self.seal_pass(&format!("media:{session}"), url)?;
        Ok(format!("/v1/media/{session}?pass={pass}"))
    }

    /// `context` says what the pass opens: one made for a use is refused by the others.
    pub(crate) fn seal_pass(&self, context: &str, what: impl Serialize) -> Result<String> {
        let pass = Pass {
            until: now_ms() + ADDRESS_VALID_MS,
            what,
        };
        let sealed = self.vault.seal_json(context, &pass)?;
        Ok(sealed.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub(crate) fn open_pass<T: DeserializeOwned>(&self, context: &str, pass: &str) -> Result<T> {
        let refused = || {
            Error::new(
                Code::Unauthorized,
                "this media address is not valid any more",
            )
        };
        let bytes: Option<Vec<u8>> = pass
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect();
        let sealed = bytes.ok_or_else(refused)?;
        let pass: Pass<T> = self
            .vault
            .unseal_json(context, &sealed)
            .map_err(|_| refused())?;
        if pass.until < now_ms() {
            return Err(refused());
        }
        Ok(pass.what)
    }

    pub async fn media(&self, session: &str, pass: &str, range: Option<&str>) -> Result<Media> {
        let part: Option<Url> = self.open_pass(&format!("media:{session}"), pass)?;
        for other in lock(&self.sessions).values().filter(|s| s.id != session) {
            if lock(&other.used).elapsed() > WINDOW_IDLE {
                *lock(&other.window) = Window::default();
            }
        }
        let session = self.session(session)?;
        *lock(&session.used) = Instant::now();
        let link = session.link.lock().await.clone();
        match part {
            Some(url) => self.hls_part(&session, &link, url, range, false).await,
            None if link.format == Format::Hls => {
                let url = link.url.clone();
                self.hls_part(&session, &link, url, None, true).await
            }
            None => match link.size.filter(|_| link.seekable) {
                Some(size) => self.file(session, &link, size, range),
                None => self.whole(&link).await,
            },
        }
    }

    /// A part of the video being watched, for what its index says.
    pub(crate) async fn read_range(
        &self,
        session: Arc<Session>,
        range: &str,
    ) -> Result<BoxStream<'static, Result<Bytes>>> {
        let link = session.link.lock().await.clone();
        let size = link.size.ok_or_else(|| Error::not_found("the size"))?;
        Ok(self.file(session, &link, size, Some(range))?.body)
    }

    fn file(
        &self,
        session: Arc<Session>,
        link: &Link,
        size: u64,
        range: Option<&str>,
    ) -> Result<Media> {
        let mut headers = vec![
            ("accept-ranges", "bytes".to_owned()),
            ("content-type", content_type(link)),
            ("cache-control", "no-store".to_owned()),
        ];
        let (status, start, end) = match range.map(|r| parse_range(r, size)) {
            None | Some(Asked::Everything) => (200, 0, size),
            Some(Asked::Part(start, end)) => {
                headers.push(("content-range", format!("bytes {start}-{}/{size}", end - 1)));
                (206, start, end)
            }
            Some(Asked::Nothing) => {
                headers.push(("content-range", format!("bytes */{size}")));
                headers.push(("content-length", "0".to_owned()));
                return Ok(Media {
                    status: 416,
                    headers,
                    body: futures::stream::empty().boxed(),
                });
            }
        };
        headers.push(("content-length", (end - start).to_string()));
        let reader = Reader {
            core: self.clone(),
            session,
            size,
            at: start,
            end,
            upstream: None,
            failures: 0,
        };
        let body = futures::stream::try_unfold(reader, async |mut reader| {
            Ok(reader.next().await?.map(|bytes| (bytes, reader)))
        });
        Ok(Media {
            status,
            headers,
            body: body.boxed(),
        })
    }

    /// A server that cannot give a part of a file: from the start to the end.
    async fn whole(&self, link: &Link) -> Result<Media> {
        let response = self.fetch(link, link.url.clone(), None).await?;
        let mut headers = vec![
            ("accept-ranges", "none".to_owned()),
            ("content-type", content_type(link)),
        ];
        if let Some(size) = link.size {
            headers.push(("content-length", size.to_string()));
        }
        Ok(Media {
            status: 200,
            headers,
            body: stream_of(response),
        })
    }

    /// A playlist, whose addresses are replaced by ours, or a piece of video.
    async fn hls_part(
        &self,
        session: &Session,
        link: &Link,
        url: Url,
        range: Option<&str>,
        main: bool,
    ) -> Result<Media> {
        let mut response = self.fetch(link, url, range).await?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            let value = response.headers().get(name)?.to_str().ok()?;
            Some(value.to_owned())
        };
        let kind = header(CONTENT_TYPE.as_str())
            .unwrap_or_default()
            .to_lowercase();
        let base = response.url().clone();
        let lengths: Vec<_> = ["content-length", "content-range", "accept-ranges"]
            .into_iter()
            .filter_map(|name| Some((name, header(name)?)))
            .collect();
        // Servers name playlists as they like: the content decides.
        let first = response.chunk().await.map_err(|_| cut(&base))?;
        let first = first.unwrap_or_default();
        let named = kind.contains("mpegurl") || base.path().ends_with(".m3u8");
        if !main && !named && !first.starts_with(b"#EXTM3U") {
            let mut headers = vec![(
                "content-type",
                if kind.is_empty() {
                    "video/mp2t".to_owned()
                } else {
                    kind
                },
            )];
            headers.extend(lengths);
            let first = futures::stream::once(async { Ok(first) });
            return Ok(Media {
                status,
                headers,
                body: first.chain(stream_of(response)).boxed(),
            });
        }
        let mut text = BytesMut::from(first.as_ref());
        while let Some(chunk) = response.chunk().await.map_err(|_| cut(&base))? {
            text.extend_from_slice(&chunk);
            if text.len() > MAX_PLAYLIST_BYTES {
                return Err(Error::new(
                    Code::UpstreamTooLarge,
                    "the playlist is too large",
                ));
            }
        }
        let text = String::from_utf8_lossy(&text);
        let ours = rewrite_playlist(&text, |address| {
            self.media_path(&session.id, Some(base.join(address).ok()?))
                .ok()
        });
        let ours = ours.ok_or_else(|| {
            Error::new(Code::UpstreamTooLarge, "the playlist has too many entries")
        })?;
        Ok(Media {
            status: 200,
            headers: vec![
                ("content-type", PLAYLIST_TYPE.to_owned()),
                ("content-length", ours.len().to_string()),
                ("cache-control", "no-store".to_owned()),
            ],
            body: futures::stream::once(async { Ok(Bytes::from(ours)) }).boxed(),
        })
    }

    async fn fetch(&self, link: &Link, url: Url, range: Option<&str>) -> Result<Response> {
        let host = host_of(&url);
        let mut original = Call::get(link.url.clone());
        original.headers = link.headers.clone();
        let mut call = Call::get(url);
        call.headers = headers_for(&call.url, &original);
        call.given_by = Some(link.given_by.clone());
        if let Some(range) = range.and_then(|r| HeaderValue::from_str(r).ok()) {
            call.headers.insert(RANGE, range);
        }
        let mut waits = 0;
        let response = loop {
            let response = self.net.open(call.clone()).await?;
            if response.status() != StatusCode::TOO_MANY_REQUESTS || waits == MAX_WAITS {
                break response;
            }
            waits += 1;
            let asked = retry_after(response.headers()).unwrap_or(Duration::from_secs(2));
            tokio::time::sleep(asked.min(MAX_WAIT)).await;
        };
        match response.status() {
            status if status.is_success() => Ok(response),
            status => {
                let code = match status {
                    StatusCode::TOO_MANY_REQUESTS => Code::UpstreamRateLimited,
                    _ if status.is_server_error() => Code::UpstreamError,
                    _ => Code::LinkDead,
                };
                Err(Error::new(
                    code,
                    format!("{host} answered {}", status.as_u16()),
                ))
            }
        }
    }

    /// A new link to the same file. Requests that failed together share the new one.
    async fn renew(&self, session: &Session, dead: &Url, size: u64) -> Result<()> {
        let mut link = session.link.lock().await;
        if link.url != *dead {
            return Ok(());
        }
        let new = self
            .reopen_source(&session.candidate, &session.want)
            .await?;
        if new.size != Some(size) || !new.seekable {
            return Err(Error::new(
                Code::LinkDead,
                "the source now gives another file",
            ));
        }
        tracing::info!(
            addon = session.candidate.source.addon_name,
            "dead link replaced"
        );
        *link = new;
        Ok(())
    }
}

/// Reads one range of a file, chunk by chunk.
struct Reader {
    core: Core,
    session: Arc<Session>,
    size: u64,
    at: u64,
    end: u64,
    upstream: Option<Upstream>,
    failures: u32,
}

struct Upstream {
    body: BoxStream<'static, Result<Bytes>>,
    at: u64,
    rest: Bytes,
}

impl Reader {
    async fn next(&mut self) -> Result<Option<Bytes>> {
        if self.at >= self.end {
            return Ok(None);
        }
        let index = self.at / CHUNK;
        let kept = lock(&self.session.window).chunks.get(&index).cloned();
        let chunk = match kept {
            Some(chunk) => chunk,
            None => self.download(index).await?,
        };
        *lock(&self.session.used) = Instant::now();
        let start = index * CHUNK;
        let from = (self.at - start) as usize;
        let to = (self.end - start).min(chunk.len() as u64) as usize;
        self.at = start + to as u64;
        Ok(Some(chunk.slice(from..to)))
    }

    async fn download(&mut self, index: u64) -> Result<Bytes> {
        loop {
            let link = self.session.link.lock().await.clone();
            let error = match self.read_chunk(&link, index).await {
                Ok(chunk) => {
                    self.failures = 0;
                    // What people gave is already on the disk.
                    if link.shared.is_none() {
                        lock(&self.session.window).keep(index, chunk.clone());
                    }
                    return Ok(chunk);
                }
                Err(error) => error,
            };
            self.upstream = None;
            self.failures += 1;
            // The waiting was already done, and a new link would not change the limit.
            if self.failures >= MAX_FAILURES || error.code == Code::UpstreamRateLimited {
                return Err(error);
            }
            // The first cut may be an accident of the network: the same link gets one more chance.
            if (error.code == Code::LinkDead || self.failures > 1)
                && let Err(error) = self.core.renew(&self.session, &link.url, self.size).await
                && !error.retryable
            {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_millis(200) * self.failures).await;
        }
    }

    async fn read_chunk(&mut self, link: &Link, index: u64) -> Result<Bytes> {
        let start = index * CHUNK;
        let wanted = CHUNK.min(self.size - start) as usize;
        if let Some(shared) = &link.shared {
            self.core.wake(shared).await?;
        }
        let mut upstream = match (self.upstream.take().filter(|u| u.at == start), &link.shared) {
            (Some(upstream), _) => upstream,
            (None, Some(shared)) => Upstream {
                body: self.core.shared_from(shared, start).await?,
                at: start,
                rest: Bytes::new(),
            },
            (None, None) => {
                let range = format!("bytes={start}-");
                let response = self
                    .core
                    .fetch(link, link.url.clone(), Some(&range))
                    .await?;
                if start > 0 && response.status() != StatusCode::PARTIAL_CONTENT {
                    return Err(Error::new(
                        Code::LinkDead,
                        "the server forgot how to give a part",
                    ));
                }
                Upstream {
                    body: stream_of(response),
                    at: start,
                    rest: Bytes::new(),
                }
            }
        };
        let mut chunk = BytesMut::with_capacity(wanted);
        while chunk.len() < wanted {
            if upstream.rest.is_empty() {
                let more = upstream.body.next().await;
                upstream.rest = more.unwrap_or_else(|| Err(cut(&link.url)))?;
            }
            let take = upstream.rest.len().min(wanted - chunk.len());
            chunk.extend_from_slice(&upstream.rest.split_to(take));
        }
        upstream.at = start + wanted as u64;
        self.upstream = Some(upstream);
        Ok(chunk.freeze())
    }
}

fn cut(url: &Url) -> Error {
    let host = host_of(url);
    Error::new(
        Code::UpstreamUnreachable,
        format!("{host} cut the connection"),
    )
}

fn stream_of(response: Response) -> BoxStream<'static, Result<Bytes>> {
    let url = response.url().clone();
    response.bytes_stream().map_err(move |_| cut(&url)).boxed()
}

fn content_type(link: &Link) -> String {
    let path = link.url.path().to_lowercase();
    // Many servers call every file "octet-stream", and some players then refuse it.
    let known = link
        .content_type
        .clone()
        .filter(|kind| kind.starts_with("video/") || kind.starts_with("audio/"));
    known.unwrap_or_else(|| {
        let by_name = match path.rsplit('.').next() {
            Some("mkv") => "video/x-matroska",
            Some("webm") => "video/webm",
            Some("avi") => "video/x-msvideo",
            Some("ts" | "m2ts") => "video/mp2t",
            _ => "video/mp4",
        };
        by_name.to_owned()
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Everything,
    /// From, included, to, excluded.
    Part(u64, u64),
    /// Outside of the file.
    Nothing,
}

/// RFC 9110: what is not understood is ignored, and several ranges may be too.
fn parse_range(range: &str, size: u64) -> Asked {
    let Some((from, to)) = range
        .trim()
        .strip_prefix("bytes=")
        .and_then(|r| r.split_once('-'))
    else {
        return Asked::Everything;
    };
    let (from, to) = (from.trim(), to.trim());
    match (from.parse::<u64>(), to.parse::<u64>()) {
        (Ok(from), _) if from >= size => Asked::Nothing,
        (Ok(from), Ok(to)) if to >= from => Asked::Part(from, to.saturating_add(1).min(size)),
        (Ok(from), Err(_)) if to.is_empty() => Asked::Part(from, size),
        (Err(_), Ok(0)) if from.is_empty() => Asked::Nothing,
        (Err(_), Ok(last)) if from.is_empty() => Asked::Part(size.saturating_sub(last), size),
        _ => Asked::Everything,
    }
}

/// Replaces every address: whole lines, and `URI="..."` inside tags.
/// `None` when the result, which is longer than the original, does not stay reasonable.
fn rewrite_playlist(text: &str, ours: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    for line in text.lines() {
        if out.len() > MAX_PLAYLIST_BYTES {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
        } else if !line.starts_with('#') {
            out += &ours(line).unwrap_or_default();
        } else if let Some((before, rest)) = line.split_once("URI=\"")
            && let Some((address, after)) = rest.split_once('"')
        {
            out += &format!(
                "{before}URI=\"{}\"{after}",
                ours(address).unwrap_or_default()
            );
        } else {
            out += line;
        }
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ranges() {
        for (range, asked) in [
            ("bytes=0-", Asked::Part(0, 100)),
            ("bytes=0-0", Asked::Part(0, 1)),
            ("bytes=10-19", Asked::Part(10, 20)),
            ("bytes=90-500", Asked::Part(90, 100)),
            ("bytes=-10", Asked::Part(90, 100)),
            ("bytes=-500", Asked::Part(0, 100)),
            ("bytes=100-", Asked::Nothing),
            ("bytes=-0", Asked::Nothing),
            ("bytes=20-10", Asked::Everything),
            ("bytes=0-1,5-6", Asked::Everything),
            ("lines=0-1", Asked::Everything),
            ("bytes=", Asked::Everything),
            ("bytes=99999999999999999999-", Asked::Everything),
        ] {
            assert_eq!(parse_range(range, 100), asked, "{range}");
        }
    }

    #[test]
    fn the_window_forgets_the_oldest_chunks() {
        let mut window = Window::default();
        for n in 0..WINDOW_CHUNKS as u64 + 10 {
            window.keep(n, Bytes::from_static(b"x"));
            window.keep(n, Bytes::from_static(b"x"));
        }
        assert_eq!(window.chunks.len(), WINDOW_CHUNKS);
        assert!(!window.chunks.contains_key(&9));
        assert!(window.chunks.contains_key(&10));
    }

    #[test]
    fn rewrites_playlists() {
        let text = "#EXTM3U\r\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x1\r\n#EXTINF:4,\r\nseg 1.ts\r\n\r\nhttps://b.example/2.ts\n";
        let ours = rewrite_playlist(text, |address| Some(format!("<{address}>"))).unwrap();
        assert_eq!(
            ours,
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"<key.bin>\",IV=0x1\n#EXTINF:4,\n<seg 1.ts>\n\n<https://b.example/2.ts>\n"
        );
    }
}
