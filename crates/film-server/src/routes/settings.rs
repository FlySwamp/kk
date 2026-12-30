use std::collections::BTreeMap;

use axum::extract::State;
use axum::http::StatusCode;
use film_core::user::settings::{Setting, Settings, schema};
use serde_json::Value;

use crate::api::Api;
use crate::error::{ApiResult, Json, Path};

/// The value of every setting, by id.
#[utoipa::path(get, path = "/v1/settings", tag = "settings", operation_id = "getSettings",
    responses((status = 200, body = Settings)))]
pub async fn list(State(api): State<Api>) -> ApiResult<Json<Settings>> {
    Ok(Json(api.core.settings().await?.as_ref().clone()))
}

/// Change some settings, by id. `null` gives back the default value. One wrong value, and nothing
/// changes.
#[utoipa::path(patch, path = "/v1/settings", tag = "settings", operation_id = "changeSettings",
    request_body = BTreeMap<String, Value>, responses((status = 200, body = Settings)))]
pub async fn change(
    State(api): State<Api>,
    Json(changes): Json<BTreeMap<String, Value>>,
) -> ApiResult<Json<Settings>> {
    let settings = api.core.change_settings(&changes).await?;
    Ok(Json(settings.as_ref().clone()))
}

/// What the settings are: enough to build a menu.
#[utoipa::path(get, path = "/v1/settings/schema", tag = "settings",
    operation_id = "describeSettings", responses((status = 200, body = [Setting])))]
pub async fn describe() -> Json<Vec<Setting>> {
    Json(schema())
}

/// Something the interface kept.
#[utoipa::path(get, path = "/v1/client-state/{client}/{key}", tag = "settings",
    operation_id = "getClientState", params(("client" = String, Path), ("key" = String, Path)),
    responses((status = 200, body = Value)))]
pub async fn client_state(
    State(api): State<Api>,
    Path((client, key)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    Ok(Json(api.core.client_state(&client, &key).await?))
}

/// Keep any JSON value, 64 KB at most: a theme, the size of the posters...
#[utoipa::path(put, path = "/v1/client-state/{client}/{key}", tag = "settings",
    operation_id = "setClientState", params(("client" = String, Path), ("key" = String, Path)),
    request_body = Value, responses((status = 204)))]
pub async fn set_client_state(
    State(api): State<Api>,
    Path((client, key)): Path<(String, String)>,
    Json(value): Json<Value>,
) -> ApiResult<StatusCode> {
    api.core.set_client_state(&client, &key, &value).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/v1/client-state/{client}/{key}", tag = "settings",
    operation_id = "removeClientState", params(("client" = String, Path), ("key" = String, Path)),
    responses((status = 204)))]
pub async fn remove_client_state(
    State(api): State<Api>,
    Path((client, key)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    api.core.remove_client_state(&client, &key).await?;
    Ok(StatusCode::NO_CONTENT)
}
