use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use film_core::catalog::home::{Home, RowChange, RowSetting};

use crate::api::Api;
use crate::error::{ApiResult, Json};

/// The home page. Rows that are empty, hidden or broken are left out. `content_updated` announces
/// what arrives late.
#[utoipa::path(get, path = "/v1/home", tag = "home", operation_id = "getHome",
    responses((status = 200, body = Home)))]
pub async fn home(State(api): State<Api>) -> ApiResult<impl IntoResponse> {
    let json = [(header::CONTENT_TYPE, "application/json")];
    Ok((json, api.core.home().await?.json.clone()))
}

/// Every row there can be, in order, the hidden ones included.
#[utoipa::path(get, path = "/v1/home/rows", tag = "home", operation_id = "listHomeRows",
    responses((status = 200, body = [RowSetting])))]
pub async fn rows(State(api): State<Api>) -> ApiResult<Json<Vec<RowSetting>>> {
    Ok(Json(api.core.home_rows().await?))
}

/// Move, hide or rename rows. The changes are applied one after the other.
#[utoipa::path(patch, path = "/v1/home/rows", tag = "home", operation_id = "changeHomeRows",
    request_body = [RowChange], responses((status = 200, body = [RowSetting])))]
pub async fn change_rows(
    State(api): State<Api>,
    Json(changes): Json<Vec<RowChange>>,
) -> ApiResult<Json<Vec<RowSetting>>> {
    Ok(Json(api.core.change_home_rows(&changes).await?))
}
