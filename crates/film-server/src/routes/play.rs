use std::convert::Infallible;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::response::sse::{self, KeepAlive, Sse};
use film_core::error::Code;
use film_core::playback::people::Sharing;
use film_core::playback::play::{PlayRequest, Playback};
use film_core::playback::shelves::Shelves;
use film_core::playback::sources::Source;
use film_core::playback::subtitles::Subtitles;
use futures::stream::{self, Stream};
use futures::{StreamExt, future};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::api::Api;
use crate::error::{ApiResult, Json, Path, Query};

/// One message of `/streams`.
#[derive(Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamsMessage {
    /// First message: the addons being asked.
    Asking { addons: Vec<AskedAddon> },
    /// One addon answered. The list can be empty.
    Sources {
        addon_id: String,
        addon_name: String,
        sources: Vec<Source>,
    },
    /// One addon could not answer.
    Problem {
        addon_id: String,
        addon_name: String,
        code: Code,
    },
    /// Last message.
    Done,
}

#[derive(Serialize, ToSchema)]
pub struct AskedAddon {
    id: String,
    name: String,
}

/// Sources of a video, addon by addon, as soon as each one answers.
///
/// Also worth calling when a title page opens: `/play` then uses what was found.
#[utoipa::path(get, path = "/v1/streams/{type}/{video_id}", tag = "play",
    operation_id = "streamSources", params(("type" = String, Path), ("video_id" = String, Path)),
    responses((status = 200, body = StreamsMessage, content_type = "text/event-stream")))]
pub async fn streams(
    State(api): State<Api>,
    Path((kind, video_id)): Path<(String, String)>,
) -> ApiResult<Sse<impl Stream<Item = Result<sse::Event, Infallible>>>> {
    let hunt = api.core.hunt(&kind, &video_id).await?;
    let addons = hunt.asked.iter().map(|(id, name)| AskedAddon {
        id: id.clone(),
        name: name.clone(),
    });
    let asking = StreamsMessage::Asking {
        addons: addons.collect(),
    };
    let answers = stream::unfold((hunt, 0), async |(hunt, n)| {
        let answer = hunt.answer(n).await?;
        let (addon_id, addon_name) = (answer.addon_id, answer.addon_name);
        let message = match answer.result {
            Ok(found) => StreamsMessage::Sources {
                addon_id,
                addon_name,
                sources: found.into_iter().map(|c| c.source).collect(),
            },
            Err(error) => StreamsMessage::Problem {
                addon_id,
                addon_name,
                code: error.code,
            },
        };
        Some((message, (hunt, n + 1)))
    });
    let messages = stream::once(future::ready(asking))
        .chain(answers)
        .chain(stream::once(future::ready(StreamsMessage::Done)))
        .filter_map(async |message| sse::Event::default().json_data(message).ok().map(Ok))
        .take_until(api.stop.clone().cancelled_owned());
    Ok(Sse::new(messages).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ShelvesQuery {
    /// Id of the series, when `video_id` does not start with it.
    title_id: Option<String>,
    /// How long to wait for the addons: 8 seconds when absent, 20 at most, 0 for what is known now.
    wait_ms: Option<u64>,
}

/// The sources of a video, tidied up: a shelf for each quality, no duplicates, three simple choices
/// for each language, and filters. `/play` with the `source_id` of one plays it.
#[utoipa::path(get, path = "/v1/sources/{type}/{video_id}", tag = "play",
    operation_id = "listSources",
    params(("type" = String, Path), ("video_id" = String, Path), ShelvesQuery),
    responses((status = 200, body = Shelves)))]
pub async fn shelves(
    State(api): State<Api>,
    Path((kind, video_id)): Path<(String, String)>,
    Query(query): Query<ShelvesQuery>,
) -> ApiResult<Json<Shelves>> {
    let request = PlayRequest {
        title_id: query.title_id,
        ..PlayRequest::new(&kind, &video_id)
    };
    let wait = query.wait_ms.map(Duration::from_millis);
    Ok(Json(api.core.shelves(&request, wait).await?))
}

/// The play button. Answers with a video that really answers, or with the reason of each failure,
/// within the time of the setting `playback.give_up_after` (15 seconds).
#[utoipa::path(post, path = "/v1/play", tag = "play", operation_id = "play",
    request_body = PlayRequest, responses((status = 200, body = Playback)))]
pub async fn play(
    State(api): State<Api>,
    Json(request): Json<PlayRequest>,
) -> ApiResult<Json<Playback>> {
    Ok(Json(api.core.play(&request).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Pass {
    /// Already in the address given by `/play`.
    #[serde(default)]
    pass: String,
}

/// The video itself, when it goes through the backend. Accepts `Range`. Needs no token: the
/// address, given by `/play`, is only valid for one day and for this playback.
#[utoipa::path(get, path = "/v1/media/{session}", tag = "play", operation_id = "getMedia",
    params(("session" = String, Path), Pass),
    responses((status = 200, content_type = "application/octet-stream"),
        (status = 206, content_type = "application/octet-stream")))]
pub async fn media(
    State(api): State<Api>,
    Path(session): Path<String>,
    Query(query): Query<Pass>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let range = headers.get(header::RANGE).and_then(|r| r.to_str().ok());
    let media = api.core.media(&session, &query.pass, range).await?;
    let mut response = Response::new(Body::from_stream(media.body));
    *response.status_mut() = StatusCode::from_u16(media.status).unwrap_or(StatusCode::OK);
    for (name, value) in media.headers {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    }
    Ok(response)
}

/// How the torrent being watched is doing: to explain a wait. `not_found` when the video does not come
/// from the people who share it.
#[utoipa::path(get, path = "/v1/sessions/{session}/torrent", tag = "play",
    operation_id = "getTorrent", params(("session" = String, Path)),
    responses((status = 200, body = Sharing)))]
pub async fn torrent(
    State(api): State<Api>,
    Path(session): Path<String>,
) -> ApiResult<Json<Sharing>> {
    Ok(Json(api.core.sharing(&session).await?))
}

/// Subtitles for a playback, the best first: those that came with the source and those of the
/// addons. Subtitles inside the video are not listed: the player knows them.
#[utoipa::path(get, path = "/v1/sessions/{session}/subtitles", tag = "play",
    operation_id = "listSubtitles", params(("session" = String, Path)),
    responses((status = 200, body = Subtitles)))]
pub async fn subtitles(
    State(api): State<Api>,
    Path(session): Path<String>,
) -> ApiResult<Json<Subtitles>> {
    Ok(Json(api.core.subtitles(&session).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SubtitlePass {
    /// Already in the address given by the list of subtitles.
    #[serde(default)]
    pass: String,
    /// The file as it is, only in UTF-8: to keep the styles of ASS.
    #[serde(default)]
    original: bool,
}

/// One subtitle file, as WebVTT in UTF-8. Needs no token: the address is its own proof.
#[utoipa::path(get, path = "/v1/media/{session}/subtitles", tag = "play",
    operation_id = "getSubtitles", params(("session" = String, Path), SubtitlePass),
    responses((status = 200, body = String, content_type = "text/vtt")))]
pub async fn subtitle_file(
    State(api): State<Api>,
    Path(session): Path<String>,
    Query(query): Query<SubtitlePass>,
) -> ApiResult<Response> {
    let (kind, text) = api
        .core
        .subtitle_file(&session, &query.pass, query.original)
        .await?;
    let mut response = Response::new(Body::from(text));
    if let Ok(kind) = HeaderValue::from_str(&kind) {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    Ok(response)
}
