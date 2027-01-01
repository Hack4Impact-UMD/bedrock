use std::sync::{Arc, Mutex};

use analytics::PgAnalyticsService;
use api::{AppState, GithubBackend, GithubConfig, GithubEndpoints};
use aws_sdk_sesv2::config::BehaviorVersion;
use axum::{
    Form, Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use courier::PgCourierService;
use db::PgPool;
use identity::PgIdentityService;
use oauth2::{PkceCodeChallenge, PkceCodeVerifier, url::Url};
use serde_json::{Value, json};
use std::collections::HashMap;
use tower::ServiceExt;
use tower_sessions_sqlx_store::PostgresStore;

const DASHBOARD: &str = "https://dash.example.org";
const TOKEN: &str = "gho_test";

#[derive(Clone)]
struct MockGithub {
    /// Status and body of the membership endpoint.
    membership: (StatusCode, Value),
    verifier: Arc<Mutex<Option<String>>>,
}

impl MockGithub {
    fn new(status: StatusCode, membership: Value) -> Self {
        Self {
            membership: (status, membership),
            verifier: Arc::default(),
        }
    }

    fn member(role: &str) -> Self {
        Self::new(StatusCode::OK, json!({ "state": "active", "role": role }))
    }

    async fn serve(&self) -> String {
        let router = Router::new()
            .route("/token", post(token))
            .route("/user/memberships/orgs/{org}", get(membership))
            .route("/user", get(profile))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        url
    }
}

async fn token(
    State(mock): State<MockGithub>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if form["code"] != "good" {
        // GitHub reports token errors with a 200.
        return Json(json!({ "error": "bad_verification_code" })).into_response();
    }
    *mock.verifier.lock().unwrap() = Some(form["code_verifier"].clone());
    Json(json!({ "access_token": TOKEN, "token_type": "bearer", "scope": "read:org" }))
        .into_response()
}

async fn membership(
    State(mock): State<MockGithub>,
    Path(org): Path<String>,
    headers: HeaderMap,
) -> Response {
    assert_eq!(org, "test-org");
    assert_eq!(headers[header::AUTHORIZATION], format!("Bearer {TOKEN}"));
    (mock.membership.0, Json(mock.membership.1)).into_response()
}

async fn profile() -> Json<Value> {
    Json(json!({ "id": 42, "login": "octocat", "name": "Mona Lisa" }))
}

struct App {
    router: Router,
    pool: PgPool,
}

impl App {
    async fn new(pool: PgPool, mock: &MockGithub) -> Self {
        let url = mock.serve().await;
        let identity = PgIdentityService::postgres(pool.clone());
        let ses = aws_sdk_sesv2::Client::from_conf(
            aws_sdk_sesv2::Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .build(),
        );
        let github = GithubBackend::new(
            GithubConfig {
                client_id: "client".to_owned(),
                client_secret: "secret".to_owned(),
                redirect_url: "https://api.example.org/auth/callback".to_owned(),
                org: "test-org".to_owned(),
                endpoints: GithubEndpoints {
                    authorize: format!("{url}/authorize"),
                    token: format!("{url}/token"),
                    api: url,
                },
            },
            identity.clone(),
        )
        .unwrap();
        let state = AppState {
            identity,
            courier: PgCourierService::postgres(pool.clone(), ses),
            analytics: PgAnalyticsService::postgres(pool.clone()),
            sessions: PostgresStore::new(pool.clone())
                .with_schema_name("identity")
                .unwrap()
                .with_table_name("sessions")
                .unwrap(),
            dashboard_origin: DASHBOARD.parse().unwrap(),
        };

        Self {
            router: api::router(state, github),
            pool,
        }
    }

    async fn send(&self, method: Method, uri: &str, headers: &[(&str, &str)]) -> Response {
        let mut req = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        self.router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn start_login(&self) -> (String, HashMap<String, String>) {
        let res = self.send(Method::GET, "/auth/login", &[]).await;
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
        let params = Url::parse(location(&res))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        (cookie(&res), params)
    }

    async fn callback(&self, cookie: &str, query: &str) -> Response {
        let uri = format!("/auth/callback?{query}");
        self.send(Method::GET, &uri, &[("cookie", cookie)]).await
    }

    async fn log_in(&self) -> Response {
        let (cookie, params) = self.start_login().await;
        self.callback(&cookie, &format!("code=good&state={}", params["state"]))
            .await
    }

    async fn me(&self, cookie: &str) -> Response {
        self.send(Method::GET, "/dashboard/me", &[("cookie", cookie)])
            .await
    }
}

fn location(res: &Response) -> &str {
    res.headers()[header::LOCATION].to_str().unwrap()
}

fn cookie(res: &Response) -> String {
    let value = res.headers()[header::SET_COOKIE].to_str().unwrap();
    value.split(';').next().unwrap().to_owned()
}

fn login_error(error: &str) -> String {
    format!("{DASHBOARD}/login?error={error}")
}

#[sqlx::test(migrations = "../db/migrations")]
async fn logs_in_and_out(pool: PgPool) {
    let mock = MockGithub::member("admin");
    let app = App::new(pool, &mock).await;

    let (pending, params) = app.start_login().await;
    assert_eq!(params["scope"], "read:org");
    assert_eq!(params["code_challenge_method"], "S256");

    let res = app
        .callback(&pending, &format!("code=good&state={}", params["state"]))
        .await;
    assert_eq!(location(&res), format!("{DASHBOARD}/"));
    let attributes = res.headers()[header::SET_COOKIE].to_str().unwrap();
    for attribute in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/"] {
        assert!(attributes.contains(attribute), "{attributes}");
    }
    assert!(!attributes.contains("Domain"), "{attributes}");

    let verifier = PkceCodeVerifier::new(mock.verifier.lock().unwrap().take().unwrap());
    assert_eq!(
        PkceCodeChallenge::from_code_verifier_sha256(&verifier).as_str(),
        params["code_challenge"]
    );

    let session = cookie(&res);
    assert_ne!(session, pending);
    assert_eq!(app.me(&pending).await.status(), StatusCode::UNAUTHORIZED);

    let res = app.me(&session).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body["login"], "octocat");
    assert_eq!(body["display_name"], "Mona Lisa");
    assert_eq!(body["is_org_admin"], true);

    let headers = [("cookie", session.as_str()), ("origin", DASHBOARD)];
    let res = app.send(Method::POST, "/auth/logout", &headers).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.me(&session).await.status(), StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../db/migrations")]
async fn rejects_non_members(pool: PgPool) {
    for mock in [
        MockGithub::new(StatusCode::NOT_FOUND, json!({})),
        MockGithub::new(
            StatusCode::OK,
            json!({ "state": "pending", "role": "member" }),
        ),
    ] {
        let app = App::new(pool.clone(), &mock).await;
        let res = app.log_in().await;
        assert_eq!(location(&res), login_error("not_a_member"));
    }

    let users: i64 = sqlx::query_scalar("select count(*) from identity.users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(users, 0);
}

#[sqlx::test(migrations = "../db/migrations")]
async fn reports_github_errors(pool: PgPool) {
    let blocked = MockGithub::new(StatusCode::FORBIDDEN, json!({}));
    let app = App::new(pool.clone(), &blocked).await;
    assert_eq!(location(&app.log_in().await), login_error("failed"));

    let app = App::new(pool, &MockGithub::member("member")).await;
    let (cookie, params) = app.start_login().await;
    let res = app
        .callback(&cookie, &format!("code=bad&state={}", params["state"]))
        .await;
    assert_eq!(location(&res), login_error("failed"));

    let (cookie, params) = app.start_login().await;
    let query = format!("error=access_denied&state={}", params["state"]);
    let res = app.callback(&cookie, &query).await;
    assert_eq!(location(&res), login_error("access_denied"));
}

#[sqlx::test(migrations = "../db/migrations")]
async fn state_must_match_and_is_single_use(pool: PgPool) {
    let app = App::new(pool, &MockGithub::member("member")).await;

    let (cookie, params) = app.start_login().await;
    let good = format!("code=good&state={}", params["state"]);
    assert_eq!(
        location(&app.callback("", &good).await),
        login_error("expired")
    );
    let res = app.callback(&cookie, "code=good&state=wrong").await;
    assert_eq!(location(&res), login_error("expired"));
    let res = app.callback(&cookie, &good).await;
    assert_eq!(location(&res), login_error("expired"));
}

#[sqlx::test(migrations = "../db/migrations")]
async fn stale_membership_requires_login(pool: PgPool) {
    let app = App::new(pool, &MockGithub::member("member")).await;
    let session = cookie(&app.log_in().await);
    assert_eq!(app.me(&session).await.status(), StatusCode::OK);

    sqlx::query("update identity.users set membership_verified_at = now() - interval '9 hours'")
        .execute(&app.pool)
        .await
        .unwrap();
    assert_eq!(app.me(&session).await.status(), StatusCode::UNAUTHORIZED);

    let session = cookie(&app.log_in().await);
    assert_eq!(app.me(&session).await.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "../db/migrations")]
async fn login_deletes_expired_sessions(pool: PgPool) {
    let app = App::new(pool, &MockGithub::member("member")).await;
    sqlx::query("insert into identity.sessions values ('old', '', now() - interval '1 day')")
        .execute(&app.pool)
        .await
        .unwrap();

    app.log_in().await;
    let old: i64 = sqlx::query_scalar("select count(*) from identity.sessions where id = 'old'")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(old, 0);
}

#[sqlx::test(migrations = "../db/migrations")]
async fn only_the_dashboard_origin_is_allowed(pool: PgPool) {
    let app = App::new(pool, &MockGithub::member("member")).await;
    let session = cookie(&app.log_in().await);

    for headers in [
        vec![("cookie", session.as_str())],
        vec![
            ("cookie", session.as_str()),
            ("origin", "https://other.example.org"),
        ],
    ] {
        let res = app.send(Method::POST, "/auth/logout", &headers).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(app.me(&session).await.status(), StatusCode::OK);

    let preflight = [
        ("origin", DASHBOARD),
        ("access-control-request-method", "GET"),
    ];
    let res = app.send(Method::OPTIONS, "/dashboard/me", &preflight).await;
    assert_eq!(res.status(), StatusCode::OK);

    let res = app
        .send(Method::GET, "/dashboard/me", &[("origin", DASHBOARD)])
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(res.headers()["access-control-allow-origin"], DASHBOARD);
    assert_eq!(res.headers()["access-control-allow-credentials"], "true");

    let res = app
        .send(
            Method::GET,
            "/v1/identity/project",
            &[("origin", DASHBOARD)],
        )
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(!res.headers().contains_key("access-control-allow-origin"));
}
