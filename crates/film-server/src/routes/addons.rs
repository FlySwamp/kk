use axum::extract::State;
use axum::http::StatusCode;
use film_core::catalog::addons::{Addon, AddonChanges};
use film_core::storage::secret::Secret;
use serde::Deserialize;
use utoipa::ToSchema;

use crate::api::Api;
use crate::error::{ApiResult, Json, Path};

#[derive(Deserialize, ToSchema)]
pub struct NewAddon {
    /// `https://` or `stremio://` link. A page ending in `/configure` works too.
    #[schema(value_type = String)]
    link: Secret,
}

/// Installed addons, in order.
#[utoipa::path(get, path = "/v1/addons", tag = "addons", operation_id = "listAddons",
    responses((status = 200, body = [Addon])))]
pub async fn list(State(api): State<Api>) -> ApiResult<Json<Vec<Addon>>> {
    Ok(Json(api.core.addons().await?))
}

/// Add an addon by its link. The same link twice gives the same addon.
#[utoipa::path(post, path = "/v1/addons", tag = "addons", operation_id = "addAddon",
    request_body = NewAddon, responses((status = 200, body = Addon)))]
pub async fn add(State(api): State<Api>, Json(new): Json<NewAddon>) -> ApiResult<Json<Addon>> {
    Ok(Json(api.core.add_addon(&new.link).await?))
}

/// Switch on or off, move, or give a new link.
#[utoipa::path(patch, path = "/v1/addons/{id}", tag = "addons", operation_id = "changeAddon",
    params(("id" = String, Path)), request_body = AddonChanges,
    responses((status = 200, body = Addon)))]
pub async fn change(
    State(api): State<Api>,
    Path(id): Path<String>,
    Json(changes): Json<AddonChanges>,
) -> ApiResult<Json<Addon>> {
    Ok(Json(api.core.change_addon(&id, changes).await?))
}

#[utoipa::path(delete, path = "/v1/addons/{id}", tag = "addons", operation_id = "removeAddon",
    params(("id" = String, Path)), responses((status = 204)))]
pub async fn remove(State(api): State<Api>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    api.core.remove_addon(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Read the description of the addon again. Also done on its own once a day.
#[utoipa::path(post, path = "/v1/addons/{id}/refresh", tag = "addons",
    operation_id = "refreshAddon", params(("id" = String, Path)),
    responses((status = 200, body = Addon)))]
pub async fn refresh(State(api): State<Api>, Path(id): Path<String>) -> ApiResult<Json<Addon>> {
    Ok(Json(api.core.refresh_addon(&id).await?))
}
