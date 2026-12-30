use axum::extract::State;
use axum::response::{IntoResponse, Response};
use film_core::catalog::content::{Browse, Catalog, Meta, More, Page, SearchResults};
use serde::Deserialize;
use utoipa::IntoParams;

use crate::api::Api;
use crate::error::{ApiResult, Json, Path, Query};

/// Everything that can be browsed, in the order of the addons.
#[utoipa::path(get, path = "/v1/catalogs", tag = "content", operation_id = "listCatalogs",
    responses((status = 200, body = [Catalog])))]
pub async fn catalogs(State(api): State<Api>) -> ApiResult<Json<Vec<Catalog>>> {
    Ok(Json(api.core.catalogs().await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BrowseQuery {
    genre: Option<String>,
    search: Option<String>,
    /// `next_cursor` of the previous page.
    cursor: Option<String>,
    /// 100 when absent, 200 at most.
    limit: Option<usize>,
}

#[utoipa::path(get, path = "/v1/catalogs/{addon}/{type}/{id}", tag = "content",
    operation_id = "browseCatalog",
    params(("addon" = String, Path), ("type" = String, Path), ("id" = String, Path), BrowseQuery),
    responses((status = 200, body = Page)))]
pub async fn browse(
    State(api): State<Api>,
    Path((addon, kind, id)): Path<(String, String, String)>,
    Query(query): Query<BrowseQuery>,
) -> ApiResult<Json<Page>> {
    let browse = Browse {
        search: query.search,
        genre: query.genre,
        cursor: query.cursor,
        limit: query.limit,
    };
    Ok(Json(api.core.browse(&addon, &kind, &id, &browse).await?))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchQuery {
    q: String,
    /// Only this type: `movie`, `series`...
    r#type: Option<String>,
}

/// Search in all the addons. The ones that do not answer in time are listed in `problems`.
#[utoipa::path(get, path = "/v1/search", tag = "content", operation_id = "search",
    params(SearchQuery), responses((status = 200, body = SearchResults)))]
pub async fn search(
    State(api): State<Api>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<SearchResults>> {
    Ok(Json(
        api.core.search(&query.q, query.r#type.as_deref()).await?,
    ))
}

/// The page of a title: description, seasons, episodes.
#[utoipa::path(get, path = "/v1/meta/{type}/{id}", tag = "content", operation_id = "getMeta",
    params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 200, body = Meta)))]
pub async fn meta(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<Response> {
    let meta = api.core.meta(&kind, &id).await?;
    // Whoever opens the page of a movie often plays it: look for its sources right away.
    if meta.episodes.is_empty() && !meta.live {
        let _ = api.core.hunt(&kind, &meta.default_video_id).await;
    }
    Ok(Json(meta.as_ref()).into_response())
}

/// Cast, keywords, similar titles. From TMDB when an account is connected.
#[utoipa::path(get, path = "/v1/meta/{type}/{id}/more", tag = "content",
    operation_id = "getMoreMeta", params(("type" = String, Path), ("id" = String, Path)),
    responses((status = 200, body = More)))]
pub async fn more(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, String)>,
) -> ApiResult<Json<More>> {
    Ok(Json(api.core.more(&kind, &id).await?))
}
