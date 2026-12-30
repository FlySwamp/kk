use std::path::PathBuf;

use axum::extract::State;
use film_core::error::Error;
use film_core::storage::secret::Secret;
use film_core::user::import::{Imported, StremioLogin};
use serde::Deserialize;
use utoipa::ToSchema;

use crate::api::Api;
use crate::error::{ApiResult, Json};

/// `email` and `password`, or `auth_key`.
#[derive(Deserialize, ToSchema)]
pub struct StremioAccount {
    email: Option<String>,
    #[schema(value_type = Option<String>)]
    password: Option<Secret>,
    #[schema(value_type = Option<String>)]
    auth_key: Option<Secret>,
    /// Also install the addons of the account. True when absent.
    #[serde(default = "yes")]
    addons: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct NuvioFolder {
    /// Where Nuvio keeps its data, on the computer of the backend. Its usual place when absent.
    #[schema(value_type = Option<String>)]
    folder: Option<PathBuf>,
    /// 1 when absent.
    #[serde(default = "first")]
    profile: u32,
    /// Also install its addons. True when absent.
    #[serde(default = "yes")]
    addons: bool,
}

fn yes() -> bool {
    true
}

fn first() -> u32 {
    1
}

/// Brings what a Stremio account holds: watched, where it was left, the list and the addons.
/// Nothing about the account is kept. Importing again adds only what is new.
#[utoipa::path(post, path = "/v1/import/stremio", tag = "import", operation_id = "importStremio",
    request_body = StremioAccount, responses((status = 200, body = Imported)))]
pub async fn stremio(
    State(api): State<Api>,
    Json(body): Json<StremioAccount>,
) -> ApiResult<Json<Imported>> {
    let login = match (body.email, body.password, body.auth_key) {
        (Some(email), Some(password), None) => StremioLogin::Password { email, password },
        (None, None, Some(key)) => StremioLogin::Key(key),
        _ => return Err(Error::invalid("give email and password, or auth_key").into()),
    };
    Ok(Json(api.core.import_stremio(&login, body.addons).await?))
}

/// The same from the data of Nuvio Desktop on the computer of the backend.
#[utoipa::path(post, path = "/v1/import/nuvio", tag = "import", operation_id = "importNuvio",
    request_body = NuvioFolder, responses((status = 200, body = Imported)))]
pub async fn nuvio(
    State(api): State<Api>,
    Json(body): Json<NuvioFolder>,
) -> ApiResult<Json<Imported>> {
    let folder = body.folder.as_deref();
    let done = api.core.import_nuvio(folder, body.profile, body.addons);
    Ok(Json(done.await?))
}
