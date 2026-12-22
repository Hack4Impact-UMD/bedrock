use anyhow::Result;
use chrono::Duration;
use db::PgPool;
use identity::ProjectId;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::prelude::FromRow;
use sqlx::types::chrono::DateTime;
use sqlx::types::chrono::Utc;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::domains::DomainId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmailId(pub Uuid);

#[derive(
    Default, sqlx::Type, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema,
)]
#[sqlx(type_name = "courier.send_mode", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    #[default]
    Live,
    Test,
}

#[derive(sqlx::Type, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[sqlx(type_name = "courier.email_status", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum EmailStatus {
    Sent,
    /// The provider definitely did not accept the message.
    Failed,
    /// The send failed in a way that leaves it unclear whether the provider accepted the message,
    /// so it may still be delivered. Callers must not treat it as safe to retry.
    Unknown,
    Bounce,
    Complain,
}

#[derive(FromRow, Debug, Serialize, ToSchema)]
pub struct Email {
    pub id: Uuid,
    pub project_id: Uuid,
    pub domain_id: Option<Uuid>,
    pub mode: SendMode,
    pub from_address: String,
    pub to_addresses: Vec<String>,
    pub cc_addresses: Vec<String>,
    pub bcc_addresses: Vec<String>,
    pub subject: String,
    /// The HTML part, if the email had one.
    pub body: Option<String>,
    pub status: EmailStatus,
    pub provider_message_id: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// used to create email row
#[derive(Debug)]
pub struct NewEmail<'a> {
    pub domain: DomainId,
    pub status: EmailStatus,
    pub mode: SendMode,
    pub from_address: &'a str,
    pub to_addresses: &'a [String],
    pub cc_addresses: &'a [String],
    pub bcc_addresses: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    pub provider_message_id: Option<&'a str>,
    pub error: Option<&'a str>,
}

/// What the provider said about a send.
#[derive(Debug)]
pub struct SendOutcome<'a> {
    pub status: EmailStatus,
    pub provider_message_id: Option<&'a str>,
    pub error: Option<&'a str>,
}

#[derive(Clone, Copy, Debug)]
pub struct SendQuota {
    limit: i64,
    window: Duration,
}

impl SendQuota {
    pub fn new(limit: i64, window_secs: i64) -> Option<Self> {
        (limit > 0 && window_secs > 0).then(|| Self {
            limit,
            window: Duration::seconds(window_secs),
        })
    }

    pub fn limit(&self) -> i64 {
        self.limit
    }

    pub fn window_secs(&self) -> i64 {
        self.window.num_seconds()
    }
}

impl Default for SendQuota {
    fn default() -> Self {
        Self {
            limit: 100,
            window: Duration::hours(1),
        }
    }
}

// enforces project reputation limits
#[derive(Clone, Copy, Debug)]
pub struct ReputationLimit {
    window: Duration,
    min_sends: i64,
    max_bounce_rate: f64,
    max_complaint_rate: f64,
}

impl ReputationLimit {
    /// Returns `None` unless the window and minimum are positive and both rates are in (0, 1].
    pub fn new(
        window_secs: i64,
        min_sends: i64,
        max_bounce_rate: f64,
        max_complaint_rate: f64,
    ) -> Option<Self> {
        let rate_ok = |r: f64| r > 0.0 && r <= 1.0;
        (window_secs > 0
            && min_sends > 0
            && rate_ok(max_bounce_rate)
            && rate_ok(max_complaint_rate))
        .then(|| Self {
            window: Duration::seconds(window_secs),
            min_sends,
            max_bounce_rate,
            max_complaint_rate,
        })
    }

    pub fn window_secs(&self) -> i64 {
        self.window.num_seconds()
    }

    pub fn min_sends(&self) -> i64 {
        self.min_sends
    }

    pub fn max_bounce_rate(&self) -> f64 {
        self.max_bounce_rate
    }

    pub fn max_complaint_rate(&self) -> f64 {
        self.max_complaint_rate
    }
}

