create schema analytics;

create table analytics.events (
    id              uuid primary key default gen_random_uuid(),
    project_id      uuid not null references identity.projects (id) on delete cascade,
    name            text not null,
    actor_id        text not null,
    -- When the event happened according to the client. created_at is when it was reported.
    timestamp       timestamptz not null,
    properties      jsonb not null default '{}',
    created_at      timestamptz not null default now(),
    idempotency_key text
);

create index events_project_id_timestamp_idx on analytics.events (project_id, timestamp desc, id desc);
create unique index events_project_id_idempotency_key_idx on analytics.events (project_id, idempotency_key)
    where idempotency_key is not null;
