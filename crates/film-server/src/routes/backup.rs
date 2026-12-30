use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::header;
use axum::response::IntoResponse;
use film_core::user::backup::{Backup, Restored, damaged};

use crate::api::Api;
use crate::error::{ApiError, ApiResult, Json};

/// Everything the user did, in one file to keep. No key, token or addon link is in it.
#[utoipa::path(post, path = "/v1/backup", tag = "backup", operation_id = "makeBackup",
    responses((status = 200, body = Backup)))]
pub async fn make(State(api): State<Api>) -> ApiResult<impl IntoResponse> {
    let backup = api.core.export().await?;
    let name = format!("attachment; filename=\"{}\"", backup.file_name());
    Ok(([(header::CONTENT_DISPOSITION, name)], Json(backup)))
}

/// Replaces what the user did by what a backup holds, all of it or nothing. Installed addons stay;
/// the others come back without their link.
///
/// Send the file exactly as it was given: read and written again by a program, its numbers can
/// change shape, and it is then refused as damaged.
#[utoipa::path(post, path = "/v1/restore", tag = "backup", operation_id = "restoreBackup",
    request_body = Backup, responses((status = 200, body = Restored)))]
pub async fn restore(
    State(api): State<Api>,
    body: Result<axum::Json<Backup>, JsonRejection>,
) -> ApiResult<Json<Restored>> {
    let axum::Json(backup) = body.map_err(|rejection| match rejection {
        JsonRejection::JsonSyntaxError(_) | JsonRejection::JsonDataError(_) => damaged().into(),
        other => ApiError::from(other),
    })?;
    Ok(Json(api.core.import(backup).await?))
}