impl Default for ReputationLimit {
    fn default() -> Self {
        Self {
            window: Duration::hours(24),
            min_sends: 20,
            max_bounce_rate: 0.05,
            max_complaint_rate: 0.01,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateEmailError {
    #[error("send quota exceeded, retry in {retry_after}s")]
    QuotaExceeded { retry_after: u64 },
    #[error("sending paused: recent bounce or complaint rate too high, retry in {retry_after}s")]
    ReputationPaused { retry_after: u64 },
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for CreateEmailError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.into())
    }
}

pub trait EmailRepo {
    fn create(
        &self,
        project: ProjectId,
        email: &NewEmail<'_>,
    ) -> impl Future<Output = std::result::Result<Email, CreateEmailError>> + Send;
    /// Records the provider's answer for an email created before it was sent.
    fn record_outcome(
        &self,
        id: EmailId,
        outcome: &SendOutcome<'_>,
    ) -> impl Future<Output = Result<Option<Email>>> + Send;
    /// A complaint is never overwritten, since it is the more severe reputation signal.
    fn set_status(
        &self,
        id: EmailId,
        status: EmailStatus,
    ) -> impl Future<Output = Result<Option<Email>>> + Send;
    fn get(&self, id: EmailId) -> impl Future<Output = Result<Option<Email>>> + Send;
    /// Newest first. Pass the last email of a page as `before` to get the next page.
    fn list(
        &self,
        project: ProjectId,
        limit: i64,
        before: Option<EmailId>,
    ) -> impl Future<Output = Result<Vec<Email>>> + Send;
    fn list_from_domain(
        &self,
        domain: DomainId,
        limit: i64,
        before: Option<EmailId>,
    ) -> impl Future<Output = Result<Vec<Email>>> + Send;
}

#[derive(Clone)]
pub struct PostgresEmailRepo {
    db: PgPool,
    quota: SendQuota,
    reputation: ReputationLimit,
}

impl PostgresEmailRepo {
    pub fn new(db: PgPool) -> Self {
        Self {
            db,
            quota: SendQuota::default(),
            reputation: ReputationLimit::default(),
        }
    }

    pub fn with_quota(self, quota: SendQuota) -> Self {
        Self { quota, ..self }
    }

    pub fn with_reputation_limit(self, reputation: ReputationLimit) -> Self {
        Self { reputation, ..self }
    }
}

impl EmailRepo for PostgresEmailRepo {
    async fn create(
        &self,
        project: ProjectId,
        email: &NewEmail<'_>,
    ) -> std::result::Result<Email, CreateEmailError> {
        let mut tx = self.db.begin().await?;

        lock_project(&mut tx, project).await?;
        if let Some(retry_after) = reputation_paused(&mut tx, project, &self.reputation).await? {
            return Err(CreateEmailError::ReputationPaused {
                retry_after: retry_after.max(1) as u64,
            });
        }
        if let Some(retry_after) =
            exceeds_quota(&mut tx, project, self.quota.limit, self.quota.window).await?
        {
            return Err(CreateEmailError::QuotaExceeded {
                retry_after: retry_after.max(1) as u64,
            });
        }

        let email: Email = sqlx::query_as(
            r"
        insert into courier.emails (
            project_id, domain_id, mode, from_address, to_addresses, cc_addresses, bcc_addresses,
            subject, body, status, provider_message_id, error
        )
        values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        returning *
        ",
        )
        .bind(project.0)
        .bind(email.domain.0)
        .bind(email.mode)
        .bind(email.from_address)
        .bind(email.to_addresses)
        .bind(email.cc_addresses)
        .bind(email.bcc_addresses)
        .bind(email.subject)
        .bind(email.body)
        .bind(email.status)
        .bind(email.provider_message_id)
        .bind(email.error)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(email)
    }

    async fn record_outcome(
        &self,
        id: EmailId,
        outcome: &SendOutcome<'_>,
    ) -> Result<Option<Email>> {
        let email: Option<Email> = sqlx::query_as(
            r"
        update courier.emails
        set status = (
            case when status in ('bounce', 'complain') 
            then status 
            else $2
            end
        ), 
        provider_message_id = $3, error = $4
        where id = $1
        returning *
        ",
        )
        .bind(id.0)
        .bind(outcome.status)
        .bind(outcome.provider_message_id)
        .bind(outcome.error)
        .fetch_optional(&self.db)
        .await?;

        Ok(email)
    }

