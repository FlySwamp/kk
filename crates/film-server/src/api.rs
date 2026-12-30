//! Router, access control, and the OpenAPI contract.

use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request, State};
use axum::http::{HeaderName, HeaderValue, Method, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use film_core::error::{Code, Result};
use film_core::storage::secret::Secret;
use film_core::{Core, Gates};
use tokio_util::sync::CancellationToken;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::cors::CorsLayer;
use tracing::Instrument;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::openapi::{Content, InfoBuilder, OpenApi, OpenApiBuilder, Ref, ResponseBuilder};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::error::{ApiError, REQUEST_ID};
use crate::{once, routes};

const MAX_BODY_BYTES: usize = 1024 * 1024;
/// A backup holds years of history.
const MAX_BACKUP_BYTES: usize = 64 * 1024 * 1024;
const REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");

#[derive(Clone)]
pub struct Api {
    pub core: Core,
    pub token: Arc<Secret>,
    pub origins: Arc<[HeaderValue]>,
    pub stop: CancellationToken,
    pub started: Instant,
    pub gates: Gates,
}

fn routes() -> OpenApiRouter<Api> {
    OpenApiRouter::with_openapi(base())
        .routes(routes!(routes::system::health))
        .routes(routes!(routes::system::events))
        .routes(routes!(routes::addons::list, routes::addons::add))
        .routes(routes!(routes::addons::change, routes::addons::remove))
        .routes(routes!(routes::addons::refresh))
        .routes(routes!(routes::accounts::list))
        .routes(routes!(
            routes::accounts::connect,
            routes::accounts::disconnect
        ))
        .routes(routes!(routes::content::catalogs))
        .routes(routes!(routes::content::browse))
        .routes(routes!(routes::content::search))
        .routes(routes!(routes::content::meta))
        .routes(routes!(routes::content::more))
        .routes(routes!(routes::play::streams))
        .routes(routes!(routes::play::subtitles))
        .routes(routes!(routes::play::torrent))
        .routes(routes!(routes::play::subtitle_file))
        .routes(routes!(routes::play::shelves))
        .routes(routes!(routes::play::play))
        .routes(routes!(routes::play::media))
        .routes(routes!(routes::watching::progress))
        .routes(routes!(routes::watching::stop))
        .routes(routes!(routes::watching::set_tracks))
        .routes(routes!(routes::watching::segments))
        .routes(routes!(routes::watching::next))
        .routes(routes!(routes::watching::calendar))
        .routes(routes!(routes::watching::list_continue))
        .routes(routes!(routes::watching::dismiss))
        .routes(routes!(routes::watching::state))
        .routes(routes!(routes::watching::mark, routes::watching::unmark))
        .routes(routes!(
            routes::watching::history,
            routes::watching::clear_history
        ))
        .routes(routes!(routes::watching::forget))
        .routes(routes!(routes::watching::library))
        .routes(routes!(
            routes::watching::in_library,
            routes::watching::add_to_library,
            routes::watching::remove_from_library
        ))
        .routes(routes!(
            routes::watching::set_feedback,
            routes::watching::remove_feedback
        ))
        .routes(routes!(routes::home::home))
        .routes(routes!(routes::home::rows, routes::home::change_rows))
        .routes(routes!(routes::settings::list, routes::settings::change))
        .routes(routes!(routes::settings::describe))
        .routes(routes!(
            routes::settings::client_state,
            routes::settings::set_client_state,
            routes::settings::remove_client_state
        ))
        .routes(routes!(routes::backup::make))
        .routes(routes!(routes::import::stremio))
        .routes(routes!(routes::import::nuvio))
        .routes(routes!(routes::sport::day))
        .routes(routes!(routes::sport::teams))
        .routes(routes!(routes::sport::competitions))
        .routes(routes!(routes::sport::follow, routes::sport::unfollow))
        .routes(routes!(routes::sport::drivers))
        .routes(routes!(routes::sport::standing))
        .merge(
            OpenApiRouter::new()
                .routes(routes!(routes::backup::restore))
                .layer(DefaultBodyLimit::max(MAX_BACKUP_BYTES)),
        )
}

pub fn router(api: Api) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(api.origins.to_vec())
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static("idempotency-key"),
        ])
        .expose_headers([REQUEST_ID_HEADER])
        .max_age(std::time::Duration::from_secs(3600));
    routes()
        .split_for_parts()
        .0
        .fallback(async || ApiError::new(Code::NotFound, "no such route"))
        .method_not_allowed_fallback(async || {
            ApiError::new(Code::NotFound, "this route does not accept this method")
        })
        .layer(middleware::from_fn_with_state(api.clone(), once::replay))
        .layer(middleware::from_fn_with_state(api.clone(), access))
        .layer(CatchPanicLayer::custom(|_| {
            ApiError::new(Code::Internal, "unexpected failure").into_response()
        }))
        .layer(cors)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn(trace))
        .with_state(api)
}

