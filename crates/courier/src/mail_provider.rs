use crate::domains::{DnsRecord, DomainCheck, DomainStatus};
use crate::mail::EmailId;
use aws_sdk_sesv2::config::http::HttpResponse;
use aws_sdk_sesv2::config::retry::RetryConfig;
use aws_sdk_sesv2::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::operation::create_email_identity::{
    CreateEmailIdentityError, CreateEmailIdentityOutput,
};
use aws_sdk_sesv2::operation::delete_email_identity::DeleteEmailIdentityError;
use aws_sdk_sesv2::operation::get_email_identity::GetEmailIdentityError;
use aws_sdk_sesv2::operation::send_email::SendEmailError;
use aws_sdk_sesv2::types::{
    BehaviorOnMxFailure, Body, Content, Destination, EmailContent, MailFromDomainStatus, Message,
    MessageTag, VerificationStatus,
};

const MAIL_FROM_SUBDOMAIN: &str = "bounce";

/// SES echoes message tags back in its events, so feedback can find the email row even if the
/// SES message id was never saved to it.
pub const EMAIL_ID_TAG: &str = "email_id";

pub struct OutgoingEmail<'a> {
    pub from: &'a str,
    pub to: &'a [String],
    pub cc: &'a [String],
    pub bcc: &'a [String],
    pub subject: &'a str,
    pub body: EmailBody<'a>,
}

#[derive(Clone, Copy, Debug)]
pub enum EmailBody<'a> {
    Html(&'a str),
    Text(&'a str),
    Both { html: &'a str, text: &'a str },
}

impl<'a> EmailBody<'a> {
    pub fn html(&self) -> Option<&'a str> {
        match *self {
            Self::Html(html) | Self::Both { html, .. } => Some(html),
            Self::Text(_) => None,
        }
    }

    pub fn text(&self) -> Option<&'a str> {
        match *self {
            Self::Text(text) | Self::Both { text, .. } => Some(text),
            Self::Html(_) => None,
        }
    }
}

pub struct MessageId(pub String);

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("rejected by provider: {0}")]
    Rejected(String),
    #[error("provider outcome unknown: {0}")]
    Uncertain(String),
    #[error("identity already exists")]
    AlreadyExists,
    #[error("identity not found")]
    NotFound,
    #[error("sending throttled by rate limit")]
    Throttled,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub trait MailProvider {
    fn send_email(
        &self,
        id: EmailId,
        mail: &OutgoingEmail<'_>,
    ) -> impl Future<Output = Result<MessageId, ProviderError>> + Send;

    fn create_identity(
        &self,
        domain: &str,
    ) -> impl Future<Output = Result<Vec<DnsRecord>, ProviderError>> + Send;

    fn delete_identity(
        &self,
        domain: &str,
    ) -> impl Future<Output = Result<(), ProviderError>> + Send;

    fn check_identity(
        &self,
        domain: &str,
    ) -> impl Future<Output = Result<DomainCheck, ProviderError>> + Send;
}

#[derive(Clone)]
pub struct SesMailProvider {
    client: aws_sdk_sesv2::Client,
    configuration_set: Option<String>,
}

impl SesMailProvider {
    pub fn new(client: aws_sdk_sesv2::Client) -> Self {
        SesMailProvider {
            client,
            configuration_set: None,
        }
    }

    pub fn with_configuration_set(self, configuration_set: Option<String>) -> Self {
        Self {
            configuration_set,
            ..self
        }
    }
}