    async fn set_status(&self, id: EmailId, status: EmailStatus) -> Result<Option<Email>> {
        let email: Option<Email> = sqlx::query_as(
            r"
        update courier.emails
        set status = case when status = 'complain' then status else $2 end
        where id = $1
        returning *
        ",
        )
        .bind(id.0)
        .bind(status)
        .fetch_optional(&self.db)
        .await?;

        Ok(email)
    }

    async fn get(&self, id: EmailId) -> Result<Option<Email>> {
        let email: Option<Email> = sqlx::query_as(
            r"
        select * from courier.emails
        where id = $1
        ",
        )
        .bind(id.0)
        .fetch_optional(&self.db)
        .await?;

        Ok(email)
    }

    async fn list(
        &self,
        project: ProjectId,
        limit: i64,
        before: Option<EmailId>,
    ) -> Result<Vec<Email>> {
        let emails: Vec<Email> = sqlx::query_as(
            r"
        select * from courier.emails
        where project_id = $1
          and (
            $3::uuid is null
            or (created_at, id) < (
                select created_at, id from courier.emails
                where project_id = $1 and id = $3
            )
          )
        order by created_at desc, id desc
        limit $2
        ",
        )
        .bind(project.0)
        .bind(limit)
        .bind(before.map(|e| e.0))
        .fetch_all(&self.db)
        .await?;

        Ok(emails)
    }

    async fn list_from_domain(
        &self,
        domain_id: DomainId,
        limit: i64,
        before: Option<EmailId>,
    ) -> Result<Vec<Email>> {
        let emails: Vec<Email> = sqlx::query_as(
            r"
        select * from courier.emails
        where domain_id = $1
          and (
            $3::uuid is null
            or (created_at, id) < (
                select created_at, id from courier.emails
                where domain_id = $1 and id = $3
            )
          )
        order by created_at desc, id desc
        limit $2
        ",
        )
        .bind(domain_id.0)
        .bind(limit)
        .bind(before.map(|e| e.0))
        .fetch_all(&self.db)
        .await?;

        Ok(emails)
    }
}

async fn lock_project(tx: &mut PgConnection, project: ProjectId) -> Result<()> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(project.0)
        .execute(&mut *tx)
        .await?;

    Ok(())
}

async fn exceeds_quota(
    conn: &mut PgConnection,
    project: ProjectId,
    quota: i64,
    window: Duration,
) -> Result<Option<i64>> {
    let retry_after: Option<i64> = sqlx::query_scalar(
        r"
        select ceil(extract(epoch from created_at + make_interval(secs => $2) - now()))::bigint
        from courier.emails
        where project_id = $1 and mode = 'live' and created_at > now() - make_interval(secs => $2)
        order by created_at desc
        offset $3 - 1 limit 1
        ",
    )
    .bind(project.0)
    .bind(window.num_seconds())
    .bind(quota)
    .fetch_optional(conn)
    .await?;

    Ok(retry_after)
}

