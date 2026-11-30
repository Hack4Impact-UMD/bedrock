use crate::courier::Courier;

mod courier;
mod domains;
mod mail;
mod mail_provider;
#[cfg(test)]
mod test_support;

pub use courier::{CourierError, Feedback};
pub use domains::{DnsRecord, Domain, DomainCheck, DomainId, DomainOwner, DomainStatus};
pub use mail::SendMode;
pub use mail::{Email, EmailId, EmailStatus};
pub use mail_provider::EmailBody;
pub use mail_provider::OutgoingEmail;
pub use mail_provider::ProviderError;

pub type PgCourierService = Courier<domains::PostgresDomainRepo, mail::PostgresEmailRepo>;
