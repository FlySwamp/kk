//! The one HTTP client: time and size limits, retries, a pause for services that keep failing,
//! identical requests grouped, and no way for an addon to reach the private network.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use futures::FutureExt;
use futures::future::{BoxFuture, WeakShared};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    AUTHORIZATION, COOKIE, HeaderMap, LOCATION, PROXY_AUTHORIZATION, RETRY_AFTER,
};
use reqwest::{Client, Method, Response, StatusCode, redirect};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::error::{Code, Error, Result};
use crate::lock;

const MAX_REDIRECTS: usize = 5;
const MAX_ATTEMPTS: u32 = 3;
/// Whatever a server asks, it is tried again after this time.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
/// Failed calls in a row before a service is paused.
const FAILURES_BEFORE_PAUSE: u32 = 5;

#[derive(Debug, Clone)]
pub struct Limits {
    /// One try.
    pub attempt: Duration,
    /// The whole call, retries and waits included.
    pub total: Duration,
    pub max_bytes: usize,
    pub first_backoff: Duration,
    pub pause: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            attempt: Duration::from_secs(8),
            total: Duration::from_secs(20),
            max_bytes: 16 * 1024 * 1024,
            first_backoff: Duration::from_millis(300),
            pause: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Call {
    pub method: Method,
    pub url: Url,
    /// Who gave us `url`, when it is not the user: only the host of the giver may be private.
    pub given_by: Option<Url>,
    pub headers: HeaderMap,
    pub body: Option<Bytes>,
    /// Sending it twice does no harm.
    pub repeatable: bool,
    pub limits: Limits,
    /// Tells which error answers will not change by asking again.
    pub final_answer: fn(&Reply) -> bool,
}

impl Call {
    pub fn get(url: Url) -> Self {
        Self::new(Method::GET, url)
    }

    pub fn new(method: Method, url: Url) -> Self {
        Self {
            repeatable: method == Method::GET || method == Method::HEAD,
            method,
            url,
            given_by: None,
            headers: HeaderMap::new(),
            body: None,
            limits: Limits::default(),
            final_answer: |_| false,
        }
    }

    fn host(&self) -> String {
        host_of(&self.url)
    }

    fn trusted_host(&self) -> String {
        host_of(self.given_by.as_ref().unwrap_or(&self.url))
    }

    /// The host that may be reached without the guard: the one the user typed. When it gives other
    /// links to itself, its name must be a private one: a public name can be made to lead inside.
    fn may_be_private(&self, host: &str) -> bool {
        let own = self
            .given_by
            .as_ref()
            .is_none_or(|giver| giver.host().is_some_and(|host| is_private_host(&host)));
        own && host == self.trusted_host()
    }

    /// Two calls with the same identity get the same answer. Header values count, sensitive ones
    /// included, so they are hashed instead of printed.
    fn identity(&self) -> String {
        let mut hash = Sha256::new();
        for (name, value) in &self.headers {
            hash.update(name.as_str());
            hash.update([0]);
            hash.update(value.as_bytes());
            hash.update([0]);
        }
        format!(
            "{} {:x?} {}",
            self.trusted_host(),
            hash.finalize(),
            self.url
        )
    }
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    /// After redirects.
    pub url: Url,
}

impl Reply {
    /// Turns an error status into an error.
    pub fn ok(self) -> Result<Self> {
        let host = host_of(&self.url);
        let code = match self.status {
            s if s.is_success() => return Ok(self),
            StatusCode::NOT_FOUND => Code::NotFound,
            StatusCode::TOO_MANY_REQUESTS => Code::UpstreamRateLimited,
            _ => Code::UpstreamError,
        };
        let mut error = Error::new(code, format!("{host} answered {}", self.status.as_u16()));
        error.retryable &= self.status.is_server_error() || code == Code::UpstreamRateLimited;
        Err(error)
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| {
            Error::new(
                Code::UpstreamInvalid,
                format!(
                    "{} sent unexpected JSON (line {}, column {})",
                    host_of(&self.url),
                    e.line(),
                    e.column()
                ),
            )
        })
    }
}

type Pending = WeakShared<BoxFuture<'static, Result<Reply>>>;

#[derive(Default)]
struct Health {
    failures: u32,
    paused: Option<(Instant, Code)>,
}

