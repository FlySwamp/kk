use axum::extract::State;
use axum::http::StatusCode;
use film_core::sport::{Competition, Driver, SportDay, Standing, Team};
use serde::Deserialize;
use utoipa::IntoParams;

use crate::api::Api;
use crate::error::{ApiResult, Json, Path, Query};

/// What is on and what comes. A source that fails is named in `problems`, the others are given.
/// `sport_changed` and `content_updated` announce what arrives later.
#[utoipa::path(get, path = "/v1/sport", tag = "sport", operation_id = "getSport",
    responses((status = 200, body = SportDay)))]
pub async fn day(State(api): State<Api>) -> ApiResult<Json<SportDay>> {
    Ok(Json(api.core.sport_day().await?.as_ref().clone()))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TeamQuery {
    /// The `id` of a competition.
    competition: Option<String>,
    /// Part of the name of a team.
    search: Option<String>,
}

#[utoipa::path(get, path = "/v1/sport/teams", tag = "sport", operation_id = "listTeams",
    params(TeamQuery), responses((status = 200, body = [Team])))]
pub async fn teams(
    State(api): State<Api>,
    Query(query): Query<TeamQuery>,
) -> ApiResult<Json<Vec<Team>>> {
    let (competition, search) = (query.competition.as_deref(), query.search.as_deref());
    Ok(Json(api.core.sport_teams(competition, search).await?))
}

#[utoipa::path(get, path = "/v1/sport/competitions", tag = "sport",
    operation_id = "listCompetitions", responses((status = 200, body = [Competition])))]
pub async fn competitions(State(api): State<Api>) -> ApiResult<Json<Vec<Competition>>> {
    Ok(Json(api.core.sport_competitions().await?))
}

/// The id holds a `/`: write it `%2F`.
#[utoipa::path(put, path = "/v1/sport/teams/{id}", tag = "sport", operation_id = "followTeam",
    params(("id" = String, Path)), responses((status = 204)))]
pub async fn follow(State(api): State<Api>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    api.core.follow_team(&id, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/v1/sport/teams/{id}", tag = "sport", operation_id = "unfollowTeam",
    params(("id" = String, Path)), responses((status = 204)))]
pub async fn unfollow(State(api): State<Api>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    api.core.follow_team(&id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/v1/sport/f1/drivers", tag = "sport", operation_id = "listDrivers",
    responses((status = 200, body = [Driver])))]
pub async fn drivers(State(api): State<Api>) -> ApiResult<Json<Vec<Driver>>> {
    Ok(Json(api.core.f1_drivers().await?))
}

/// The order of the session on now, or of the last one.
#[utoipa::path(get, path = "/v1/sport/f1/standing", tag = "sport", operation_id = "getStanding",
    responses((status = 200, body = [Standing])))]
pub async fn standing(State(api): State<Api>) -> ApiResult<Json<Vec<Standing>>> {
    Ok(Json(api.core.f1_standing().await?))
}
