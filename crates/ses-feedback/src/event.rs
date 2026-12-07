use std::collections::HashMap;

use courier::{EMAIL_ID_TAG, EmailId, Feedback};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SesEvent {
    event_type: String,
    mail: Mail,
    bounce: Option<Bounce>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bounce {
    bounce_type: String,
}

#[derive(Deserialize)]
struct Mail {
    #[serde(default)]
    tags: HashMap<String, Vec<String>>,
}

pub fn parse_ses_event(message: &str) -> Option<(EmailId, Feedback)> {
    let event: SesEvent = serde_json::from_str(message).ok()?;
    let feedback = match event.event_type.as_str() {
        // Transient and undetermined bounces don't hurt sender reputation, so they aren't recorded.
        "Bounce" if event.bounce?.bounce_type == "Permanent" => Feedback::Bounce,
        "Complaint" => Feedback::Complaint,
        _ => return None,
    };
    let id = event
        .mail
        .tags
        .get(EMAIL_ID_TAG)?
        .first()?
        .parse::<Uuid>()
        .ok()?;
    Some((EmailId(id), feedback))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b9a8f4e-3c1d-4a7e-9f2b-6d5c4b3a2918";

    fn id() -> EmailId {
        EmailId(ID.parse().unwrap())
    }

    #[test]
    fn parses_bounce() {
        let msg = format!(
            r#"{{
            "eventType": "Bounce",
            "bounce": {{"bounceType": "Permanent", "bounceSubType": "General",
                       "bouncedRecipients": [{{"emailAddress": "bounce@simulator.amazonses.com"}}]}},
            "mail": {{"messageId": "0100-abc", "tags": {{"email_id": ["{ID}"], "ses:configuration-set": ["bedrock"]}}}}
        }}"#
        );
        assert_eq!(parse_ses_event(&msg), Some((id(), Feedback::Bounce)));
    }

    #[test]
    fn ignores_transient_and_undetermined_bounces() {
        for bounce_type in ["Transient", "Undetermined"] {
            let msg = format!(
                r#"{{"eventType": "Bounce", "bounce": {{"bounceType": "{bounce_type}"}},
                    "mail": {{"tags": {{"email_id": ["{ID}"]}}}}}}"#
            );
            assert_eq!(parse_ses_event(&msg), None);
        }
    }

    #[test]
    fn parses_complaint() {
        let msg = format!(
            r#"{{"eventType": "Complaint", "mail": {{"messageId": "0100-def", "tags": {{"email_id": ["{ID}"]}}}}}}"#
        );
        assert_eq!(parse_ses_event(&msg), Some((id(), Feedback::Complaint)));
    }

    #[test]
    fn ignores_other_events_and_untagged_or_garbage_messages() {
        let delivery =
            format!(r#"{{"eventType": "Delivery", "mail": {{"tags": {{"email_id": ["{ID}"]}}}}}}"#);
        assert_eq!(parse_ses_event(&delivery), None);
        let untagged = r#"{"eventType": "Bounce", "mail": {"messageId": "0100-ghi"}}"#;
        assert_eq!(parse_ses_event(untagged), None);
        let bad_id = r#"{"eventType": "Bounce", "mail": {"tags": {"email_id": ["nope"]}}}"#;
        assert_eq!(parse_ses_event(bad_id), None);
        assert_eq!(parse_ses_event("not json"), None);
    }
}