impl MailProvider for SesMailProvider {
    async fn send_email(
        &self,
        id: EmailId,
        mail: &OutgoingEmail<'_>,
    ) -> Result<MessageId, ProviderError> {
        let content = |data: &str| {
            Content::builder()
                .data(data)
                .charset("UTF-8")
                .build()
                .map_err(anyhow::Error::from)
        };

        let mut body = Body::builder();

        body = match &mail.body {
            EmailBody::Html(html) => body
                .html(content(html)?)
                .text(content(&pter::convert(html))?),
            EmailBody::Text(text) => body.text(content(text)?),
            EmailBody::Both { html, text } => body.html(content(html)?).text(content(text)?),
        };

        let message = Message::builder()
            .subject(content(mail.subject)?)
            .body(body.build())
            .build();

        let result = self
            .client
            .send_email()
            .from_email_address(mail.from)
            .destination(
                Destination::builder()
                    .set_to_addresses(Some(mail.to.to_vec()))
                    .set_cc_addresses(Some(mail.cc.to_vec()))
                    .set_bcc_addresses(Some(mail.bcc.to_vec()))
                    .build(),
            )
            .content(EmailContent::builder().simple(message).build())
            .set_configuration_set_name(self.configuration_set.clone())
            .email_tags(
                MessageTag::builder()
                    .name(EMAIL_ID_TAG)
                    .value(id.0.to_string())
                    .build()
                    .map_err(anyhow::Error::from)?,
            )
            .customize()
            // no send retry
            .config_override(aws_sdk_sesv2::Config::builder().retry_config(RetryConfig::disabled()))
            .send()
            .await
            .map_err(|err| match err.as_service_error() {
                Some(
                    SendEmailError::MessageRejected(_)
                    | SendEmailError::MailFromDomainNotVerifiedException(_)
                    | SendEmailError::BadRequestException(_),
                ) => ProviderError::Rejected(err.message().unwrap_or("rejected").to_string()),
                Some(SendEmailError::TooManyRequestsException(_)) => ProviderError::Throttled,
                _ if outcome_unknown(&err) => {
                    ProviderError::Uncertain(DisplayErrorContext(&err).to_string())
                }
                _ => other(err),
            })?;

        let id = result
            .message_id
            .ok_or_else(|| anyhow::anyhow!("SES returned no message id"))?;

        Ok(MessageId(id))
    }

    async fn create_identity(&self, domain: &str) -> Result<Vec<DnsRecord>, ProviderError> {
        let region = self
            .client
            .config()
            .region()
            .ok_or_else(|| anyhow::anyhow!("SES client has no region configured"))?
            .to_string();

        let result = self
            .client
            .create_email_identity()
            .email_identity(domain)
            .send()
            .await
            .map_err(|err| match err.as_service_error() {
                Some(CreateEmailIdentityError::AlreadyExistsException(_)) => {
                    ProviderError::AlreadyExists
                }
                Some(CreateEmailIdentityError::BadRequestException(_)) => {
                    ProviderError::Rejected(err.message().unwrap_or("rejected").to_string())
                }
                _ => other(err),
            })?;

        match self.configure_identity(domain, &result, &region).await {
            Ok(records) => Ok(records),
            Err(err) => match self.delete_identity(domain).await {
                Ok(()) | Err(ProviderError::NotFound) => Err(err),
                Err(cleanup) => Err(anyhow::anyhow!(
                    "{err}; rolling back SES identity {domain} also failed: {cleanup}"
                )
                .into()),
            },
        }
    }

    async fn delete_identity(&self, domain: &str) -> Result<(), ProviderError> {
        self.client
            .delete_email_identity()
            .email_identity(domain)
            .send()
            .await
            .map_err(|err| match err.as_service_error() {
                Some(DeleteEmailIdentityError::NotFoundException(_)) => ProviderError::NotFound,
                _ => other(err),
            })?;

        Ok(())
    }

    async fn check_identity(&self, domain: &str) -> Result<DomainCheck, ProviderError> {
        let result = self
            .client
            .get_email_identity()
            .email_identity(domain)
            .send()
            .await
            .map_err(|err| match err.as_service_error() {
                Some(GetEmailIdentityError::NotFoundException(_)) => ProviderError::NotFound,
                _ => other(err),
            })?;

        let status = match result.verification_status() {
            Some(VerificationStatus::Success) => DomainStatus::Verified,
            Some(VerificationStatus::Failed) => DomainStatus::Failed,
            Some(VerificationStatus::TemporaryFailure) => DomainStatus::TemporaryFailure,
            Some(VerificationStatus::Pending | VerificationStatus::NotStarted) | None => {
                DomainStatus::Pending
            }
            Some(unknown) => {
                return Err(anyhow::anyhow!(
                    "unknown SES verification status for {domain}: {}",
                    unknown
                )
                .into());
            }
        };

        let mail_from_status = match result
            .mail_from_attributes()
            .map(|attrs| attrs.mail_from_domain_status())
        {
            Some(MailFromDomainStatus::Success) => DomainStatus::Verified,
            Some(MailFromDomainStatus::Failed) => DomainStatus::Failed,
            Some(MailFromDomainStatus::TemporaryFailure) => DomainStatus::TemporaryFailure,
            Some(MailFromDomainStatus::Pending) | None => DomainStatus::Pending,
            Some(unknown) => {
                return Err(anyhow::anyhow!(
                    "unknown SES MAIL FROM status for {domain}: {}",
                    unknown
                )
                .into());
            }
        };

        Ok(DomainCheck {
            status,
            mail_from_status,
        })
    }
}

