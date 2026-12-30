use axum::extract::State;
use axum::http::StatusCode;
use film_core::playback::next::{Next, ToSkip};
use film_core::playback::play::Tracks;
use film_core::watching::lists::{Continue, Feedback, HistoryPage, LibraryPage, TitleState, Which};
use film_core::watching::progress::{Beat, Progress};
use film_core::watching::releases::Release;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use crate::api::Api;
use crate::error::{ApiResult, Json, Path, Query};

/// News of the player: every 10 seconds, and at each pause, jump and end. Sending one twice, late or
/// in disorder does no harm.
#[utoipa::path(post, path = "/v1/sessions/{session}/progress", tag = "watching",
    operation_id = "sendProgress", params(("session" = String, Path)), request_body = Beat,
    responses((status = 200, body = Progress)))]
pub async fn progress(
    State(api): State<Api>,
    Path(session): Path<String>,
    Json(beat): Json<Beat>,
) -> ApiResult<Json<Progress>> {
    Ok(Json(api.core.progress(&session, &beat).await?))
}

#[derive(Default, Deserialize, ToSchema)]
pub struct Stop {
    /// The last news of the player.
    last: Option<Beat>,
}

/// The user left the player. A video served by the backend stops being served.
#[utoipa::path(post, path = "/v1/sessions/{session}/stop", tag = "watching",
    operation_id = "stopSession", params(("session" = String, Path)), request_body = Stop,
    responses((status = 200, body = Progress)))]
pub async fn stop(
    State(api): State<Api>,
    Path(session): Path<String>,
    Json(stop): Json<Stop>,
) -> ApiResult<Json<Progress>> {
    Ok(Json(api.core.stop(&session, stop.last.as_ref()).await?))
}

/// The parts of the video that can be skipped: recap, intro, credits. Ask again after a jump
/// backwards: a part already passed is never skipped by itself a second time.
#[utoipa::path(get, path = "/v1/sessions/{session}/segments", tag = "watching",
    operation_id = "listSegments", params(("session" = String, Path)),
    responses((status = 200, body = [ToSkip])))]
pub async fn segments(
    State(api): State<Api>,
    Path(session): Path<String>,
) -> ApiResult<Json<Vec<ToSkip>>> {
    Ok(Json(api.core.parts_to_skip(&session).await?))
}

/// The next episode, when to offer it and whether it starts by itself. Its source is looked for a
/// few minutes before the end: `/play` then starts it at once.
#[utoipa::path(get, path = "/v1/sessions/{session}/next", tag = "watching",
    operation_id = "getNext", params(("session" = String, Path)),
    responses((status = 200, body = Next)))]
pub async fn next(State(api): State<Api>, Path(session): Path<String>) -> ApiResult<Json<Next>> {
    Ok(Json(api.core.next(&session).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Window {
    /// A week ago when absent.
    from: Option<i64>,
    /// 37 days after `from` when absent, 400 at most.
    to: Option<i64>,
}

/// Episodes of the followed series, by date: the ones in the list, and the ones being watched.
#[utoipa::path(get, path = "/v1/calendar", tag = "watching", operation_id = "getCalendar",
    params(Window), responses((status = 200, body = [Release])))]
pub async fn calendar(
    State(api): State<Api>,
    Query(window): Query<Window>,
) -> ApiResult<Json<Vec<Release>>> {
    Ok(Json(api.core.calendar(window.from, window.to).await?))
}

/// Keep the sound and the subtitles chosen in the player. `/play` gives them back for every episode
/// of the title, and prefers sources in this language.
#[utoipa::path(put, path = "/v1/sessions/{session}/tracks", tag = "watching",
    operation_id = "setTracks", params(("session" = String, Path)), request_body = Tracks,
    responses((status = 204)))]
pub async fn set_tracks(
    State(api): State<Api>,
    Path(session): Path<String>,
    Json(tracks): Json<Tracks>,
) -> ApiResult<StatusCode> {
    api.core.set_tracks(&session, &tracks).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Limit {
    /// 20 when absent, 50 at most.
    limit: Option<usize>,
}

/// What to watch now: videos left in the middle, and next episodes.
#[utoipa::path(get, path = "/v1/continue", tag = "watching", operation_id = "listContinue",
    params(Limit), responses((status = 200, body = [Continue])))]
pub async fn list_continue(
    State(api): State<Api>,
    Query(query): Query<Limit>,
) -> ApiResult<Json<Vec<Continue>>> {
    Ok(Json(api.core.continue_watching(query.limit).await?))
}

/// Take a title out of "continue" until it is watched again. Its history stays.
#[utoipa::path(delete, path = "/v1/continue/{type}/{id}", tag = "watching",
    operation_id = "dismissContinue", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn dismiss(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.dismiss(&kind, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What the user did with a title: what its play button does, the episodes watched, the opinion.
#[utoipa::path(get, path = "/v1/state/{type}/{id}", tag = "watching",
    operation_id = "getTitleState", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 200, body = TitleState)))]
