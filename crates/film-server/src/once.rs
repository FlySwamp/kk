//! `Idempotency-Key`: a repeated `POST` gets the first answer and does nothing twice.

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use film_core::error::Code;

use crate::api::Api;
use crate::error::ApiError;

const MAX_KEY_LEN: usize = 200;
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;

pub async fn replay(State(api): State<Api>, request: Request, next: Next) -> Response {
    let key = match request.headers().get("idempotency-key") {
        // A backup made twice does no harm, and can be larger than a kept answer.
        Some(key) if request.method() == Method::POST && request.uri().path() != "/v1/backup" => {
            key.to_str().unwrap_or("").to_owned()
        }
        _ => return next.run(request).await,
    };
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        let message = format!("Idempotency-Key must have 1 to {MAX_KEY_LEN} visible characters");
        return ApiError::new(Code::InvalidRequest, message).into_response();
    }
    let route = request.uri().path().to_owned();
    let gate = api.gates.get(&format!("{route} {key}"));
    let _turn = gate.lock().await;
    match api.core.past_answer(&key, &route).await {
        Ok(Some((status, body))) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let json = [(header::CONTENT_TYPE, "application/json")];
            return (status, json, body).into_response();
        }
        Ok(None) => {}
        Err(error) => return ApiError::from(error).into_response(),
    }
    let response = next.run(request).await;
    // A failure may be a passing one: the same key can try again.
    if !response.status().is_success() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(body) = to_bytes(body, MAX_ANSWER_BYTES).await else {
        return ApiError::new(Code::Internal, "the answer is too large to be kept").into_response();
    };
    let status = parts.status.as_u16();
    if let Err(error) = api.core.keep_answer(&key, &route, status, &body).await {
        tracing::warn!(%error, "answer not kept");
    }
    Response::from_parts(parts, Body::from(body))
}