impl SesMailProvider {
    async fn configure_identity(
        &self,
        domain: &str,
        created: &CreateEmailIdentityOutput,
        region: &str,
    ) -> Result<Vec<DnsRecord>, ProviderError> {
        let dkim = created
            .dkim_attributes()
            .filter(|dkim| !dkim.tokens().is_empty())
            .ok_or_else(|| anyhow::anyhow!("SES returned no DKIM tokens for {domain}"))?;
        let zone = dkim.signing_hosted_zone().unwrap_or("dkim.amazonses.com");

        self.client
            .put_email_identity_mail_from_attributes()
            .email_identity(domain)
            .mail_from_domain(mail_from_domain(domain))
            .behavior_on_mx_failure(BehaviorOnMxFailure::UseDefaultValue)
            .send()
            .await
            .map_err(other)?;

        Ok(dns_records(domain, dkim.tokens(), zone, region))
    }
}

fn mail_from_domain(domain: &str) -> String {
    format!("{MAIL_FROM_SUBDOMAIN}.{domain}")
}

fn dns_records(
    domain: &str,
    dkim_tokens: &[String],
    dkim_zone: &str,
    region: &str,
) -> Vec<DnsRecord> {
    let record = |record_type: &str, name: String, value: String| DnsRecord {
        record_type: record_type.to_string(),
        name,
        value,
    };

    let mut records: Vec<DnsRecord> = dkim_tokens
        .iter()
        .map(|token| {
            record(
                "CNAME",
                format!("{token}._domainkey.{domain}"),
                format!("{token}.{dkim_zone}"),
            )
        })
        .collect();

    let mail_from = mail_from_domain(domain);
    records.extend([
        record(
            "MX",
            mail_from.clone(),
            format!("10 feedback-smtp.{region}.amazonses.com"),
        ),
        record(
            "TXT",
            mail_from,
            String::from("v=spf1 include:amazonses.com ~all"),
        ),
        record(
            "TXT",
            format!("_dmarc.{domain}"),
            String::from("v=DMARC1; p=none;"),
        ),
    ]);

    records
}

fn outcome_unknown<E>(err: &SdkError<E, HttpResponse>) -> bool {
    match err {
        SdkError::ConstructionFailure(_) => false,
        SdkError::DispatchFailure(failure) => !failure.is_user(),
        SdkError::ServiceError(_) => err
            .raw_response()
            .is_none_or(|response| response.status().is_server_error()),
        _ => true,
    }
}

