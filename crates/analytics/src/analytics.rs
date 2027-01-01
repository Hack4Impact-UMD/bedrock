use chrono::Duration;
use chrono_tz::Tz;
use db::PgPool;
use identity::ProjectId;

use crate::events::{
    DailyActiveUsers, Event, EventCount, EventId, EventRepo, NewEvent, PostgresEventRepo, TimeRange,
};

// Keeps a batch of maximum-size events under the 5 MB request body limit in the api crate.
const MAX_BATCH: usize = 200;
const MAX_TEXT_LEN: usize = 200;
const MAX_PROPERTIES_BYTES: usize = 16 * 1024;
const MAX_DAILY_RANGE_DAYS: i64 = 366;

#[derive(Debug, thiserror::Error)]
pub enum AnalyticsError {
    #[error("a request must have 1 to {MAX_BATCH} events")]
    InvalidBatchSize,
    #[error("events[{index}]: {reason}")]
    InvalidEvent { index: usize, reason: String },
    #[error("start must be before end")]
    InvalidRange,
    #[error("range must be at most {MAX_DAILY_RANGE_DAYS} days")]
    RangeTooLong,
    #[error("unsupported value: {0}")]
    UnsupportedValue(String),
    #[error(transparent)]
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for AnalyticsError {
    fn from(err: anyhow::Error) -> Self {
        let db_err = err
            .downcast_ref::<sqlx::Error>()
            .and_then(|e| e.as_database_error());

        // Valid JSON can still hold values Postgres can't store: NUL characters (22021 in text,
        // 22P05 in jsonb), and out of range timestamps (22008) or numbers (22003).
        match db_err.and_then(|e| Some((e.code()?, e.message()))) {
            Some((code, message))
                if matches!(code.as_ref(), "22021" | "22P05" | "22008" | "22003") =>
            {
                Self::UnsupportedValue(message.to_string())
            }
            _ => Self::Internal(err),
        }
    }
}

#[derive(Clone)]
pub struct Analytics<E: EventRepo> {
    events: E,
}

impl Analytics<PostgresEventRepo> {
    pub fn postgres(pool: PgPool) -> Self {
        Self {
            events: PostgresEventRepo::new(pool),
        }
    }
}

impl<E: EventRepo> Analytics<E> {
    /// Records all of the events, or none of them if any is invalid. Returns how many were recorded,
    /// which excludes events whose idempotency key was already used.
    pub async fn record_events(
        &self,
        project: ProjectId,
        events: &[NewEvent],
    ) -> Result<u64, AnalyticsError> {
        if events.is_empty() || events.len() > MAX_BATCH {
            return Err(AnalyticsError::InvalidBatchSize);
        }
        for (index, event) in events.iter().enumerate() {
            validate(event).map_err(|reason| AnalyticsError::InvalidEvent { index, reason })?;
        }

        Ok(self.events.create_many(project, events).await?)
    }

    pub async fn list_events(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        limit: i64,
        before: Option<EventId>,
    ) -> Result<Vec<Event>, AnalyticsError> {
        Ok(self
            .events
            .list(project, range, name, limit, before)
            .await?)
    }

    pub async fn count_events(
        &self,
        project: ProjectId,
        range: TimeRange,
        limit: i64,
    ) -> Result<Vec<EventCount>, AnalyticsError> {
        Ok(self.events.count_by_name(project, range, limit).await?)
    }

    pub async fn count_active_users(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
    ) -> Result<i64, AnalyticsError> {
        Ok(self.events.count_actors(project, range, name).await?)
    }