struct Inner {
    /// Only for the host the user typed: it may be on the private network.
    direct: Client,
    guarded: Client,
    health: Mutex<HashMap<String, Health>>,
    pending: Mutex<HashMap<String, Pending>>,
}

#[derive(Clone)]
pub struct Net(Arc<Inner>);

impl std::fmt::Debug for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Net")
    }
}

impl Net {
    pub fn new() -> Result<Self> {
        let builder = || {
            Client::builder()
                .user_agent(concat!("film/", env!("CARGO_PKG_VERSION")))
                .redirect(redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .read_timeout(Duration::from_secs(30))
                // Through a proxy, the guard could not see which address is reached.
                .no_proxy()
        };
        let client = |b: reqwest::ClientBuilder| {
            b.build()
                .map_err(|e| Error::new(Code::Internal, format!("HTTP client: {e}")))
        };
        Ok(Self(Arc::new(Inner {
            direct: client(builder())?,
            guarded: client(builder().dns_resolver(PublicOnly))?,
            health: Mutex::default(),
            pending: Mutex::default(),
        })))
    }

    /// Sends a request and reads the whole answer. Error statuses are answers too: see [`Reply::ok`].
    /// Dropping the future cancels the request, unless another caller waits for the same one.
    pub async fn send(&self, call: Call) -> Result<Reply> {
        if call.method != Method::GET || call.body.is_some() {
            return self.0.clone().run(call).await;
        }
        let key = call.identity();
        let shared = {
            let mut pending = lock(&self.0.pending);
            match pending.get(&key).and_then(WeakShared::upgrade) {
                Some(shared) => shared,
                None => {
                    pending.retain(|_, weak| weak.upgrade().is_some());
                    let shared = self.0.clone().run(call).boxed().shared();
                    if let Some(weak) = shared.downgrade() {
                        pending.insert(key.clone(), weak);
                    }
                    shared
                }
            }
        };
        let reply = shared.await;
        lock(&self.0.pending).remove(&key);
        reply
    }

    /// Opens an answer to be read piece by piece, without a limit on its size.
    pub async fn open(&self, call: Call) -> Result<Response> {
        self.0.check_pause(&call.url)?;
        let connect = self.0.follow(&call);
        tokio::time::timeout(call.limits.attempt, connect)
            .await
            .unwrap_or_else(|_| Err(timed_out(&call.url)))
    }

    /// Services left alone at the moment, for `/health`.
    pub fn paused_services(&self) -> Vec<String> {
        let now = Instant::now();
        lock(&self.0.health)
            .iter()
            .filter(|(_, h)| h.paused.is_some_and(|(until, _)| until > now))
            .map(|(host, _)| host.clone())
            .collect()
    }
}

impl Inner {
    async fn run(self: Arc<Self>, call: Call) -> Result<Reply> {
        self.check_pause(&call.url)?;
        let deadline = Instant::now() + call.limits.total;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let left = deadline.saturating_duration_since(Instant::now());
            let outcome = tokio::time::timeout(call.limits.attempt.min(left), self.once(&call))
                .await
                .unwrap_or_else(|_| Err(timed_out(&call.url)));
            let limited = matches!(&outcome, Ok(r) if r.status == StatusCode::TOO_MANY_REQUESTS);
            let failed = match &outcome {
                Ok(reply) => {
                    (limited || reply.status.is_server_error()) && !(call.final_answer)(reply)
                }
                Err(error) => error.retryable,
            };
            if !failed {
                if outcome.is_ok() {
                    lock(&self.health).remove(&service_of(&call.url));
                }
                return outcome;
            }
            let asked = outcome.as_ref().ok().and_then(|r| retry_after(&r.headers));
            let wait = asked.unwrap_or_else(|| {
                let base = call.limits.first_backoff * 2u32.pow(attempt - 1);
                base.mul_f64(rand::random_range(0.5..1.5))
            });
            // A refused request was not processed: repeating it is always safe.
            let may_repeat = call.repeatable || limited;
            if attempt == MAX_ATTEMPTS || !may_repeat || Instant::now() + wait >= deadline {
                self.note_failure(service_of(&call.url), limited, asked, call.limits.pause);
                return outcome;
            }
            tokio::time::sleep(wait).await;
        }
    }

