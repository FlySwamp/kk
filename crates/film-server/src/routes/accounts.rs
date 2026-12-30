use axum::extract::State;
use axum::http::StatusCode;
use film_core::services::accounts::{Account, Provider};
use film_core::storage::secret::Secret;
use serde::Deserialize;
use utoipa::ToSchema;

use crate::api::Api;
use crate::error::{ApiResult, Json, Path};

#[derive(Deserialize, ToSchema)]
pub struct AccountKey {
    #[schema(value_type = String)]
    key: Secret,
}

/// Every service that can be connected.
#[utoipa::path(get, path = "/v1/accounts", tag = "accounts", operation_id = "listAccounts",
    responses((status = 200, body = [Account])))]
pub async fn list(State(api): State<Api>) -> ApiResult<Json<Vec<Account>>> {
    Ok(Json(api.core.accounts().await?))
}

/// Connect an account. The key is checked first, and kept only if the service accepts it.
#[utoipa::path(put, path = "/v1/accounts/{provider}", tag = "accounts",
    operation_id = "connectAccount", params(("provider" = Provider, Path)),
    request_body = AccountKey, responses((status = 200, body = Account)))]
pub async fn connect(
    State(api): State<Api>,
    Path(provider): Path<Provider>,
    Json(body): Json<AccountKey>,
) -> ApiResult<Json<Account>> {
    Ok(Json(api.core.connect(provider, &body.key).await?))
}

#[utoipa::path(delete, path = "/v1/accounts/{provider}", tag = "accounts",
    operation_id = "disconnectAccount", params(("provider" = Provider, Path)),
    responses((status = 204)))]
pub async fn disconnect(
    State(api): State<Api>,
    Path(provider): Path<Provider>,
) -> ApiResult<StatusCode> {
    api.core.disconnect(provider).await?;
    Ok(StatusCode::NO_CONTENT)
}