    pub async fn daily_active_users(
        &self,
        project: ProjectId,
        range: TimeRange,
        name: Option<&str>,
        timezone: Tz,
    ) -> Result<Vec<DailyActiveUsers>, AnalyticsError> {
        if range.duration() > Duration::days(MAX_DAILY_RANGE_DAYS) {
            return Err(AnalyticsError::RangeTooLong);
        }

        Ok(self
            .events
            .count_actors_daily(project, range, name, timezone)
            .await?)
    }
}

fn validate(event: &NewEvent) -> Result<(), String> {
    let key = event.idempotency_key.as_ref();
    let fields = [("name", &event.name), ("actor_id", &event.actor_id)];
    for (field, value) in fields
        .into_iter()
        .chain(key.map(|key| ("idempotency_key", key)))
    {
        if value.trim().is_empty() || value.chars().count() > MAX_TEXT_LEN {
            return Err(format!("{field} must be 1 to {MAX_TEXT_LEN} characters"));
        }
    }

    let size = serde_json::to_vec(&event.properties)
        .map_err(|e| e.to_string())?
        .len();
    if size > MAX_PROPERTIES_BYTES {
        return Err(format!(
            "properties must be at most {MAX_PROPERTIES_BYTES} bytes of JSON"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use identity::PgIdentityService;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;

    async fn create_project(pool: &PgPool, slug: &str) -> ProjectId {
        let (project, _) = PgIdentityService::postgres(pool.clone())
            .create_project(slug, slug)
            .await
            .unwrap();
        ProjectId(project.id)
    }

    fn at(hour: u32) -> DateTime<Utc> {
        format!("2026-12-01T{hour:02}:00:00Z").parse().unwrap()
    }

    fn range(start: u32, end: u32) -> TimeRange {
        TimeRange::new(at(start), at(end)).unwrap()
    }

    fn event(actor: &str, hour: u32) -> NewEvent {
        event_with(actor, hour, json!({}))
    }

    fn event_with(actor: &str, hour: u32, properties: Value) -> NewEvent {
        serde_json::from_value(json!({
            "name": "page_view",
            "actor_id": actor,
            "timestamp": at(hour),
            "properties": properties,
        }))
        .unwrap()
    }

    #[test]
    fn range_must_not_be_empty_or_reversed() {
        assert!(TimeRange::new(at(1), at(2)).is_some());
        assert!(TimeRange::new(at(1), at(1)).is_none());
        assert!(TimeRange::new(at(2), at(1)).is_none());
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn events_round_trip(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let properties = json!({"path": "/home", "nested": {"n": [1, 2.5, null]}});

        let recorded = analytics
            .record_events(
                project,
                &[event_with("a", 1, properties.clone()), event("b", 2)],
            )
            .await
            .unwrap();
        assert_eq!(recorded, 2);

        let events = analytics
            .list_events(project, range(0, 3), None, 10, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].actor_id, "b");
        assert_eq!(events[1].actor_id, "a");
        assert_eq!(events[1].name, "page_view");
        assert_eq!(events[1].timestamp, at(1));
        assert_eq!(Value::Object(events[1].properties.clone()), properties);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn range_includes_start_and_excludes_end(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let batch = [event("a", 1), event("b", 2), event("c", 3)];
        analytics.record_events(project, &batch).await.unwrap();

        let events = analytics
            .list_events(project, range(1, 3), None, 10, None)
            .await
            .unwrap();
        let actors: Vec<&str> = events.iter().map(|e| e.actor_id.as_str()).collect();
        assert_eq!(actors, ["b", "a"]);
        assert_eq!(
            analytics
                .count_active_users(project, range(1, 3), None)
                .await
                .unwrap(),
            2
        );
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn pages_cover_events_with_equal_timestamps(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let batch = vec![event("a", 1); 5];
        analytics.record_events(project, &batch).await.unwrap();

        let mut seen: Vec<Uuid> = vec![];
        loop {
            let before = seen.last().copied().map(EventId);
            let page = analytics
                .list_events(project, range(0, 2), None, 2, before)
                .await
                .unwrap();
            if page.is_empty() {
                break;
            }
            seen.extend(page.iter().map(|e| e.id));
        }

        assert_eq!(seen.len(), 5);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 5);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn active_users_are_distinct_and_scoped_to_project(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let analytics = Analytics::postgres(pool);
        let batch = [event("a", 1), event("a", 2), event("b", 2)];
        analytics.record_events(project, &batch).await.unwrap();
        analytics
            .record_events(other, &[event("c", 1)])
            .await
            .unwrap();

        let count = async |project, range| {
            analytics
                .count_active_users(project, range, None)
                .await
                .unwrap()
        };
        assert_eq!(count(project, range(0, 5)).await, 2);
        assert_eq!(count(other, range(0, 5)).await, 1);
        assert_eq!(count(project, range(5, 6)).await, 0);

        let events = analytics
            .list_events(other, range(0, 5), None, 10, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn daily_active_users_fill_empty_days(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let analytics = Analytics::postgres(pool);
        let time = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        let on = |actor: &str, timestamp: &str| NewEvent {
            timestamp: time(timestamp),
            ..event(actor, 0)
        };
        let batch = [
            on("early", "2026-12-01T05:00:00Z"),
            on("a", "2026-12-01T12:00:00Z"),
            on("a", "2026-12-01T23:59:59.999999Z"),
            on("b", "2026-12-01T20:00:00Z"),
            on("a", "2026-12-03T00:00:00Z"),
            // Dec 3 in UTC, though Dec 2 locally.
            on("c", "2026-12-02T22:00:00-05:00"),
            on("late", "2026-12-04T00:00:00Z"),
        ];
        analytics.record_events(project, &batch).await.unwrap();
        analytics
            .record_events(other, &[on("d", "2026-12-02T12:00:00Z")])
            .await
            .unwrap();

        let range = TimeRange::new(time("2026-12-01T06:00:00Z"), time("2026-12-04T00:00:00Z"));
        let days = analytics
            .daily_active_users(project, range.unwrap(), None, Tz::UTC)
            .await
            .unwrap();
        let days: Vec<(String, i64)> = days
            .iter()
            .map(|d| (d.date.to_string(), d.active_users))
            .collect();
        assert_eq!(
            days,
            [
                ("2026-12-01".to_string(), 2),
                ("2026-12-02".to_string(), 0),
                ("2026-12-03".to_string(), 2),
            ]
        );
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn daily_active_users_follow_timezone_across_dst(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let time = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        let on = |actor: &str, timestamp: &str| NewEvent {
            timestamp: time(timestamp),
            ..event(actor, 0)
        };
        // Clocks go back on 2026-11-01, making that day 25 hours long.
        let batch = [
            on("a", "2026-11-01T00:00:00-04:00"),
            on("b", "2026-11-01T23:30:00-05:00"),
            on("a", "2026-11-02T00:00:00-05:00"),
        ];
        analytics.record_events(project, &batch).await.unwrap();

        let range = TimeRange::new(
            time("2026-11-01T00:00:00-04:00"),
            time("2026-11-03T00:00:00-05:00"),
        );
        let days = analytics
            .daily_active_users(project, range.unwrap(), None, Tz::America__New_York)
            .await
            .unwrap();
        let days: Vec<(String, i64)> = days
            .iter()
            .map(|d| (d.date.to_string(), d.active_users))
            .collect();
        assert_eq!(
            days,
            [("2026-11-01".to_string(), 2), ("2026-11-02".to_string(), 1)]
        );
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn counts_events_by_name(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let analytics = Analytics::postgres(pool);
        let named = |name: &str, actor: &str, hour| NewEvent {
            name: name.to_string(),
            ..event(actor, hour)
        };
        let batch = [
            named("login", "a", 1),
            named("view", "a", 1),
            named("view", "a", 2),
            named("view", "b", 2),
            named("export", "a", 1),
            named("late", "a", 3),
        ];
        analytics.record_events(project, &batch).await.unwrap();
        analytics
            .record_events(other, &[named("view", "c", 1)])
            .await
            .unwrap();

        let count = |name: &str, count, unique_users| EventCount {
            name: name.to_string(),
            count,
            unique_users,
        };
        let counts = analytics.count_events(project, range(0, 3), 10).await;
        assert_eq!(
            counts.unwrap(),
            [
                count("view", 3, 2),
                count("export", 1, 1),
                count("login", 1, 1)
            ]
        );
        let top = analytics.count_events(project, range(0, 3), 1).await;
        assert_eq!(top.unwrap(), [count("view", 3, 2)]);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn queries_filter_by_name(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let login = NewEvent {
            name: "login".to_string(),
            ..event("a", 1)
        };
        let batch = [login, event("a", 1), event("b", 2)];
        analytics.record_events(project, &batch).await.unwrap();

        for (name, events, users) in [
            (None, 3, 2),
            (Some("page_view"), 2, 2),
            (Some("login"), 1, 1),
            (Some("missing"), 0, 0),
        ] {
            let range = range(0, 23);
            let listed = analytics.list_events(project, range, name, 10, None).await;
            assert_eq!(listed.unwrap().len(), events, "{name:?}");
            let total = analytics.count_active_users(project, range, name).await;
            assert_eq!(total.unwrap(), users, "{name:?}");
            let days = analytics
                .daily_active_users(project, range, name, Tz::UTC)
                .await
                .unwrap();
            assert_eq!(days.len(), 1);
            assert_eq!(days[0].active_users, users, "{name:?}");
        }
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn daily_range_is_limited(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);
        let days = |n| TimeRange::new(at(0), at(0) + Duration::days(n)).unwrap();

        let full = analytics
            .daily_active_users(project, days(MAX_DAILY_RANGE_DAYS), None, Tz::UTC)
            .await
            .unwrap();
        assert_eq!(full.len() as i64, MAX_DAILY_RANGE_DAYS);

        let err = analytics
            .daily_active_users(project, days(MAX_DAILY_RANGE_DAYS + 1), None, Tz::UTC)
            .await
            .unwrap_err();
        assert!(matches!(err, AnalyticsError::RangeTooLong));
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn invalid_event_rejects_the_whole_batch(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);

        let long = "x".repeat(MAX_TEXT_LEN + 1);
        let big = json!({"x": "x".repeat(MAX_PROPERTIES_BYTES)});
        for bad in [event(" ", 1), event(&long, 1), event_with("a", 1, big)] {
            let err = analytics
                .record_events(project, &[event("a", 1), bad])
                .await
                .unwrap_err();
            assert!(matches!(err, AnalyticsError::InvalidEvent { index: 1, .. }));
        }

        for bad in [event("a\0", 1), event_with("a", 1, json!({"x": "\0"}))] {
            let err = analytics
                .record_events(project, &[event("a", 1), bad])
                .await
                .unwrap_err();
            assert!(matches!(err, AnalyticsError::UnsupportedValue(_)), "{err}");
        }

        let count = analytics
            .count_active_users(project, range(0, 5), None)
            .await;
        assert_eq!(count.unwrap(), 0);
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn idempotency_keys_skip_recorded_events(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let other = create_project(&pool, "other").await;
        let analytics = Analytics::postgres(pool);
        let keyed = |actor: &str, key: &str| NewEvent {
            idempotency_key: Some(key.to_string()),
            ..event(actor, 1)
        };
        let record = async |project, events: &[NewEvent]| {
            analytics.record_events(project, events).await.unwrap()
        };

        let batch = [keyed("a", "k1"), keyed("b", "k2")];
        assert_eq!(record(project, &batch).await, 2);
        assert_eq!(record(project, &batch).await, 0);
        assert_eq!(
            record(project, &[keyed("changed", "k1"), keyed("c", "k3")]).await,
            1
        );
        assert_eq!(
            record(project, &[keyed("d", "k4"), keyed("d", "k4")]).await,
            1
        );
        assert_eq!(record(other, &batch).await, 2);
        assert_eq!(record(project, &[event("a", 1), event("a", 1)]).await, 2);

        let events = analytics
            .list_events(project, range(0, 2), None, 10, None)
            .await
            .unwrap();
        assert_eq!(events.len(), 6);
        assert!(events.iter().all(|e| e.actor_id != "changed"));

        let err = analytics
            .record_events(project, &[keyed("a", "")])
            .await
            .unwrap_err();
        assert!(matches!(err, AnalyticsError::InvalidEvent { index: 0, .. }));
    }

    #[sqlx::test(migrations = "../db/migrations")]
    async fn batch_size_is_limited(pool: PgPool) {
        let project = create_project(&pool, "demo").await;
        let analytics = Analytics::postgres(pool);

        for size in [0, MAX_BATCH + 1] {
            let err = analytics
                .record_events(project, &vec![event("a", 1); size])
                .await
                .unwrap_err();
            assert!(matches!(err, AnalyticsError::InvalidBatchSize));
        }
        let full = vec![event("a", 1); MAX_BATCH];
        assert_eq!(
            analytics.record_events(project, &full).await.unwrap(),
            MAX_BATCH as u64
        );
    }
}
