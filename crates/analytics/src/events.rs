use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use db::PgPool;
use identity::ProjectId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{prelude::FromRow, types::Json};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventId(pub Uuid);

#[derive(FromRow, Debug, Serialize, ToSchema)]
pub struct Event {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub actor_id: String,
    pub timestamp: DateTime<Utc>,
    #[sqlx(json)]
    #[schema(value_type = Object)]
    pub properties: Map<String, Value>,
    /// When the event was reported.
    pub created_at: DateTime<Utc>,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Deserialize, ToSchema)]
pub struct NewEvent {
    pub name: String,
    /// Identifies who performed the event, e.g. a user id. Unique active users are counted by this.
    pub actor_id: String,
    /// When the event happened. Defaults to the time of the request.
    #[serde(default = "Utc::now")]
    pub timestamp: DateTime<Utc>,
    /// Any additional data, up to 16 KiB of JSON.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub properties: Map<String, Value>,
    /// Unique to this event within the project, e.g. a UUID. An event whose key was already recorded
    /// is skipped, so a request can be retried safely.
    pub idempotency_key: Option<String>,
}

#[derive(FromRow, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct DailyActiveUsers {
    /// Day in the requested timezone.
    pub date: NaiveDate,
    pub active_users: i64,
}

#[derive(FromRow, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct EventCount {
    pub name: String,
    pub count: i64,
    /// Distinct actors with at least one of these events.
    pub unique_users: i64,
}

/// Includes `start` and excludes `end`, so adjacent ranges never share an event.
#[derive(Clone, Copy, Debug)]
pub struct TimeRange {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

impl TimeRange {
    /// Returns `None` unless `start` is before `end`.
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>) -> Option<Self> {
        (start < end).then_some(Self { start, end })
    }

    pub fn duration(&self) -> Duration {
        self.end - self.start
    }
}

pub trait EventRepo {
    /// Stores all of the events or none of them, skipping any whose idempotency key is already used.
    /// Returns how many were stored.
    fn create_many(
        &self,
        project: ProjectId,
        events: &[NewEvent],
    ) -> impl Future<Output = Result<u64>> + Send;
    /// Newest first. Pass the last event of a page as `before` to get the next page.
    fn list(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        limit: i64,
        before: Option<EventId>,
    ) -> impl Future<Output = Result<Vec<Event>>> + Send;
    fn count_actors(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
    ) -> impl Future<Output = Result<i64>> + Send;
    /// One entry per day of `timezone` in the range, oldest first, including days without events.
    fn count_actors_daily(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        timezone: Tz,
    ) -> impl Future<Output = Result<Vec<DailyActiveUsers>>> + Send;
    /// Most frequent first.
    fn count_by_name(
        &self,
        project: ProjectId,
        range: TimeRange,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<EventCount>>> + Send;
}

#[derive(Clone)]
pub struct PostgresEventRepo {
    db: PgPool,
}

impl PostgresEventRepo {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

impl EventRepo for PostgresEventRepo {
    async fn create_many(&self, project: ProjectId, events: &[NewEvent]) -> Result<u64> {
        let names: Vec<&str> = events.iter().map(|e| e.name.as_str()).collect();
        let actors: Vec<&str> = events.iter().map(|e| e.actor_id.as_str()).collect();
        let timestamps: Vec<DateTime<Utc>> = events.iter().map(|e| e.timestamp).collect();
        let properties: Vec<Json<&Map<String, Value>>> =
            events.iter().map(|e| Json(&e.properties)).collect();
        let keys: Vec<Option<&str>> = events
            .iter()
            .map(|e| e.idempotency_key.as_deref())
            .collect();

        // Sorted by key so concurrent batches sharing keys can't deadlock.
        let result = sqlx::query(
            r"
        insert into analytics.events (
            project_id, name, actor_id, timestamp, properties, idempotency_key
        )
        select $1, e.* from unnest($2::text[], $3::text[], $4::timestamptz[], $5::jsonb[], $6::text[])
            as e (name, actor_id, timestamp, properties, idempotency_key)
        order by e.idempotency_key
        on conflict (project_id, idempotency_key) where idempotency_key is not null do nothing
        ",
        )
        .bind(project.0)
        .bind(names)
        .bind(actors)
        .bind(timestamps)
        .bind(properties)
        .bind(keys)
        .execute(&self.db)
        .await?;

        Ok(result.rows_affected())
    }

    async fn list(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        limit: i64,
        before: Option<EventId>,
    ) -> Result<Vec<Event>> {
        let events: Vec<Event> = sqlx::query_as(
            r"
        select * from analytics.events
        where project_id = $1
          and timestamp >= $2
          and timestamp < $3
          and ($6::text is null or name = $6)
          and (
            $5::uuid is null
            or (timestamp, id) < (
                select timestamp, id from analytics.events
                where project_id = $1 and id = $5
            )
          )
        order by timestamp desc, id desc
        limit $4
        ",
        )
        .bind(project.0)
        .bind(range.start)
        .bind(range.end)
        .bind(limit)
        .bind(before.map(|e| e.0))
        .bind(name)
        .fetch_all(&self.db)
        .await?;

        Ok(events)
    }

    async fn count_actors(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
    ) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(
            r"
        select count(distinct actor_id) from analytics.events
        where project_id = $1
          and timestamp >= $2
          and timestamp < $3
          and ($4::text is null or name = $4)
        ",
        )
        .bind(project.0)
        .bind(range.start)
        .bind(range.end)
        .bind(name)
        .fetch_one(&self.db)
        .await?;

        Ok(count)
    }

    async fn count_actors_daily(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        timezone: Tz,
    ) -> Result<Vec<DailyActiveUsers>> {
        // The series stops just short of the exclusive end, so an end at midnight adds no extra day.
        let days: Vec<DailyActiveUsers> = sqlx::query_as(
            r"
        select day::date as date, coalesce(counts.active_users, 0) as active_users
        from generate_series(
            date_trunc('day', $2::timestamptz at time zone $4),
            ($3::timestamptz - interval '1 microsecond') at time zone $4,
            interval '1 day'
        ) as day
        left join (
            select date_trunc('day', e.timestamp at time zone $4) as day,
                   count(distinct e.actor_id) as active_users
            from analytics.events e
            where e.project_id = $1
              and e.timestamp >= $2
              and e.timestamp < $3
              and ($5::text is null or e.name = $5)
            group by 1
        ) counts using (day)
        order by day
        ",
        )
        .bind(project.0)
        .bind(range.start)
        .bind(range.end)
        .bind(timezone.name())
        .bind(name)
        .fetch_all(&self.db)
        .await?;

        Ok(days)
    }

    async fn count_by_name(
        &self,
        project: ProjectId,
        range: TimeRange,
        limit: i64,
    ) -> Result<Vec<EventCount>> {
        let counts: Vec<EventCount> = sqlx::query_as(
            r"
        select name, count(*) as count, count(distinct actor_id) as unique_users
        from analytics.events
        where project_id = $1
          and timestamp >= $2
          and timestamp < $3
        group by name
        order by count(*) desc, name
        limit $4
        ",
        )
        .bind(project.0)
        .bind(range.start)
        .bind(range.end)
        .bind(limit)
        .fetch_all(&self.db)
        .await?;

        Ok(counts)
    }
}
