use std::convert::Infallible;

use axum::extract::State;
use axum::response::sse::{self, KeepAlive, Sse};
use film_core::events::Event;
use futures::{Stream, StreamExt};
use serde::Serialize;
use tokio_stream::wrappers::BroadcastStream;
use utoipa::ToSchema;

use crate::api::Api;
use crate::error::Json;

#[derive(Serialize, ToSchema)]
pub struct Health {
    /// Always `ok`: a backend that is not well does not answer.
    #[schema(example = "ok")]
    status: &'static str,
    version: &'static str,
    uptime_ms: u64,
}

/// State of the backend. The only route that needs no token.
#[utoipa::path(get, path = "/v1/health", tag = "system", operation_id = "getHealth",
    responses((status = 200, body = Health)))]
pub async fn health(State(api): State<Api>) -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        uptime_ms: api.started.elapsed().as_millis() as u64,
    })
}

/// Live changes, one JSON `Event` per message.
#[utoipa::path(get, path = "/v1/events", tag = "system", operation_id = "streamEvents",
    responses((status = 200, body = Event, content_type = "text/event-stream")))]
pub async fn events(
    State(api): State<Api>,
) -> Sse<impl Stream<Item = Result<sse::Event, Infallible>>> {
    // First message: whatever happened before the connection was missed.
    let events = futures::stream::once(async { Event::Resync })
        .chain(
            BroadcastStream::new(api.core.events.subscribe())
                .map(|event| event.unwrap_or(Event::Resync)),
        )
        .filter_map(async |event| sse::Event::default().json_data(event).ok().map(Ok))
        .take_until(api.stop.clone().cancelled_owned());
    Sse::new(events).keep_alive(KeepAlive::default())
}
