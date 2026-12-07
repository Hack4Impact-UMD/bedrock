use crate::courier::Courier;

mod courier;
mod domains;
mod mail;
mod mail_provider;
#[cfg(test)]
mod test_support;

pub use courier::{CourierError, Feedback};
pub use domains::{DnsRecord, Domain, DomainCheck, DomainId, DomainOwner, DomainStatus};
pub use mail::{Email, EmailId, EmailStatus};
pub use mail::{ReputationLimit, SendMode, SendQuota};
pub use mail_provider::OutgoingEmail;
pub use mail_provider::ProviderError;
pub use mail_provider::{EMAIL_ID_TAG, EmailBody};

pub type PgCourierService = Courier<domains::PostgresDomainRepo, mail::PostgresEmailRepo>;
