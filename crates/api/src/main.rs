use std::{
    env::{self, VarError},
    fmt::Display,
    str::FromStr,
};

use analytics::PgAnalyticsService;
use api::AppState;
use aws_config::BehaviorVersion;
use courier::{PgCourierService, ReputationLimit, SendQuota};
use identity::PgIdentityService;

#[tokio::main]
async fn main() -> Result<(), lambda_http::Error> {
    let config = aws_config::load_defaults(BehaviorVersion::v2026_01_12()).await;
    let ses_client = aws_sdk_sesv2::client::Client::new(&config);

    let database_url = env::var("DATABASE_URL")?;
    let pool = db::connect(&database_url).await?;
    let identity = PgIdentityService::postgres(pool.clone());
    let analytics = PgAnalyticsService::postgres(pool.clone());
    let courier = PgCourierService::postgres(pool, ses_client)
        .with_configuration_set(env::var("SES_CONFIGURATION_SET").ok())
        .with_send_quota(send_quota()?)
        .with_reputation_limit(reputation_limit()?);

    lambda_http::run(api::router(AppState {
        identity,
        courier,
        analytics,
    }))
    .await
}

fn send_quota() -> Result<SendQuota, lambda_http::Error> {
    let default = SendQuota::default();
    let limit = env_or("SEND_QUOTA", default.limit())?;
    let window_secs = env_or("SEND_QUOTA_WINDOW_SECS", default.window_secs())?;

    SendQuota::new(limit, window_secs)
        .ok_or_else(|| "SEND_QUOTA and SEND_QUOTA_WINDOW_SECS must be positive".into())
}

fn reputation_limit() -> Result<ReputationLimit, lambda_http::Error> {
    let default = ReputationLimit::default();
    ReputationLimit::new(
        env_or("REPUTATION_WINDOW_SECS", default.window_secs())?,
        env_or("REPUTATION_MIN_SENDS", default.min_sends())?,
        env_or("MAX_BOUNCE_RATE", default.max_bounce_rate())?,
        env_or("MAX_COMPLAINT_RATE", default.max_complaint_rate())?,
    )
    .ok_or_else(|| {
        "REPUTATION_WINDOW_SECS and REPUTATION_MIN_SENDS must be positive, \
         MAX_BOUNCE_RATE and MAX_COMPLAINT_RATE in (0, 1]"
            .into()
    })
}

fn env_or<T>(name: &str, default: T) -> Result<T, lambda_http::Error>
where
    T: FromStr,
    T::Err: Display,
{
    match env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|e| format!("{name}={value:?}: {e}").into()),
        Err(VarError::NotPresent) => Ok(default),
        Err(e) => Err(format!("{name}: {e}").into()),
    }
}