async fn reputation_paused(
    conn: &mut PgConnection,
    project: ProjectId,
    limit: &ReputationLimit,
) -> Result<Option<i64>> {
    let retry_after: Option<i64> = sqlx::query_scalar(
        r"
        with recent as (
            select id, created_at, status,
                cardinality(to_addresses) + cardinality(cc_addresses)
                    + cardinality(bcc_addresses) as recipients
            from courier.emails
            where project_id = $1 and mode = 'live' and status <> 'failed'
              and created_at > now() - make_interval(secs => $2)
        ),
        tallied as (
            select id, created_at,
                sum(recipients) over everything as total,
                sum(case when status = 'bounce' then recipients else 0 end) over everything as bounces,
                sum(case when status = 'complain' then recipients else 0 end) over everything as complaints,
                sum(recipients) over aged as gone,
                sum(case when status = 'bounce' then recipients else 0 end) over aged as gone_bounces,
                sum(case when status = 'complain' then recipients else 0 end) over aged as gone_complaints
            from recent
            window everything as (), aged as (order by created_at, id)
        )
        select ceil(extract(epoch from created_at + make_interval(secs => $2) - now()))::bigint
        from tallied
        where total >= $3
          and (bounces > $4 * total or complaints > $5 * total)
          and (total - gone < $3
               or (bounces - gone_bounces <= $4 * (total - gone)
                   and complaints - gone_complaints <= $5 * (total - gone)))
        order by created_at, id
        limit 1
        ",
    )
    .bind(project.0)
    .bind(limit.window.num_seconds())
    .bind(limit.min_sends)
    .bind(limit.max_bounce_rate)
    .bind(limit.max_complaint_rate)
    .fetch_optional(conn)
    .await?;

    Ok(retry_after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::{DomainOwner, DomainRepo, PostgresDomainRepo};

    async fn create_project(pool: &PgPool, slug: &str) -> ProjectId {
        let (id,): (Uuid,) = sqlx::query_as(
            "insert into identity.projects (slug, name) values ($1, 'Demo') returning id",
        )
        .bind(slug)
        .fetch_one(pool)
        .await
        .unwrap();

        ProjectId(id)
    }

    async fn create_domain(pool: &PgPool, owner: DomainOwner, name: &str) -> DomainId {
        let domain = PostgresDomainRepo::new(pool.clone())
            .create(owner, name, &[])
            .await
            .unwrap();

        DomainId(domain.id)
    }

    fn email<'a>(domain: DomainId, to: &'a [String]) -> NewEmail<'a> {
        NewEmail {
            domain,
            status: EmailStatus::Sent,
            mode: SendMode::Live,
            from_address: "hi@example.com",
            to_addresses: to,
            cc_addresses: &[],
            bcc_addresses: &[],
            subject: "Hello",
            body: "Body",
            provider_message_id: Some("ses-123"),
            error: None,
        }
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn create_and_get(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string(), "b@test.com".to_string()];
        let cc = vec!["c@test.com".to_string()];

        let created = repo
            .create(
                project,
                &NewEmail {
                    cc_addresses: &cc,
                    ..email(domain, &to)
                },
            )
            .await
            .unwrap();

        let fetched = repo.get(EmailId(created.id)).await.unwrap().unwrap();
        assert_eq!(fetched.domain_id, Some(domain.0));
        assert_eq!(fetched.mode, SendMode::Live);
        assert_eq!(fetched.status, EmailStatus::Sent);
        assert_eq!(fetched.to_addresses, to);
        assert_eq!(fetched.cc_addresses, cc);
        assert!(fetched.bcc_addresses.is_empty());
        assert_eq!(fetched.body.as_deref(), Some("Body"));
        assert_eq!(fetched.provider_message_id.as_deref(), Some("ses-123"));
        assert!(fetched.error.is_none());
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn stores_failed_and_unknown_status(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string()];

        for status in [EmailStatus::Failed, EmailStatus::Unknown] {
            let created = repo
                .create(
                    project,
                    &NewEmail {
                        status,
                        provider_message_id: None,
                        error: Some("boom"),
                        ..email(domain, &to)
                    },
                )
                .await
                .unwrap();

            assert_eq!(created.status, status);
            assert_eq!(created.error.as_deref(), Some("boom"));
        }
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn sets_bounce_and_complain(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string()];
        let created = repo.create(project, &email(domain, &to)).await.unwrap();

        for status in [EmailStatus::Bounce, EmailStatus::Complain] {
            let updated = repo
                .set_status(EmailId(created.id), status)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(updated.id, created.id);
            assert_eq!(updated.status, status);
        }
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn bounce_does_not_overwrite_complaint(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string(), "b@test.com".to_string()];
        let id = EmailId(repo.create(project, &email(domain, &to)).await.unwrap().id);

        repo.set_status(id, EmailStatus::Complain).await.unwrap();
        let updated = repo
            .set_status(id, EmailStatus::Bounce)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, EmailStatus::Complain);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn set_status_of_unknown_email_is_none(pool: PgPool) {
        let repo = PostgresEmailRepo::new(pool);

        let updated = repo
            .set_status(EmailId(Uuid::new_v4()), EmailStatus::Bounce)
            .await
            .unwrap();
        assert!(updated.is_none());
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn list_pages_newest_first(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string()];

        for _ in 0..5 {
            repo.create(project, &email(domain, &to)).await.unwrap();
        }

        let all: Vec<Uuid> = repo
            .list(project, 10, None)
            .await
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(all.len(), 5);

        let first = repo.list(project, 2, None).await.unwrap();
        let second = repo
            .list(project, 2, Some(EmailId(first[1].id)))
            .await
            .unwrap();
        let third = repo
            .list(project, 2, Some(EmailId(second[1].id)))
            .await
            .unwrap();
        let paged: Vec<Uuid> = first
            .iter()
            .chain(&second)
            .chain(&third)
            .map(|e| e.id)
            .collect();
        assert_eq!(paged, all);
        assert_eq!(third.len(), 1);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn list_from_domain_pages_newest_first(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let other = create_domain(&pool, DomainOwner::Project(project), "other.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string()];

        for _ in 0..3 {
            repo.create(project, &email(domain, &to)).await.unwrap();
        }
        let other_id = EmailId(repo.create(project, &email(other, &to)).await.unwrap().id);

        let all: Vec<Uuid> = repo
            .list_from_domain(domain, 10, None)
            .await
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(all.len(), 3);

        let first = repo.list_from_domain(domain, 2, None).await.unwrap();
        let second = repo
            .list_from_domain(domain, 2, Some(EmailId(first[1].id)))
            .await
            .unwrap();
        let paged: Vec<Uuid> = first.iter().chain(&second).map(|e| e.id).collect();
        assert_eq!(paged, all);

        // A cursor from another domain matches nothing.
        assert!(
            repo.list_from_domain(domain, 10, Some(other_id))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn emails_are_scoped_to_their_project(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool);
        let to = vec!["a@test.com".to_string()];
        let id = EmailId(repo.create(project, &email(domain, &to)).await.unwrap().id);

        assert!(repo.list(other, 10, None).await.unwrap().is_empty());
        assert!(repo.list(other, 10, Some(id)).await.unwrap().is_empty());
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn deleting_domain_keeps_email(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let repo = PostgresEmailRepo::new(pool.clone());
        let to = vec!["a@test.com".to_string()];
        let id = EmailId(repo.create(project, &email(domain, &to)).await.unwrap().id);

        assert!(
            PostgresDomainRepo::new(pool.clone())
                .delete(DomainOwner::Project(project), domain)
                .await
                .unwrap()
        );

        let email = repo.get(id).await.unwrap().unwrap();
        assert_eq!(email.project_id, project.0);
        assert!(email.domain_id.is_none());
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn any_project_can_send_from_a_shared_domain(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let domain = create_domain(&pool, DomainOwner::Shared, "example.com").await;
        let repo = PostgresEmailRepo::new(pool.clone());
        let to = vec!["a@test.com".to_string()];

        let mut ids = Vec::new();
        for p in [project, other] {
            let created = repo.create(p, &email(domain, &to)).await.unwrap();
            assert_eq!(created.domain_id, Some(domain.0));
            ids.push(EmailId(created.id));
        }

        assert!(
            PostgresDomainRepo::new(pool)
                .delete(DomainOwner::Shared, domain)
                .await
                .unwrap()
        );
        for id in ids {
            let email = repo.get(id).await.unwrap().unwrap();
            assert!(email.domain_id.is_none());
        }
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn create_rejects_sends_over_quota(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let domain = create_domain(&pool, DomainOwner::Shared, "example.com").await;
        let quota = SendQuota::new(3, 3600).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_quota(quota);
        let to = vec!["a@test.com".to_string()];

        for _ in 0..quota.limit() {
            repo.create(project, &email(domain, &to)).await.unwrap();
        }

        let err = repo.create(project, &email(domain, &to)).await.unwrap_err();
        let CreateEmailError::QuotaExceeded { retry_after } = err else {
            panic!("expected QuotaExceeded, got {err:?}");
        };
        let window = quota.window_secs() as u64;
        assert!((window - 60..=window).contains(&retry_after));

        repo.create(other, &email(domain, &to)).await.unwrap();
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn test_sends_do_not_count_toward_quota(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let quota = SendQuota::new(3, 3600).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_quota(quota);
        let to = vec!["a@test.com".to_string()];
        let test = |domain| NewEmail {
            mode: SendMode::Test,
            ..email(domain, &to)
        };

        for _ in 0..quota.limit() {
            repo.create(project, &test(domain)).await.unwrap();
        }

        repo.create(project, &email(domain, &to)).await.unwrap();
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn create_pauses_projects_with_high_bounce_rate(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let domain = create_domain(&pool, DomainOwner::Shared, "example.com").await;
        let limit = ReputationLimit::new(3600, 4, 0.25, 0.25).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_reputation_limit(limit);
        let to = vec!["a@test.com".to_string()];

        let mut ids = Vec::new();
        for _ in 0..4 {
            ids.push(EmailId(
                repo.create(project, &email(domain, &to)).await.unwrap().id,
            ));
        }
        repo.set_status(ids[0], EmailStatus::Bounce).await.unwrap();
        repo.create(project, &email(domain, &to)).await.unwrap();

        repo.set_status(ids[1], EmailStatus::Bounce).await.unwrap();
        let err = repo.create(project, &email(domain, &to)).await.unwrap_err();
        let CreateEmailError::ReputationPaused { retry_after } = err else {
            panic!("expected ReputationPaused, got {err:?}");
        };
        let window = limit.window_secs() as u64;
        assert!((window - 60..=window).contains(&retry_after));

        repo.create(other, &email(domain, &to)).await.unwrap();
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn create_pauses_projects_with_high_complaint_rate(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let limit = ReputationLimit::new(3600, 4, 1.0, 0.25).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_reputation_limit(limit);
        let to = vec!["a@test.com".to_string()];

        let mut ids = Vec::new();
        for _ in 0..4 {
            ids.push(EmailId(
                repo.create(project, &email(domain, &to)).await.unwrap().id,
            ));
        }
        repo.set_status(ids[0], EmailStatus::Complain)
            .await
            .unwrap();
        repo.create(project, &email(domain, &to)).await.unwrap();

        repo.set_status(ids[1], EmailStatus::Complain)
            .await
            .unwrap();
        let err = repo.create(project, &email(domain, &to)).await.unwrap_err();
        let CreateEmailError::ReputationPaused { retry_after } = err else {
            panic!("expected ReputationPaused, got {err:?}");
        };
        let window = limit.window_secs() as u64;
        assert!((window - 60..=window).contains(&retry_after));
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn reputation_limit_counts_recipients(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let limit = ReputationLimit::new(3600, 8, 0.25, 0.25).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_reputation_limit(limit);
        let one = vec!["a@test.com".to_string()];
        let two = vec!["b@test.com".to_string(), "c@test.com".to_string()];
        let wide = NewEmail {
            cc_addresses: &two,
            bcc_addresses: &two,
            ..email(domain, &two)
        };

        let bounced = EmailId(repo.create(project, &email(domain, &one)).await.unwrap().id);
        repo.set_status(bounced, EmailStatus::Bounce).await.unwrap();
        let wide_id = EmailId(repo.create(project, &wide).await.unwrap().id);
        repo.create(project, &email(domain, &one)).await.unwrap();

        // 1 of 8 recipients bounced, though 1 of 3 emails did.
        repo.create(project, &email(domain, &one)).await.unwrap();

        repo.set_status(wide_id, EmailStatus::Bounce).await.unwrap();
        let err = repo
            .create(project, &email(domain, &one))
            .await
            .unwrap_err();
        assert!(matches!(err, CreateEmailError::ReputationPaused { .. }));
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn reputation_limit_ignores_projects_below_min_sends(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let domain = create_domain(&pool, DomainOwner::Project(project), "example.com").await;
        let limit = ReputationLimit::new(3600, 4, 0.25, 0.25).unwrap();
        let repo = PostgresEmailRepo::new(pool).with_reputation_limit(limit);
        let to = vec!["a@test.com".to_string()];

        for _ in 0..3 {
            let id = EmailId(repo.create(project, &email(domain, &to)).await.unwrap().id);
            repo.set_status(id, EmailStatus::Bounce).await.unwrap();
        }

        repo.create(project, &email(domain, &to)).await.unwrap();
    }
}
