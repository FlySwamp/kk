//! A server of videos on this machine. Each byte depends on its place, so that any part can be
//! checked, and files can be larger than the memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

#[derive(Clone)]
pub enum File {
    Video {
        size: u64,
    },
    /// Demands a header, and refuses without it.
    Guarded {
        size: u64,
        header: (&'static str, &'static str),
    },
    /// Always from the start, whatever part is asked.
    NoRange {
        size: u64,
    },
    /// Cuts the connection when it reaches this place, this many times.
    Cut {
        size: u64,
        at: u64,
        times: usize,
    },
    Page(&'static str, &'static str),
    /// Exactly these bytes.
    Bytes(&'static [u8]),
    Status(u16),
    Redirect(String),
    Mute,
    /// Refuses this many times before giving the video.
    Limited {
        size: u64,
        times: usize,
        retry_after: &'static str,
    },
}

#[derive(Default)]
struct Inside {
    files: HashMap<String, File>,
    asked: Vec<(String, String)>,
    sent: u64,
}

#[derive(Clone)]
pub struct VideoServer {
    base: String,
    inside: Arc<Mutex<Inside>>,
}

pub fn byte_at(place: u64) -> u8 {
    (place ^ (place >> 8) ^ (place >> 16) ^ (place >> 24)) as u8 | 1
}

pub fn bytes(from: u64, to: u64) -> Vec<u8> {
    (from..to).map(byte_at).collect()
}

impl VideoServer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            inside: Arc::default(),
        };
        let router = Router::new().fallback(answer).with_state(server.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        server
    }

    pub fn set(&self, path: &str, file: File) -> String {
        self.inside
            .lock()
            .unwrap()
            .files
            .insert(path.to_owned(), file);
        format!("{}{path}", self.base)
    }

    /// `Range` of each request for this path.
    pub fn asked(&self, path: &str) -> Vec<String> {
        let inside = self.inside.lock().unwrap();
        let asked = inside.asked.iter().filter(|(p, _)| p == path);
        asked.map(|(_, range)| range.clone()).collect()
    }

    /// Bytes of video handed out so far.
    pub fn sent(&self) -> u64 {
        self.inside.lock().unwrap().sent
    }
}

async fn answer(State(server): State<VideoServer>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let headers = request.headers().clone();
    let range = headers.get("range").map(|v| v.to_str().unwrap().to_owned());
    let file = {
        let mut inside = server.inside.lock().unwrap();
        inside
            .asked
            .push((path.clone(), range.clone().unwrap_or_default()));
        inside.files.get(&path).cloned()
    };
    match file {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(File::Bytes(content)) => content.into_response(),
        Some(File::Status(code)) => StatusCode::from_u16(code).unwrap().into_response(),
        Some(File::Page(kind, text)) => ([("content-type", kind)], text).into_response(),
        Some(File::Redirect(to)) => (StatusCode::FOUND, [("location", to)]).into_response(),
        Some(File::Limited { size, times: 0, .. }) => part(server, size, range, None),
        Some(File::Limited {
            size,
            times,
            retry_after,
        }) => {
            let less = File::Limited {
                size,
                times: times - 1,
                retry_after,
            };
            server.set(&path, less);
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", retry_after)],
            )
                .into_response()
        }
        Some(File::Mute) => std::future::pending().await,
        Some(File::Video { size }) => part(server, size, range, None),
        Some(File::NoRange { size }) => part(server, size, None, None),
        Some(File::Guarded { size, header }) => {
            let given = |headers: &HeaderMap| headers.get(header.0).is_some_and(|v| v == header.1);
            if given(&headers) {
                part(server, size, range, None)
            } else {
                StatusCode::FORBIDDEN.into_response()
            }
        }
        Some(File::Cut { size, at, times }) => {
            let cut = (times > 0).then_some((path, at));
            part(server, size, range, cut)
        }
    }
}

fn part(
    server: VideoServer,
    size: u64,
    range: Option<String>,
    cut: Option<(String, u64)>,
) -> Response {
    let (from, to) = match &range {
        Some(range) => {
            let (from, to) = range
                .strip_prefix("bytes=")
                .unwrap()
                .split_once('-')
                .unwrap();
            let to = to.parse::<u64>().map_or(size, |to| (to + 1).min(size));
            (from.parse().unwrap(), to)
        }
        None => (0, size),
    };
    if from >= size {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let body = futures::stream::try_unfold(from, move |at| {
        let (server, cut) = (server.clone(), cut.clone());
        async move {
            if at >= to {
                return Ok(None);
            }
            let mut next = (at + 64 * 1024).min(to);
            if let Some((path, place)) = cut {
                if at == place {
                    let mut inside = server.inside.lock().unwrap();
                    if let Some(File::Cut { times, .. }) = inside.files.get_mut(&path) {
                        *times = times.saturating_sub(1);
                    }
                    return Err(std::io::Error::other("cut"));
                }
                if at < place {
                    next = next.min(place);
                }
            }
            server.inside.lock().unwrap().sent += next - at;
            Ok(Some((Bytes::from(bytes(at, next)), next)))
        }
    });
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = (
        status,
        [("content-type", "video/x-matroska")],
        Body::from_stream(body),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert("content-length", (to - from).into());
    if range.is_some() {
        let text = format!("bytes {from}-{}/{size}", to - 1);
        headers.insert("content-range", text.parse().unwrap());
    }
    response
}
