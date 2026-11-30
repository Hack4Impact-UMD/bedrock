use courier::Feedback;
use serde::Deserialize;

// https://docs.aws.amazon.com/ses/latest/dg/event-publishing-retrieving-sns-examples.html#event-publishing-retrieving-sns-bounce
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SesEvent {
    #[serde(alias = "notificationType")]
    event_type: String,
    mail: Mail,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mail {
    message_id: String,
}

pub fn parse_ses_event(message: &str) -> Option<(String, Feedback)> {
    let event: SesEvent = serde_json::from_str(message).ok()?;
    let feedback = match event.event_type.as_str() {
        "Bounce" => Feedback::Bounce,
        "Complaint" => Feedback::Complaint,
        _ => return None,
    };
    Some((event.mail.message_id, feedback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bounce() {
        let msg = r#"{
            "eventType": "Bounce",
            "bounce": {"bounceType": "Permanent", "bounceSubType": "General",
                       "bouncedRecipients": [{"emailAddress": "bounce@simulator.amazonses.com"}]},
            "mail": {"messageId": "0100-abc", "source": "a@example.com"}
        }"#;
        assert_eq!(
            parse_ses_event(msg),
            Some(("0100-abc".to_string(), Feedback::Bounce))
        );
    }

    #[test]
    fn parses_complaint() {
        let msg = r#"{
            "eventType": "Complaint",
            "complaint": {"complainedRecipients": [{"emailAddress": "complaint@simulator.amazonses.com"}]},
            "mail": {"messageId": "0100-def"}
        }"#;
        assert_eq!(
            parse_ses_event(msg),
            Some(("0100-def".to_string(), Feedback::Complaint))
        );
    }

    #[test]
    fn parses_identity_notification_format() {
        let msg = r#"{"notificationType": "Bounce", "mail": {"messageId": "0100-ghi"}}"#;
        assert_eq!(
            parse_ses_event(msg),
            Some(("0100-ghi".to_string(), Feedback::Bounce))
        );
    }

    #[test]
    fn ignores_other_events_and_garbage() {
        let delivery = r#"{"eventType": "Delivery", "mail": {"messageId": "0100-jkl"}}"#;
        assert_eq!(parse_ses_event(delivery), None);
        assert_eq!(parse_ses_event("not json"), None);
    }
}
