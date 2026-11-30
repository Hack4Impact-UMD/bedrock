use aws_config::BehaviorVersion;
use aws_lambda_events::sns::SnsEvent;
use courier::PgCourierService;
use lambda_runtime::{Error, LambdaEvent, service_fn, tracing};

mod event;

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing::init_default_subscriber();

    let config = aws_config::load_defaults(BehaviorVersion::v2026_01_12()).await;
    let ses_client = aws_sdk_sesv2::client::Client::new(&config);
    let database_url = std::env::var("DATABASE_URL")?;
    let pool = db::connect(&database_url).await?;
    let courier = PgCourierService::postgres(pool, ses_client);

    lambda_runtime::run(service_fn(|event: LambdaEvent<SnsEvent>| {
        handle(&courier, event.payload)
    }))
    .await
}

async fn handle(courier: &PgCourierService, event: SnsEvent) -> Result<(), Error> {
    for record in event.records {
        let Some((message_id, feedback)) = event::parse_ses_event(&record.sns.message) else {
            tracing::info!(sns_message_id = %record.sns.message_id, "ignoring SNS message");
            continue;
        };

        match courier.record_feedback(&message_id, feedback).await? {
            Some(email) => {
                tracing::info!(email_id = %email.id, ?feedback, "recorded SES feedback")
            }
            None => tracing::warn!(%message_id, ?feedback, "no email for SES message id"),
        }
    }
    Ok(())
}
