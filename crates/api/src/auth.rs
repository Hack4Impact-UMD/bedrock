use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Redirect,
    routing::get,
};
use oauth2::{AuthorizationCode, CsrfToken, PkceCodeVerifier};
use serde::{Deserialize, Serialize};
use tower_sessions::{ExpiredDeletion, Expiry, Session, cookie::time::Duration};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{
    AppState,
    error::{ApiError, ErrorBody},
    github::{AuthSession, Credentials, MEMBERSHIP_TTL},
};

const TAG: &str = "auth";

pub const SESSION_EXPIRY: Expiry =
    Expiry::OnInactivity(Duration::seconds(MEMBERSHIP_TTL.num_seconds()));
const PENDING_LOGIN_EXPIRY: Expiry = Expiry::OnInactivity(Duration::minutes(10));

const PENDING_LOGIN_KEY: &str = "pending_login";

#[derive(Serialize, Deserialize)]
struct PendingLogin {
    state: CsrfToken,
    verifier: PkceCodeVerifier,
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: CsrfToken,
    code: Option<AuthorizationCode>,
}

impl From<tower_sessions::session::Error> for ApiError {
    fn from(_: tower_sessions::session::Error) -> Self {
        Self::Session
    }
}

/// Start logging in with GitHub. Navigate the browser here instead of fetching it.
///
/// Ends at the dashboard's `/`, or at `/login?error=` with `access_denied`, `not_a_member`, `expired` or `failed`.
#[utoipa::path(
    get,
    path = "/login",
    tag = TAG,
    responses((status = 303, description = "Redirect to GitHub")),
)]
async fn login(auth: AuthSession, session: Session) -> Result<Redirect, ApiError> {
    let (url, state, verifier) = auth.backend().authorize_url();
    session
        .insert(PENDING_LOGIN_KEY, PendingLogin { state, verifier })
        .await?;
    // don't set pending expiry if the user is already logged in
    if auth.user().await.is_none() {
        session.set_expiry(Some(PENDING_LOGIN_EXPIRY));
    }

    Ok(Redirect::to(&url))
}

async fn callback(
    State(state): State<AppState>,
    auth: AuthSession,
    session: Session,
    Query(query): Query<CallbackQuery>,
) -> Result<Redirect, ApiError> {
    let dashboard = state.dashboard_origin.to_str().unwrap_or_default();
    let fail = |error: &str| Ok(Redirect::to(&format!("{dashboard}/login?error={error}")));

    let pending: Option<PendingLogin> = session.remove(PENDING_LOGIN_KEY).await?;
    let Some(pending) = pending.filter(|p| p.state.secret() == query.state.secret()) else {
        return fail("expired");
    };
    let Some(code) = query.code else {
        return fail("access_denied");
    };

    let creds = Credentials {
        code,
        verifier: pending.verifier,
    };
    let user = match auth.authenticate(creds).await {
        Ok(Some(user)) => user,
        Ok(None) => return fail("not_a_member"),
        Err(err) => {
            eprintln!("GitHub login failed: {err:?}");
            return fail("failed");
        }
    };

    // `login` only does this for sessions that were never logged in.
    session.cycle_id().await?;
    auth.login(&user).await.map_err(|_| ApiError::Session)?;

    // Lambda freezes between requests, so there is no background task to do this.
    if let Err(err) = state.sessions.delete_expired().await {
        eprintln!("deleting expired sessions failed: {err}");
    }

    Ok(Redirect::to(&format!("{dashboard}/")))
}

/// End the current session.
#[utoipa::path(
    post,
    path = "/logout",
    tag = TAG,
    security(("session" = [])),
    responses(
        (status = 204, description = "Logged out"),
        (status = 403, description = "Request is not from the dashboard", body = ErrorBody),
    ),
)]
async fn logout(auth: AuthSession) -> Result<StatusCode, ApiError> {
    auth.logout().await.map_err(|_| ApiError::Session)?;

    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(login))
        .routes(routes!(logout))
        .route("/callback", get(callback))
}