    async fn once(&self, call: &Call) -> Result<Reply> {
        let mut response = self.follow(call).await?;
        let host = host_of(response.url());
        let too_large = || {
            Error::new(
                Code::UpstreamTooLarge,
                format!("{host} sent more than {} bytes", call.limits.max_bytes),
            )
        };
        let announced = response.content_length().unwrap_or(0);
        if announced > call.limits.max_bytes as u64 {
            return Err(too_large());
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| failure(response.url(), &e))?
        {
            if body.len() + chunk.len() > call.limits.max_bytes {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Reply {
            status: response.status(),
            headers: response.headers().clone(),
            url: response.url().clone(),
            body: body.freeze(),
        })
    }

    /// Redirects are followed by hand, so that each hop goes through the guard.
    async fn follow(&self, call: &Call) -> Result<Response> {
        let mut url = call.url.clone();
        for _ in 0..=MAX_REDIRECTS {
            if !matches!(url.scheme(), "http" | "https") {
                return Err(Error::new(
                    Code::BlockedAddress,
                    format!("links of type {}: are not supported", url.scheme()),
                ));
            }
            let host = host_of(&url);
            let client = if call.may_be_private(&host) {
                &self.direct
            } else {
                refuse_private_literal(&url)?;
                &self.guarded
            };
            let mut request = client.request(call.method.clone(), url.clone());
            request = request.headers(headers_for(&url, call));
            if let Some(body) = &call.body {
                request = request.body(body.clone());
            }
            let response = request.send().await.map_err(|e| failure(&url, &e))?;
            let next = response
                .status()
                .is_redirection()
                .then(|| response.headers().get(LOCATION)?.to_str().ok())
                .flatten()
                .and_then(|location| url.join(location).ok());
            match next {
                Some(next) if call.body.is_none() => url = next,
                _ => return Ok(response),
            }
        }
        Err(Error::new(
            Code::UpstreamInvalid,
            format!("{} redirects in circles", call.host()),
        ))
    }

    fn check_pause(&self, url: &Url) -> Result<()> {
        let host = host_of(url);
        match lock(&self.health)
            .get(&service_of(url))
            .and_then(|h| h.paused)
        {
            Some((until, code)) if until > Instant::now() => Err(Error::new(
                code,
                format!(
                    "{host} is left alone for {} more seconds",
                    (until - Instant::now()).as_secs() + 1
                ),
            )),
            _ => Ok(()),
        }
    }

    fn note_failure(
        &self,
        service: String,
        limited: bool,
        asked: Option<Duration>,
        pause: Duration,
    ) {
        let mut health = lock(&self.health);
        let entry = health.entry(service).or_default();
        if limited {
            let wait = asked.unwrap_or(pause);
            entry.paused = Some((Instant::now() + wait, Code::UpstreamRateLimited));
            return;
        }
        // Once paused, a single new failure is enough to pause again.
        entry.failures += 1;
        if entry.failures >= FAILURES_BEFORE_PAUSE {
            entry.paused = Some((Instant::now() + pause, Code::UpstreamPaused));
        }
    }
}

/// After a redirect to another host, credentials stay behind. The rest goes on: without `Range` a
/// jump in a video fails, and many video servers check `Referer`.
pub fn headers_for(url: &Url, call: &Call) -> HeaderMap {
    let mut headers = call.headers.clone();
    if url.host_str() != call.url.host_str() {
        for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION] {
            headers.remove(name);
        }
    }
    headers
}

/// Services on the same machine are different ones: they do not share their failures.
fn service_of(url: &Url) -> String {
    let port = url.port_or_known_default().unwrap_or(0);
    format!("{}:{port}", host_of(url))
}

/// The only part of a link that may appear in a message: the rest can hold a key.
pub fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or("?").to_owned()
}

fn timed_out(url: &Url) -> Error {
    Error::new(
        Code::UpstreamTimeout,
        format!("{} did not answer in time", host_of(url)),
    )
}

fn failure(url: &Url, error: &reqwest::Error) -> Error {
    let host = host_of(url);
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if cause.is::<Blocked>() {
            return blocked(&host);
        }
        source = cause.source();
    }
    if error.is_timeout() {
        timed_out(url)
    } else if error.is_decode() {
        Error::new(
            Code::UpstreamInvalid,
            format!("{host} sent a broken answer"),
        )
    } else {
        Error::new(
            Code::UpstreamUnreachable,
            format!("{host} cannot be reached"),
        )
    }
}

/// `Retry-After` in seconds. The date form is rare: it falls back to our own waiting time.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds: u64 = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER))
}

