use std::time::Duration;

use anyhow::Context;
use axum::http::StatusCode;
use axum_login::{AuthUser, AuthnBackend};
use chrono::{TimeDelta, Utc};
use identity::{PgIdentityService, User, UserId};
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet, EndpointSet,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse, TokenUrl,
    basic::BasicClient,
};
use serde::Deserialize;
use uuid::Uuid;

/// How long a verified org membership is trusted before the user must log in again.
pub const MEMBERSHIP_TTL: TimeDelta = TimeDelta::hours(8);

// Login makes three requests, which must fit in the Lambda's 10 second timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

pub type AuthSession = axum_login::AuthSession<GithubBackend>;

type OAuthClient =
    BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

pub struct GithubEndpoints {
    pub authorize: String,
    pub token: String,
    pub api: String,
}

impl Default for GithubEndpoints {
    fn default() -> Self {
        Self {
            authorize: "https://github.com/login/oauth/authorize".to_owned(),
            token: "https://github.com/login/oauth/access_token".to_owned(),
            api: "https://api.github.com".to_owned(),
        }
    }
}

pub struct GithubConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
    /// Login of the organization whose members may use the dashboard.
    pub org: String,
    pub endpoints: GithubEndpoints,
}

#[derive(Clone, Debug)]
pub struct SessionUser(pub User);

impl AuthUser for SessionUser {
    type Id = Uuid;

    fn id(&self) -> Uuid {
        self.0.id
    }

    // There is no password or stored token whose change should end a session.
    fn session_auth_hash(&self) -> &[u8] {
        self.0.id.as_bytes()
    }
}

pub struct Credentials {
    pub code: AuthorizationCode,
    pub verifier: PkceCodeVerifier,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct GithubError(#[from] anyhow::Error);

#[derive(Deserialize)]
struct Membership {
    state: String,
    role: String,
}

#[derive(Deserialize)]
struct Profile {
    id: i64,
    login: String,
    name: Option<String>,
}

#[derive(Clone)]
pub struct GithubBackend {
    oauth: OAuthClient,
    http: reqwest::Client,
    api_url: String,
    org: String,
    identity: PgIdentityService,
}

impl GithubBackend {
    pub fn new(config: GithubConfig, identity: PgIdentityService) -> anyhow::Result<Self> {
        let oauth = BasicClient::new(ClientId::new(config.client_id))
            .set_client_secret(ClientSecret::new(config.client_secret))
            .set_auth_uri(AuthUrl::new(config.endpoints.authorize)?)
            .set_token_uri(TokenUrl::new(config.endpoints.token)?)
            .set_redirect_uri(RedirectUrl::new(config.redirect_url)?);
        let http = reqwest::Client::builder()
            .user_agent("bedrock")
            .timeout(REQUEST_TIMEOUT)
            // Following redirects while sending the client secret risks SSRF.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;

        Ok(Self {
            oauth,
            http,
            api_url: config.endpoints.api,
            org: config.org,
            identity,
        })
    }

    pub fn authorize_url(&self) -> (String, CsrfToken, PkceCodeVerifier) {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state) = self
            .oauth
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("read:org".to_owned()))
            .set_pkce_challenge(challenge)
            .url();

        (url.into(), state, verifier)
    }

    async fn verify_member(&self, creds: Credentials) -> anyhow::Result<Option<User>> {
        let token = self
            .oauth
            .exchange_code(creds.code)
            .set_pkce_verifier(creds.verifier)
            .request_async(&self.http)
            .await
            .context("exchanging the code")?;
        let token = token.access_token().secret();

        let res = self
            .get(&format!("/user/memberships/orgs/{}", self.org), token)
            .await?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let membership: Membership = res.error_for_status()?.json().await?;
        // Invited users who haven't accepted are "pending".
        if membership.state != "active" {
            return Ok(None);
        }

        let profile: Profile = self
            .get("/user", token)
            .await?
            .error_for_status()?
            .json()
            .await?;
        let user = self
            .identity
            .record_verified_user(
                profile.id,
                &profile.login,
                profile.name.as_deref(),
                membership.role == "admin",
            )
            .await?;

        Ok(Some(user))
    }

    async fn get(&self, path: &str, token: &str) -> reqwest::Result<reqwest::Response> {
        self.http
            .get(format!("{}{path}", self.api_url))
            .bearer_auth(token)
            .send()
            .await
    }
}

impl AuthnBackend for GithubBackend {
    type User = SessionUser;
    type Credentials = Credentials;
    type Error = GithubError;

    async fn authenticate(&self, creds: Credentials) -> Result<Option<SessionUser>, GithubError> {
        Ok(self.verify_member(creds).await?.map(SessionUser))
    }

    async fn get_user(&self, id: &Uuid) -> Result<Option<SessionUser>, GithubError> {
        let user = self
            .identity
            .find_user(UserId(*id))
            .await
            .map_err(anyhow::Error::from)?;

        Ok(user
            .filter(|user| Utc::now() - user.membership_verified_at < MEMBERSHIP_TTL)
            .map(SessionUser))
    }
}
