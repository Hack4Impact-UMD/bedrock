drop index courier.emails_provider_message_id_idx;

-- Postgres can't drop an enum value, so rebuild the type without them.
update courier.emails set status = 'sent' where status in ('bounce', 'complain');
alter type courier.email_status rename to email_status_old;
create type courier.email_status as enum ('sent', 'failed', 'unknown');
alter table courier.emails
    alter column status type courier.email_status using status::text::courier.email_status;
drop type courier.email_status_old;
