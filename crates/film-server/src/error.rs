use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use film_core::error::{Attempt, Code, Error};
use serde::Serialize;
use utoipa::ToSchema;

pub type ApiResult<T> = Result<T, ApiError>;

tokio::task_local! {
    pub static REQUEST_ID: String;
}

/// The only shape of an error in this API.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = Error)]
pub struct ApiError {
    pub code: Code,
    /// For developers. Interfaces choose their own words from `code`.
    pub message: String,
    /// The same request may work later.
    pub retryable: bool,
    /// Also in the logs of the backend.
    pub request_id: String,
    /// Only for `/play`: every source tried or put aside, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        Self {
            code: error.code,
            message: error.message,
            retryable: error.retryable,
            attempts: error.attempts,
            request_id: REQUEST_ID.try_with(Clone::clone).unwrap_or_default(),
        }
    }
}

impl ApiError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error::new(code, message).into()
    }

    fn status(&self) -> StatusCode {
        match self.code {
            Code::InvalidRequest => StatusCode::BAD_REQUEST,
            Code::Unauthorized => StatusCode::UNAUTHORIZED,
            Code::ForbiddenOrigin => StatusCode::FORBIDDEN,
            Code::NotFound | Code::NoSources | Code::SessionGone => StatusCode::NOT_FOUND,
            Code::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Code::AddonInvalid
            | Code::AddonNeedsConfiguration
            | Code::AddonNeedsLink
            | Code::BackupDamaged
            | Code::AccountKeyInvalid
            | Code::AccountPlanInsufficient
            | Code::AccountLimitReached
            | Code::DebridMissing
            | Code::NotCached
            | Code::NobodyShares
            | Code::FileNotFound
            | Code::SourceRefused
            | Code::SourceUnsupported
            | Code::DeviceUnsupported
            | Code::WrongEpisode
            | Code::HiddenBySettings
            | Code::LinkDead
            | Code::AllSourcesFailed
            | Code::BlockedAddress => StatusCode::UNPROCESSABLE_ENTITY,
            Code::UpstreamTimeout => StatusCode::GATEWAY_TIMEOUT,
            Code::UpstreamRateLimited | Code::UpstreamPaused => StatusCode::SERVICE_UNAVAILABLE,
            Code::UpstreamUnreachable
            | Code::UpstreamError
            | Code::UpstreamInvalid
            | Code::UpstreamTooLarge => StatusCode::BAD_GATEWAY,
            Code::StorageFull => StatusCode::INSUFFICIENT_STORAGE,
            Code::StorageCorrupt | Code::StorageError | Code::KeyUnavailable | Code::Internal => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status.is_server_error() {
            tracing::warn!(code = ?self.code, message = %self.message, "request failed");
        }
        (status, axum::Json(self)).into_response()
    }
}

/// `axum` extractors whose rejections use our error shape.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
pub struct Json<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(ApiError))]
pub struct Path<T>(pub T);

#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Query), rejection(ApiError))]
pub struct Query<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        let code = match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => Code::TooLarge,
            _ => Code::InvalidRequest,
        };
        // The detail can quote the body, which may hold a key: only name the line and column.
        let message = match &rejection {
            JsonRejection::JsonDataError(_) => "the JSON body does not have the expected fields",
            JsonRejection::JsonSyntaxError(_) => "the body is not valid JSON",
            JsonRejection::MissingJsonContentType(_) => "expected content-type: application/json",
            _ => "the body cannot be read",
        };
        Self::new(code, message)
    }
}

impl From<PathRejection> for ApiError {
    fn from(rejection: PathRejection) -> Self {
        Self::new(Code::InvalidRequest, rejection.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(rejection: QueryRejection) -> Self {
        Self::new(Code::InvalidRequest, rejection.body_text())
    }
}
