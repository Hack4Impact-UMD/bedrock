create table identity.users (
    id                     uuid primary key default gen_random_uuid(),
    -- Logins can be renamed and reused, so the numeric ID is the identity.
    github_id              bigint not null unique,
    login                  text not null,
    is_org_admin           boolean not null,
    membership_verified_at timestamptz not null default now(),
    created_at             timestamptz not null default now()
);

-- Columns are dictated by tower-sessions-sqlx-store.
create table identity.sessions (
    id          text primary key,
    data        bytea not null,
    expiry_date timestamptz not null
);

create index sessions_expiry_date_idx on identity.sessions (expiry_date);