fn other(err: impl std::error::Error) -> ProviderError {
    ProviderError::Other(anyhow::anyhow!("{}", DisplayErrorContext(&err)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_error(status: u16) -> SdkError<SendEmailError, HttpResponse> {
        use aws_smithy_types::body::SdkBody;

        SdkError::service_error(
            SendEmailError::unhandled("boom"),
            HttpResponse::new(status.try_into().unwrap(), SdkBody::empty()),
        )
    }

    #[test]
    fn server_errors_and_timeouts_have_unknown_outcome() {
        assert!(outcome_unknown(&service_error(500)));
        assert!(outcome_unknown(&service_error(503)));
        assert!(outcome_unknown(
            &SdkError::<SendEmailError, HttpResponse>::timeout_error("slow")
        ));
    }

    #[test]
    fn client_errors_and_unsent_requests_are_definite() {
        assert!(!outcome_unknown(&service_error(400)));
        assert!(!outcome_unknown(&service_error(429)));
        assert!(!outcome_unknown(
            &SdkError::<SendEmailError, HttpResponse>::construction_failure("bad input")
        ));
    }

    #[test]
    fn dns_records_cover_dkim_mail_from_and_dmarc() {
        let tokens = vec![String::from("abc"), String::from("def")];
        let records = dns_records("example.com", &tokens, "dkim.amazonses.com", "us-east-1");

        let actual: Vec<(&str, &str, &str)> = records
            .iter()
            .map(|r| (r.record_type.as_str(), r.name.as_str(), r.value.as_str()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    "CNAME",
                    "abc._domainkey.example.com",
                    "abc.dkim.amazonses.com"
                ),
                (
                    "CNAME",
                    "def._domainkey.example.com",
                    "def.dkim.amazonses.com"
                ),
                (
                    "MX",
                    "bounce.example.com",
                    "10 feedback-smtp.us-east-1.amazonses.com"
                ),
                (
                    "TXT",
                    "bounce.example.com",
                    "v=spf1 include:amazonses.com ~all"
                ),
                ("TXT", "_dmarc.example.com", "v=DMARC1; p=none;"),
            ]
        );
    }

    mod emulator {
        use super::*;
        use uuid::Uuid;

        fn domain() -> String {
            format!("{}.example.com", Uuid::new_v4())
        }

        async fn provider() -> Option<SesMailProvider> {
            crate::test_support::ses_client()
                .await
                .map(SesMailProvider::new)
        }

        #[tokio::test]
        async fn create_identity_returns_dkim_mail_from_and_dmarc_records() {
            let Some(ses) = provider().await else { return };
            let domain = domain();

            let records = ses.create_identity(&domain).await.unwrap();

            let dkim: Vec<_> = records
                .iter()
                .filter(|r| r.record_type == "CNAME")
                .collect();
            assert_eq!(
                dkim.len(),
                3,
                "SES Easy DKIM issues three tokens: {records:?}"
            );
            for r in dkim {
                let token = r
                    .name
                    .strip_suffix(&format!("._domainkey.{domain}"))
                    .unwrap();
                assert!(!token.is_empty());
                assert!(r.value.starts_with(&format!("{token}.")), "{r:?}");
            }

            let rest: Vec<_> = records
                .iter()
                .filter(|r| r.record_type != "CNAME")
                .map(|r| (r.record_type.clone(), r.name.clone(), r.value.clone()))
                .collect();
            let s = String::from;
            assert_eq!(
                rest,
                [
                    (
                        s("MX"),
                        format!("bounce.{domain}"),
                        s("10 feedback-smtp.us-east-1.amazonses.com")
                    ),
                    (
                        s("TXT"),
                        format!("bounce.{domain}"),
                        s("v=spf1 include:amazonses.com ~all")
                    ),
                    (s("TXT"), format!("_dmarc.{domain}"), s("v=DMARC1; p=none;")),
                ]
            );
        }

        #[tokio::test]
        async fn create_identity_twice_is_already_exists() {
            let Some(ses) = provider().await else { return };
            let domain = domain();

            ses.create_identity(&domain).await.unwrap();
            let err = ses.create_identity(&domain).await.unwrap_err();

            assert!(matches!(err, ProviderError::AlreadyExists), "{err:?}");
        }

        #[tokio::test]
        async fn new_identity_is_pending() {
            let Some(ses) = provider().await else { return };
            let domain = domain();

            ses.create_identity(&domain).await.unwrap();
            let check = ses.check_identity(&domain).await.unwrap();

            assert_eq!(check.status, DomainStatus::Pending);
            assert_eq!(check.mail_from_status, DomainStatus::Pending);
        }

        #[tokio::test]
        async fn check_unknown_identity_is_not_found() {
            let Some(ses) = provider().await else { return };

            let err = ses.check_identity(&domain()).await.unwrap_err();

            assert!(matches!(err, ProviderError::NotFound), "{err:?}");
        }

        #[tokio::test]
        async fn delete_identity_removes_it() {
            let Some(ses) = provider().await else { return };
            let domain = domain();
            ses.create_identity(&domain).await.unwrap();

            ses.delete_identity(&domain).await.unwrap();

            let err = ses.check_identity(&domain).await.unwrap_err();
            assert!(matches!(err, ProviderError::NotFound), "{err:?}");
            // The domain can be registered again once deleted.
            ses.create_identity(&domain).await.unwrap();
        }

        #[tokio::test]
        async fn delete_unknown_identity_is_not_found() {
            let Some(ses) = provider().await else { return };

            let err = ses.delete_identity(&domain()).await.unwrap_err();

            assert!(matches!(err, ProviderError::NotFound), "{err:?}");
        }

        #[tokio::test]
        async fn send_from_unverified_identity_is_rejected() {
            let Some(ses) = provider().await else { return };
            let domain = domain();
            ses.create_identity(&domain).await.unwrap();
            let from = format!("noreply@{domain}");
            let to = [String::from("someone@example.org")];
            let mail = OutgoingEmail {
                from: &from,
                to: &to,
                cc: &[],
                bcc: &[],
                subject: "hello",
                body: EmailBody::Both {
                    html: "<p>hi</p>",
                    text: "hi",
                },
            };

            let err = ses
                .send_email(EmailId(Uuid::new_v4()), &mail)
                .await
                .err()
                .expect("SES must reject mail from an unverified identity");

            assert!(matches!(err, ProviderError::Rejected(_)), "{err:?}");
        }
    }
}