/// Gives each request an id, found in its response, its error and its log lines.
async fn trace(request: Request, next: Next) -> Response {
    let id = film_core::random_id();
    let method = request.method().clone();
    // The pattern of the route, not the path: a path can hold what the user typed.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("?", |path| path.as_str())
        .to_owned();
    let span = tracing::info_span!("request", id, %method, route);
    let start = Instant::now();
    let work = async move {
        let response = next.run(request).await;
        let ms = start.elapsed().as_millis() as u64;
        tracing::info!(status = response.status().as_u16(), ms, "done");
        response
    };
    // On its own task: whoever hangs up does not stop the work in the middle, and what was asked is
    // done, such as the last position of an app that closes.
    let work = tokio::spawn(REQUEST_ID.scope(id.clone(), work.instrument(span)));
    let mut response = work
        .await
        .unwrap_or_else(|_| ApiError::new(Code::Internal, "unexpected failure").into_response());
    if let Ok(value) = HeaderValue::from_str(&id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

async fn access(State(api): State<Api>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if let Some(origin) = headers.get(header::ORIGIN)
        && !api.origins.contains(origin)
    {
        let message = "this origin is not allowed, see --allow-origin";
        return ApiError::new(Code::ForbiddenOrigin, message).into_response();
    }
    let path = request.uri().path();
    // Players only know an address: the one of a video carries its own proof.
    let open = path == "/v1/health" || path.starts_with("/v1/media/");
    if !open && !has_token(&api, &request) {
        let message = "send the header `Authorization: Bearer <token>`, see `film-server token`";
        return ApiError::new(Code::Unauthorized, message).into_response();
    }
    next.run(request).await
}

pub fn has_token(api: &Api, request: &Request) -> bool {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
        .is_some_and(|token| api.token.matches(token))
}

fn base() -> OpenApi {
    OpenApiBuilder::new()
        .info(
            InfoBuilder::new()
                .title("Film")
                .version("1")
                .description(Some(include_str!("contract.md")))
                .build(),
        )
        .build()
}

/// The contract, generated from the code.
pub fn openapi() -> OpenApi {
    let mut api = routes().into_openapi();
    let components = api.components.get_or_insert_default();
    components.security_schemes.insert(
        "token".to_owned(),
        SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()).into(),
    );
    let (name, schema) = (
        <ApiError as utoipa::ToSchema>::name().into_owned(),
        <ApiError as utoipa::PartialSchema>::schema(),
    );
    components.schemas.insert(name, schema);
    let mut others = Vec::new();
    <ApiError as utoipa::ToSchema>::schemas(&mut others);
    components.schemas.extend(others);

    let error = ResponseBuilder::new()
        .description("Any failure")
        .content(
            "application/json",
            Content::new(Some(Ref::from_schema_name("Error"))),
        )
        .build();
    for (path, item) in &mut api.paths.paths {
        for operation in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.patch,
            &mut item.delete,
        ]
        .into_iter()
        .flatten()
        {
            operation
                .responses
                .responses
                .insert("default".to_owned(), error.clone().into());
            if path != "/v1/health" && !path.starts_with("/v1/media/") {
                operation.security = Some(vec![utoipa::openapi::SecurityRequirement::new(
                    "token",
                    Vec::<String>::new(),
                )]);
            }
        }
    }
    api
}

/// The text of `openapi.json`.
pub fn contract() -> Result<String> {
    Ok(serde_json::to_string_pretty(&openapi())?
        + "
")
}
