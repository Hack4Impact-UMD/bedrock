mod auth;
mod identity;
mod keys;
mod projects;
mod users;

pub use identity::{ApiKeyId, Identity, IdentityError, NewApiKey, ProjectId, UserId};
pub use keys::ApiKey;
pub use projects::Project;
pub use users::User;

pub type PgIdentityService =
    Identity<keys::PostgresApiKeyRepo, projects::PostgresProjectRepo, users::PostgresUserRepo>;
