use analytics::{
    AnalyticsError, DailyActiveUsers, Event, EventCount, EventId, NewEvent, TimeRange,
};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ErrorBody},
    middleware::AuthContext,
};

const TAG: &str = "analytics";

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 100;

#[derive(Deserialize, ToSchema)]
struct RecordEventsRequest {
    /// From 1 to 200 events.
    pub events: Vec<NewEvent>,
}

#[derive(Serialize, ToSchema)]
struct RecordEventsResponse {
    /// Events newly recorded, excluding those skipped because their idempotency key was already used.
    pub recorded: u64,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ListEventsQuery {
    /// Start of the range, inclusive, e.g. `2026-01-01T00:00:00Z`.
    pub start: DateTime<Utc>,
    /// End of the range, exclusive.
    pub end: DateTime<Utc>,
    /// Only include events with this name.
    pub name: Option<String>,
    /// Page size, from 1 to 100. Defaults to 50.
    pub limit: Option<i64>,
    /// Return events older than the event with this id.
    pub before: Option<Uuid>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ActiveUsersQuery {
    /// Start of the range, inclusive, e.g. `2026-01-01T00:00:00Z`.
    pub start: DateTime<Utc>,
    /// End of the range, exclusive.
    pub end: DateTime<Utc>,
    /// Only include events with this name.
    pub name: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct DailyActiveUsersQuery {
    /// Start of the range, inclusive, e.g. `2026-01-01T00:00:00Z`.
    pub start: DateTime<Utc>,
    /// End of the range, exclusive.
    pub end: DateTime<Utc>,
    /// Only include events with this name.
    pub name: Option<String>,
    /// IANA timezone that decides where days begin, e.g. `America/New_York`. Defaults to UTC.
    #[param(value_type = Option<String>)]
    pub timezone: Option<Tz>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct CountEventsQuery {
    /// Start of the range, inclusive, e.g. `2026-01-01T00:00:00Z`.
    pub start: DateTime<Utc>,
    /// End of the range, exclusive.
    pub end: DateTime<Utc>,
    /// Most event names to return, from 1 to 100. Defaults to 50.
    pub limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
struct ActiveUsersResponse {
    pub active_users: i64,
}

fn time_range(start: DateTime<Utc>, end: DateTime<Utc>) -> Result<TimeRange, AnalyticsError> {
    TimeRange::new(start, end).ok_or(AnalyticsError::InvalidRange)
}

/// Report a batch of events for this project.
///
/// If any event is invalid, none of them are recorded.
#[utoipa::path(
    post,
    path = "/events",
    tag = TAG,
    security(("api_key" = [])),
    request_body = RecordEventsRequest,
    responses(
        (status = 201, description = "Events recorded", body = RecordEventsResponse),
        (status = 401, description = "Missing or invalid API key", body = ErrorBody),
        (status = 422, description = "Invalid event or batch size", body = ErrorBody),
    ),
)]
async fn record_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Json(payload): Json<RecordEventsRequest>,
) -> Result<(StatusCode, Json<RecordEventsResponse>), ApiError> {
    let recorded = state
        .analytics
        .record_events(auth.project, &payload.events)
        .await?;

    Ok((StatusCode::CREATED, Json(RecordEventsResponse { recorded })))
}

/// List this project's events in a time range, newest first.
#[utoipa::path(
    get,
    path = "/events",
    tag = TAG,
    security(("api_key" = [])),
    params(ListEventsQuery),
    responses(
        (status = 200, description = "Events in the range", body = Vec<Event>),
        (status = 401, description = "Missing or invalid API key", body = ErrorBody),
        (status = 422, description = "Invalid range", body = ErrorBody),
    ),
)]
async fn list_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ListEventsQuery>,
) -> Result<Json<Vec<Event>>, ApiError> {
    let range = time_range(query.start, query.end)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let events = state
        .analytics
        .list_events(
            auth.project,
            range,
            query.name.as_deref(),
            limit,
            query.before.map(EventId),
        )
        .await?;

    Ok(Json(events))
}

/// Count this project's events in a time range by name, most frequent first.
#[utoipa::path(
    get,
    path = "/events/counts",
    tag = TAG,
    security(("api_key" = [])),
    params(CountEventsQuery),
    responses(
        (status = 200, description = "Event counts by name", body = Vec<EventCount>),
        (status = 401, description = "Missing or invalid API key", body = ErrorBody),
        (status = 422, description = "Invalid range", body = ErrorBody),
    ),
)]
async fn count_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<CountEventsQuery>,
) -> Result<Json<Vec<EventCount>>, ApiError> {
    let range = time_range(query.start, query.end)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let counts = state
        .analytics
        .count_events(auth.project, range, limit)
        .await?;

    Ok(Json(counts))
}

/// Count the distinct actors with at least one event in a time range.
#[utoipa::path(
    get,
    path = "/active-users",
    tag = TAG,
    security(("api_key" = [])),
    params(ActiveUsersQuery),
    responses(
        (status = 200, description = "Unique active users", body = ActiveUsersResponse),
        (status = 401, description = "Missing or invalid API key", body = ErrorBody),
        (status = 422, description = "Invalid range", body = ErrorBody),
    ),
)]
async fn count_active_users(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ActiveUsersQuery>,
) -> Result<Json<ActiveUsersResponse>, ApiError> {
    let range = time_range(query.start, query.end)?;
    let active_users = state
        .analytics
        .count_active_users(auth.project, range, query.name.as_deref())
        .await?;

    Ok(Json(ActiveUsersResponse { active_users }))
}

/// Count the distinct actors on each day in a time range, oldest first.
///
/// Days without events are included with a count of 0. If the range starts or ends partway through
/// a day, only the part of that day inside the range is counted.
#[utoipa::path(
    get,
    path = "/active-users/daily",
    tag = TAG,
    security(("api_key" = [])),
    params(DailyActiveUsersQuery),
    responses(
        (status = 200, description = "Unique active users per day", body = Vec<DailyActiveUsers>),
        (status = 401, description = "Missing or invalid API key", body = ErrorBody),
        (status = 422, description = "Invalid range, or longer than 366 days", body = ErrorBody),
    ),
)]
async fn daily_active_users(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<DailyActiveUsersQuery>,
) -> Result<Json<Vec<DailyActiveUsers>>, ApiError> {
    let range = time_range(query.start, query.end)?;
    let days = state
        .analytics
        .daily_active_users(
            auth.project,
            range,
            query.name.as_deref(),
            query.timezone.unwrap_or(Tz::UTC),
        )
        .await?;

    Ok(Json(days))
}

// 5mb
const MAX_BATCH_BODY_BYTES: usize = 5000000;
pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(record_events, list_events))
        .routes(routes!(count_events))
        .routes(routes!(count_active_users))
        .routes(routes!(daily_active_users))
        .layer(DefaultBodyLimit::max(MAX_BATCH_BODY_BYTES))
}
