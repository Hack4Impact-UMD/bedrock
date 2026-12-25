mod analytics;
mod events;

pub use analytics::{Analytics, AnalyticsError};
pub use events::{DailyActiveUsers, Event, EventCount, EventId, NewEvent, TimeRange};

pub type PgAnalyticsService = Analytics<events::PostgresEventRepo>;
