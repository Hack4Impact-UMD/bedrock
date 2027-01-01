use axum::{Extension, Json, middleware::from_fn};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ErrorBody},
    github::SessionUser,
    middleware,
};

const TAG: &str = "dashboard";

#[derive(Serialize, ToSchema)]
struct MeResponse {
    id: Uuid,
    /// GitHub username.
    login: String,
    /// Name from the GitHub profile, if set.
    display_name: Option<String>,
    is_org_admin: bool,
}

/// Get the logged-in user.
#[utoipa::path(
    get,
    path = "/me",
    tag = TAG,
    security(("session" = [])),
    responses(
        (status = 200, description = "The logged-in user", body = MeResponse),
        (status = 401, description = "Not logged in", body = ErrorBody),
    ),
)]
async fn me(
    Extension(SessionUser(user)): Extension<SessionUser>,
) -> Result<Json<MeResponse>, ApiError> {
    Ok(Json(MeResponse {
        id: user.id,
        login: user.login,
        display_name: user.display_name,
        is_org_admin: user.is_org_admin,
    }))
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(me))
        .route_layer(from_fn(middleware::session_auth))
}
