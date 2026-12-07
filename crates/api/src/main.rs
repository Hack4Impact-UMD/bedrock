use std::env::{self, VarError};

use api::AppState;
use aws_config::BehaviorVersion;
use courier::{PgCourierService, SendQuota};
use identity::PgIdentityService;

#[tokio::main]
async fn main() -> Result<(), lambda_http::Error> {
    let config = aws_config::load_defaults(BehaviorVersion::v2026_01_12()).await;
    let ses_client = aws_sdk_sesv2::client::Client::new(&config);

    let database_url = env::var("DATABASE_URL")?;
    let pool = db::connect(&database_url).await?;
    let identity = PgIdentityService::postgres(pool.clone());
    let courier = PgCourierService::postgres(pool, ses_client)
        .with_configuration_set(env::var("SES_CONFIGURATION_SET").ok())
        .with_send_quota(send_quota()?);

    lambda_http::run(api::router(AppState { identity, courier })).await
}

fn send_quota() -> Result<SendQuota, lambda_http::Error> {
    let default = SendQuota::default();
    let limit = env_i64("SEND_QUOTA", default.limit())?;
    let window_secs = env_i64("SEND_QUOTA_WINDOW_SECS", default.window_secs())?;

    SendQuota::new(limit, window_secs)
        .ok_or_else(|| "SEND_QUOTA and SEND_QUOTA_WINDOW_SECS must be positive".into())
}

fn env_i64(name: &str, default: i64) -> Result<i64, lambda_http::Error> {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|e| format!("{name}={value:?}: {e}").into()),
        Err(VarError::NotPresent) => Ok(default),
        Err(e) => Err(format!("{name}: {e}").into()),
    }
}
