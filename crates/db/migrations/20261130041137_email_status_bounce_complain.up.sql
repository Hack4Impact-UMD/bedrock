alter type courier.email_status add value 'bounce';
alter type courier.email_status add value 'complain';

-- SES feedback identifies emails only by their SES message id.
create index emails_provider_message_id_idx on courier.emails (provider_message_id)
    where provider_message_id is not null;
