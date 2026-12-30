//! Lets the addon protocol of stremio-core use our HTTP client.

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use futures::{Future, FutureExt, TryFutureExt, future};
use http::Request;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stremio_core::models::ctx::Ctx;
use stremio_core::models::streaming_server::StreamingServer;
use stremio_core::runtime::{ConditionalSend, Env, EnvError, EnvFuture, TryEnvFuture};
use stremio_core::types::remote_config::ClientInfo;
use stremio_core::types::resource::Link;
use url::Url;

use crate::error::{Code, Error};
use crate::network::client::{Call, Net, Reply};

/// `Env` only has static functions, so its HTTP client has to be global.
static NET: OnceLock<Net> = OnceLock::new();

pub enum StremioEnv {}

impl StremioEnv {
    /// Later calls change nothing: the first client serves the whole process.
    pub fn install(net: &Net) {
        let _ = NET.set(net.clone());
    }
}

/// `EnvError` only holds text: our error crosses it as JSON, so that its code is not lost.
pub fn env_error(error: EnvError) -> Error {
    match error {
        EnvError::Fetch(json) => serde_json::from_str(&json)
            .unwrap_or_else(|_| Error::new(Code::UpstreamError, "the addon request failed")),
        EnvError::Serde(_) => Error::new(Code::UpstreamInvalid, "the addon sent unexpected JSON"),
        _ => Error::new(
            Code::UpstreamInvalid,
            "the addon does not follow the protocol",
        ),
    }
}

fn to_env(error: Error) -> EnvError {
    EnvError::Fetch(serde_json::to_string(&error).unwrap_or_default())
}

fn unused<T: Send + 'static>() -> TryEnvFuture<T> {
    future::err(EnvError::StorageUnavailable).boxed()
}

/// OpenSubtitles gives the name of the file, which tells for which release it was made, in a field
/// that stremio-core does not know.
fn name_subtitles(answer: &mut Value) {
    let list = answer.get_mut("subtitles").and_then(Value::as_array_mut);
    for subtitle in list.into_iter().flatten() {
        let name = subtitle.get("subtitleFileName").filter(|n| n.is_string());
        if let (Some(name), None) = (name.cloned(), subtitle.get("label")) {
            subtitle["label"] = name;
        }
    }
}

/// Category of the links that carry what stremio-core does not know, for [`fact`].
const FACT: &str = "film-fact:";

/// Awards, country, end of the series, rating of each episode: stremio-core drops them. It also drops
/// the rating, the genres and the people of an addon that gives both `links` and the old fields, and
/// always the people of the old fields. They all cross it as links, which it keeps whatever they say.
fn keep_facts(answer: &mut Value) {
    let metas = match answer.get("metas") {
        Some(_) => answer["metas"].as_array_mut().map(Vec::as_mut_slice),
        None => answer.get_mut("meta").map(std::slice::from_mut),
    };
    for meta in metas.into_iter().flatten().filter_map(Value::as_object_mut) {
        let mut links = match meta.remove("links") {
            Some(Value::Array(links)) => links,
            _ => Vec::new(),
        };
        let mut found: Vec<(String, String)> = Vec::new();
        for (category, fields) in [
            ("imdb", ["imdbRating", "imdb_rating"]),
            ("Genres", ["genres", "genre"]),
            ("Cast", ["cast", "actors"]),
            ("Directors", ["director", "directors"]),
            ("Writers", ["writer", "writers"]),
        ] {
            let same = |link: &Value| {
                let known = link["category"].as_str().unwrap_or_default().to_lowercase();
                !known.is_empty() && category.to_lowercase().starts_with(&known)
            };
            if !links.iter().any(same) {
                let field = fields.iter().find_map(|name| meta.get(*name));
                found.extend(texts(field).map(|text| (category.to_owned(), text)));
            }
        }
        for name in ["awards", "country", "status", "moviedb_id"] {
            let value = meta.get(name).and_then(text);
            found.extend(value.map(|value| (format!("{FACT}{name}"), value)));
        }
        let videos = meta.get("videos").and_then(Value::as_array);
        found.extend(videos.into_iter().flatten().filter_map(|video| {
            let id = video.get("id")?.as_str()?;
            Some((format!("{FACT}rating:{id}"), text(video.get("rating")?)?))
        }));
        links.extend(found.into_iter().map(
            |(category, name)| json!({"category": category, "name": name, "url": "stremio:///"}),
        ));
        meta.insert("links".to_owned(), Value::Array(links));
    }
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// `["Drama", "Crime"]` or `"Drama, Crime"`.
fn texts(value: Option<&Value>) -> impl Iterator<Item = String> {
    let texts: Vec<String> = match value {
        Some(Value::Array(values)) => values.iter().filter_map(text).collect(),
        Some(value) => text(value)
            .iter()
            .flat_map(|text| text.split(','))
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect(),
        None => Vec::new(),
    };
    texts.into_iter()
}

/// The name and the value of a fact kept by [`keep_facts`].
pub(crate) fn fact(link: &Link) -> Option<(&str, &str)> {
    Some((link.category.strip_prefix(FACT)?, &link.name))
}

impl Env for StremioEnv {
    fn fetch<IN, OUT>(request: Request<IN>) -> TryEnvFuture<OUT>
    where
        IN: Serialize + ConditionalSend + 'static,
        OUT: for<'de> Deserialize<'de> + ConditionalSend + 'static,
    {
        let url = Url::parse(&request.uri().to_string());
        async move {
            let net = NET
                .get()
                .ok_or_else(|| Error::new(Code::Internal, "no HTTP client"))?;
            let url = url.map_err(|_| Error::invalid("the addon link is not valid"))?;
            let mut call = Call::get(url);
            // Sources can take long to find. The caller sets the real limit.
            if call.url.path().contains("/stream/") {
                call.limits.attempt = call.limits.total;
            }
            let path = call.url.path();
            let complete: Option<fn(&mut Value)> = match () {
                () if path.contains("/subtitles/") => Some(name_subtitles),
                () if path.contains("/meta/") || path.contains("/catalog/") => Some(keep_facts),
                () => None,
            };
            let reply = net.send(call).await.and_then(Reply::ok)?;
            let Some(complete) = complete else {
                return reply.json();
            };
            let mut answer = reply.json()?;
            complete(&mut answer);
            serde_json::from_value(answer)
                .map_err(|_| Error::new(Code::UpstreamInvalid, "not what the protocol promises"))
        }
        .map_err(to_env)
        .boxed()
    }

    fn now() -> DateTime<Utc> {
        std::time::SystemTime::now().into()
    }

    // The rest serves the state engine of Stremio, which we do not use.
    fn get_storage<T>(_: &str) -> TryEnvFuture<Option<T>>
    where
        T: for<'de> Deserialize<'de> + ConditionalSend + 'static,
    {
        unused()
    }
    fn set_storage<T: Serialize>(_: &str, _: Option<&T>) -> TryEnvFuture<()> {
        unused()
    }
    fn exec_concurrent<F: Future<Output = ()> + ConditionalSend + 'static>(_: F) {}
    fn exec_sequential<F: Future<Output = ()> + ConditionalSend + 'static>(_: F) {}
    fn flush_analytics() -> EnvFuture<'static, ()> {
        future::ready(()).boxed()
    }
    fn client_info() -> ClientInfo {
        ClientInfo::default()
    }
    fn analytics_context(_: &Ctx, _: &StreamingServer, _: &str) -> serde_json::Value {
        serde_json::Value::Null
    }
    #[cfg(debug_assertions)]
    fn log(_: String) {}
}