#[derive(Debug, thiserror::Error)]
#[error("private address")]
struct Blocked;

fn blocked(host: &str) -> Error {
    Error::new(
        Code::BlockedAddress,
        format!("{host} is on the private network"),
    )
}

fn refuse_private_literal(url: &Url) -> Result<()> {
    let private = match url.host() {
        Some(Host::Ipv4(ip)) => !is_public(ip.into()),
        Some(Host::Ipv6(ip)) => !is_public(ip.into()),
        _ => false,
    };
    if private {
        return Err(blocked(&host_of(url)));
    }
    Ok(())
}

/// Resolves names, and drops every address of the private network.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let known = !found.is_empty();
            let public: Vec<_> = found.into_iter().filter(|a| is_public(a.ip())).collect();
            if known && public.is_empty() {
                return Err(Blocked.into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Names and addresses that can only be on the private network.
pub fn is_private_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => !is_public((*ip).into()),
        Host::Ipv6(ip) => !is_public((*ip).into()),
        Host::Domain(name) => {
            let inside = [
                ".local",
                ".localhost",
                ".lan",
                ".home",
                ".internal",
                ".home.arpa",
                ".ts.net",
            ];
            !name.contains('.') || inside.iter().any(|end| name.ends_with(end))
        }
    }
}

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b)) // carrier NAT, Tailscale
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // Addresses that wrap an IPv4 one: ::ffff:a.b.c.d, ::a.b.c.d, 64:ff9b::a.b.c.d, 2002:ab:cd::
    let v4 = |hi: u16, lo: u16| {
        let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    match s {
        [0, 0, 0, 0, 0, 0 | 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => v4(hi, lo),
        [0x2002, hi, lo, ..] => v4(hi, lo),
        // Only 2000::/3 is routed on the Internet.
        [first, second, ..] => {
            (0x2000..0x4000).contains(&first) && (first, second) != (0x2001, 0xdb8)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A raw HTTP server: `answer(n)` gives the bytes sent for the n-th request, then it hangs up.
    /// `None` never answers.
    async fn server(
        answer: impl Fn(usize) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> (Url, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/x", listener.local_addr().unwrap())).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let (seen, answer) = (hits.clone(), Arc::new(answer));
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (seen, answer) = (seen.clone(), answer.clone());
                tokio::spawn(async move {
                    let mut request = [0; 4096];
                    let _ = socket.read(&mut request).await;
                    match answer(seen.fetch_add(1, Ordering::SeqCst)) {
                        Some(bytes) => {
                            let _ = socket.write_all(&bytes).await;
                        }
                        None => std::future::pending().await,
                    }
                });
            }
        });
        (url, hits)
    }

    fn http(status: &str, headers: &str, body: &str) -> Option<Vec<u8>> {
        let len = body.len();
        Some(
            format!("HTTP/1.1 {status}\r\n{headers}content-length: {len}\r\nconnection: close\r\n\r\n{body}")
                .into_bytes(),
        )
    }

    fn quick(url: &Url) -> Call {
        let mut call = Call::get(url.clone());
        call.limits = Limits {
            attempt: Duration::from_millis(300),
            total: Duration::from_secs(3),
            max_bytes: 1000,
            first_backoff: Duration::from_millis(5),
            pause: Duration::from_millis(400),
        };
        call
    }

    async fn code(net: &Net, call: Call) -> Code {
        net.send(call).await.and_then(Reply::ok).unwrap_err().code
    }

    #[tokio::test]
    async fn a_mute_server_times_out_after_three_tries() {
        let (url, hits) = server(|_| None).await;
        let start = Instant::now();
        assert_eq!(
            code(&Net::new().unwrap(), quick(&url)).await,
            Code::UpstreamTimeout
        );
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn the_total_time_is_a_hard_limit() {
        let (url, _) = server(|_| None).await;
        let mut call = quick(&url);
        call.limits.attempt = Duration::from_secs(60);
        call.limits.total = Duration::from_millis(200);
        let start = Instant::now();
        assert_eq!(
            code(&Net::new().unwrap(), call).await,
            Code::UpstreamTimeout
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_server_that_drips_its_answer_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let head = "HTTP/1.1 200 OK\r\ncontent-length: 900\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    while socket.write_all(b"a").await.is_ok() {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                });
            }
        });
        assert_eq!(
            code(&Net::new().unwrap(), quick(&url)).await,
            Code::UpstreamTimeout
        );
    }

    #[tokio::test]
    async fn a_passing_failure_is_retried() {
        let (url, hits) = server(|n| match n {
            0 => http("500 Oops", "", ""),
            1 => http("429 Slow", "retry-after: 0\r\n", ""),
            _ => http("200 OK", "", "fine"),
        })
        .await;
        let reply = Net::new()
            .unwrap()
            .send(quick(&url))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(reply.body, "fine");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_client_error_is_not_retried() {
        let (url, hits) = server(|_| http("403 No", "", "{}")).await;
        let error = Net::new()
            .unwrap()
            .send(quick(&url))
            .await
            .and_then(Reply::ok)
            .unwrap_err();
        assert_eq!((error.code, error.retryable), (Code::UpstreamError, false));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_post_is_sent_once_unless_it_was_refused() {
        let (url, hits) = server(|_| http("500 Oops", "", "")).await;
        let mut post = quick(&url);
        post.method = Method::POST;
        post.repeatable = false;
        let net = Net::new().unwrap();
        assert_eq!(code(&net, post.clone()).await, Code::UpstreamError);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let (url, hits) = server(|n| match n {
            0 => http("429 Slow", "retry-after: 0\r\n", ""),
            _ => http("200 OK", "", "done"),
        })
        .await;
        post.url = url;
        assert_eq!(net.send(post).await.unwrap().body, "done");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_long_retry_after_pauses_the_service_without_a_burst() {
        let (url, hits) = server(|_| http("429 Slow", "retry-after: 60\r\n", "")).await;
        let net = Net::new().unwrap();
        for _ in 0..10 {
            assert_eq!(code(&net, quick(&url)).await, Code::UpstreamRateLimited);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(net.paused_services(), [service_of(&url)]);
        // Another service of the same machine goes on.
        let (other, _) = server(|_| http("200 OK", "", "fine")).await;
        assert_eq!(net.send(quick(&other)).await.unwrap().body, "fine");
    }

    #[tokio::test]
    async fn a_service_that_keeps_failing_is_paused_then_tried_again() {
        let (url, hits) = server(|n| match n {
            0..15 => http("503 Down", "", ""),
            _ => http("200 OK", "", "back"),
        })
        .await;
        let net = Net::new().unwrap();
        for _ in 0..5 {
            assert_eq!(code(&net, quick(&url)).await, Code::UpstreamError);
        }
        assert_eq!(code(&net, quick(&url)).await, Code::UpstreamPaused);
        assert_eq!(hits.load(Ordering::SeqCst), 15);
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(net.send(quick(&url)).await.unwrap().body, "back");
        assert!(net.paused_services().is_empty());
    }

    #[tokio::test]
    async fn giant_answers_are_cut_short() {
        let net = Net::new().unwrap();
        let (announced, _) = server(|_| http("200 OK", "", &"a".repeat(5000))).await;
        assert_eq!(code(&net, quick(&announced)).await, Code::UpstreamTooLarge);
        let (hidden, _) = server(|_| {
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n";
            Some([head.as_bytes(), &[b'a'; 5000]].concat())
        })
        .await;
        assert_eq!(code(&net, quick(&hidden)).await, Code::UpstreamTooLarge);
    }

    #[tokio::test]
    async fn cut_json_is_an_error_that_does_not_quote_the_answer() {
        let (url, _) = server(|_| http("200 OK", "", "{\"key\": \"SECRET")).await;
        let reply = Net::new().unwrap().send(quick(&url)).await.unwrap();
        let error = reply.json::<serde_json::Value>().unwrap_err();
        assert_eq!(error.code, Code::UpstreamInvalid);
        assert!(!error.message.contains("SECRET"));

        let (url, _) =
            server(|_| Some(b"HTTP/1.1 200 OK\r\ncontent-length: 500\r\n\r\n{\"a\":".to_vec()))
                .await;
        let error = code(&Net::new().unwrap(), quick(&url)).await;
        assert!(
            matches!(error, Code::UpstreamUnreachable | Code::UpstreamInvalid),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn identical_requests_are_grouped() {
        let (url, hits) = server(|_| {
            std::thread::sleep(Duration::from_millis(50));
            http("200 OK", "", "one")
        })
        .await;
        let net = Net::new().unwrap();
        let calls = (0..20).map(|_| net.send(quick(&url)));
        for reply in futures::future::join_all(calls).await {
            assert_eq!(reply.unwrap().body, "one");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        net.send(quick(&url)).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2, "only while in flight");
    }

    #[tokio::test]
    async fn one_caller_leaving_does_not_cancel_the_others() {
        let (url, _) = server(|_| {
            std::thread::sleep(Duration::from_millis(100));
            http("200 OK", "", "one")
        })
        .await;
        let net = Net::new().unwrap();
        let first = net.send(quick(&url));
        let second = tokio::spawn({
            let (net, call) = (net.clone(), quick(&url));
            async move { net.send(call).await }
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(20), first)
                .await
                .is_err()
        );
        assert_eq!(second.await.unwrap().unwrap().body, "one");
    }

    #[tokio::test]
    async fn an_addon_cannot_send_us_to_the_private_network() {
        let (inside, hits) = server(|_| http("200 OK", "", "router admin")).await;
        let net = Net::new().unwrap();
        for given in [
            inside.as_str().to_owned(),
            inside.as_str().replace("127.0.0.1", "localhost"),
            "http://192.168.1.1/".to_owned(),
            "http://[::1]/".to_owned(),
            "http://[::ffff:127.0.0.1]/".to_owned(),
            "http://100.100.100.100/".to_owned(),
            "file:///etc/passwd".to_owned(),
        ] {
            let mut call = quick(&Url::parse(&given).unwrap());
            call.given_by = Some(Url::parse("https://addon.example/manifest.json").unwrap());
            assert_eq!(code(&net, call).await, Code::BlockedAddress, "{given}");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(net.send(quick(&inside)).await.unwrap().body, "router admin");
    }

    #[tokio::test]
    async fn a_redirect_is_followed_but_not_to_another_private_host() {
        let (inside, hits) = server(|_| http("200 OK", "", "in")).await;
        let there = inside.as_str().to_owned();
        let same_host = format!("location: {there}\r\n");
        let (url, _) = server(move |_| http("302 Found", &same_host, "")).await;
        let net = Net::new().unwrap();
        let reply = net.send(quick(&url)).await.unwrap();
        assert_eq!((reply.body.as_ref(), reply.url), (&b"in"[..], inside));

        let elsewhere = format!("location: {}\r\n", there.replace("127.0.0.1", "127.0.0.2"));
        let (url, _) = server(move |_| http("302 Found", &elsewhere, "")).await;
        assert_eq!(code(&net, quick(&url)).await, Code::BlockedAddress);
        let (url, _) = server(|_| http("302 Found", "location: /x\r\n", "")).await;
        assert_eq!(code(&net, quick(&url)).await, Code::UpstreamInvalid);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_redirect_to_another_host_keeps_the_range_but_not_the_credentials() {
        let url = |text: &str| Url::parse(text).unwrap();
        let mut call = Call::get(url("https://a.example/video"));
        for name in ["range", "referer", "authorization", "cookie"] {
            call.headers.insert(name, "x".parse().unwrap());
        }
        let names = |url: Url| {
            let mut names: Vec<_> = headers_for(&url, &call)
                .keys()
                .map(|n| n.to_string())
                .collect();
            names.sort();
            names
        };
        let all = ["authorization", "cookie", "range", "referer"];
        assert_eq!(names(url("https://a.example/other")), all);
        assert_eq!(names(url("https://b.example/video")), ["range", "referer"]);
    }

    #[test]
    fn a_public_addon_is_never_trusted_with_its_own_name() {
        let url = |text: &str| Url::parse(text).unwrap();
        let mut call = Call::get(url("http://evil.example:8080/admin"));
        assert!(call.may_be_private("evil.example"), "typed by the user");
        call.given_by = Some(url("https://evil.example/manifest.json"));
        assert!(!call.may_be_private("evil.example"));
        for inside in [
            "192.168.1.5",
            "nas",
            "nas.local",
            "pc.tail1234.ts.net",
            "localhost",
            "[::1]",
        ] {
            call.given_by = Some(url(&format!("http://{inside}/manifest.json")));
            assert!(call.may_be_private(inside), "{inside}");
            assert!(!call.may_be_private("192.168.1.1"), "{inside}");
        }
    }

    #[test]
    fn knows_public_addresses() {
        for ip in [
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "64:ff9b::101:101",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "2001:db8::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}