pub async fn state(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<Json<TitleState>> {
    let state = api.core.title_state(&kind, &id).await?;
    // Whoever opens the page of a series often goes on with it: look for the sources right away.
    let out = |at: Option<i64>| at.is_none_or(|at| at <= film_core::now_ms());
    if let Some(action) = state.action.as_ref().filter(|a| out(a.released_at)) {
        let _ = api.core.hunt(&kind, &action.video_id).await;
    }
    Ok(Json(state))
}

/// Mark as watched a video, a season, or everything that is out.
#[utoipa::path(put, path = "/v1/watched/{type}/{id}", tag = "watching",
    operation_id = "markWatched", params(("type" = String, Path), ("id" = String, Path)),
    request_body = Which, responses((status = 200, body = TitleState)))]
pub async fn mark(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
    Json(which): Json<Which>,
) -> ApiResult<Json<TitleState>> {
    Ok(Json(api.core.mark_watched(&kind, &id, &which).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct WhichQuery {
    video_id: Option<String>,
    season: Option<u32>,
}

/// As if a video, a season or the whole title had never been opened.
#[utoipa::path(delete, path = "/v1/watched/{type}/{id}", tag = "watching",
    operation_id = "unmarkWatched",
    params(("type" = String, Path), ("id" = String, Path), WhichQuery),
    responses((status = 200, body = TitleState)))]
pub async fn unmark(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<WhichQuery>,
) -> ApiResult<Json<TitleState>> {
    let which = Which {
        video_id: query.video_id,
        season: query.season,
    };
    Ok(Json(api.core.unmark_watched(&kind, &id, &which).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
    /// 50 when absent, 200 at most.
    limit: Option<i64>,
}

/// Everything watched, newest first.
#[utoipa::path(get, path = "/v1/history", tag = "watching", operation_id = "listHistory",
    params(PageQuery), responses((status = 200, body = HistoryPage)))]
pub async fn history(
    State(api): State<Api>,
    Query(query): Query<PageQuery>,
) -> ApiResult<Json<HistoryPage>> {
    let page = api.core.history(query.cursor.as_deref(), query.limit).await;
    Ok(Json(page?))
}

#[utoipa::path(delete, path = "/v1/history", tag = "watching", operation_id = "clearHistory",
    responses((status = 204)))]
pub async fn clear_history(State(api): State<Api>) -> ApiResult<StatusCode> {
    api.core.clear_history().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Take a title out of the history, of "continue" and of the suggestions.
#[utoipa::path(delete, path = "/v1/history/{type}/{id}", tag = "watching",
    operation_id = "forgetTitle", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn forget(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.forget_title(&kind, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LibraryQuery {
    /// Only this type: `movie`, `series`...
    r#type: Option<String>,
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
    /// 50 when absent, 200 at most.
    limit: Option<i64>,
}

/// The list of the user, last added first.
#[utoipa::path(get, path = "/v1/library", tag = "watching", operation_id = "listLibrary",
    params(LibraryQuery), responses((status = 200, body = LibraryPage)))]
pub async fn library(
    State(api): State<Api>,
    Query(query): Query<LibraryQuery>,
) -> ApiResult<Json<LibraryPage>> {
    let (kind, cursor) = (query.r#type.as_deref(), query.cursor.as_deref());
    Ok(Json(api.core.library(kind, cursor, query.limit).await?))
}

/// Whether a title is in the list: 204 when it is, 404 when it is not.
#[utoipa::path(get, path = "/v1/library/{type}/{id}", tag = "watching",
    operation_id = "isInLibrary", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn in_library(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.in_library(&kind, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Add to the list. Adding twice changes nothing.
#[utoipa::path(put, path = "/v1/library/{type}/{id}", tag = "watching",
    operation_id = "addToLibrary", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn add_to_library(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.add_to_library(&kind, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/v1/library/{type}/{id}", tag = "watching",
    operation_id = "removeFromLibrary", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn remove_from_library(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.remove_from_library(&kind, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct Opinion {
    value: Feedback,
}

/// Say what you think of a title. The suggestions follow.
#[utoipa::path(put, path = "/v1/feedback/{type}/{id}", tag = "watching",
    operation_id = "setFeedback", params(("type" = String, Path), ("id" = String, Path)),
    request_body = Opinion, responses((status = 204)))]
pub async fn set_feedback(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
    Json(opinion): Json<Opinion>,
) -> ApiResult<StatusCode> {
    api.core
        .set_feedback(&kind, &id, Some(opinion.value))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/v1/feedback/{type}/{id}", tag = "watching",
    operation_id = "removeFeedback", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 204)))]
pub async fn remove_feedback(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.set_feedback(&kind, &id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
