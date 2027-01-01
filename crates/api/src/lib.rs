use analytics::PgAnalyticsService;
use axum::{
    Json, Router,
    http::{HeaderValue, Method, header},
    middleware::from_fn_with_state,
};
use axum_login::AuthManagerLayerBuilder;
use courier::PgCourierService;
use identity::PgIdentityService;
use serde::Serialize;
use std::time::Duration;
use tower_http::cors::CorsLayer;
use tower_sessions::{SessionManagerLayer, cookie::SameSite};
use tower_sessions_sqlx_store::PostgresStore;
use utoipa::{
    Modify, OpenApi, ToSchema,
    openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};
use utoipa_swagger_ui::SwaggerUi;
mod auth;
mod dashboard;
mod error;
mod github;
mod middleware;
mod v1;

pub use github::{GithubBackend, GithubConfig, GithubEndpoints};

const SESSION_COOKIE: &str = "__Host-bedrock";

#[derive(Clone)]
pub struct AppState {
    pub identity: PgIdentityService,
    pub courier: PgCourierService,
    pub analytics: PgAnalyticsService,
    pub sessions: PostgresStore,
    pub dashboard_origin: HeaderValue,
}

#[derive(OpenApi)]
#[openapi(
    info(title = "bedrock", description = "An API providing shared services for Hack4Impact-UMD projects. This page is automatically generated from the OpenAPI spec."),
    modifiers(&SecurityAddon),
    tags(
        (name = "health", description = "Service health"),
        (name = "identity", description = "Projects and API keys"),
        (name = "courier", description = "Sending domains and transactional email"),
        (name = "analytics", description = "Event reporting and usage queries"),
        (name = "auth", description = "Dashboard login with GitHub"),
        (name = "dashboard", description = "Session-cookie authenticated endpoints for the dashboard"),
    ),
)]
struct ApiDoc;

/// Registers the bearer API key scheme that the `/v1` routes require and the dashboard's session cookie.
struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi.info.license = None;

        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "api_key",
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
        );
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(SESSION_COOKIE))),
        );
    }
}

#[derive(Serialize, ToSchema)]
struct HealthResponse {
    status: String,
}

#[utoipa::path(
    get,
    path = "/health",
    tag = "health",
    responses((status = 200, description = "Service is healthy", body = HealthResponse)),
)]
async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: String::from("OK"),
    })
}

/// Session-authenticated routes for the dashboard
fn browser_router(state: &AppState, github: GithubBackend) -> OpenApiRouter<AppState> {
    let cors = CorsLayer::new()
        .allow_origin(state.dashboard_origin.clone())
        .allow_credentials(true)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
        .max_age(Duration::from_secs(3600));

    let sessions = SessionManagerLayer::new(state.sessions.clone())
        .with_name(SESSION_COOKIE)
        .with_same_site(SameSite::Lax)
        .with_expiry(auth::SESSION_EXPIRY);

    OpenApiRouter::new()
        .nest("/dashboard", dashboard::router())
        .nest("/auth", auth::router())
        .layer(AuthManagerLayerBuilder::new(github, sessions).build())
        .layer(from_fn_with_state(
            state.clone(),
            middleware::require_dashboard_origin,
        ))
        .layer(cors)
}

pub fn router(state: AppState, github: GithubBackend) -> Router {
    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health))
        .nest("/v1", v1::router(state.clone()))
        .merge(browser_router(&state, github))
        .split_for_parts();

    router
        .merge(SwaggerUi::new("/").url("/openapi.json", api))
        .with_state(state)
}
