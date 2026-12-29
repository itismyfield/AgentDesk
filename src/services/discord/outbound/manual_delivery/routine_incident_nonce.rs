use super::ManualOutboundDeliveryId;
use crate::services::discord::outbound::outbound_fingerprint;

const SOURCE: &str = "routine-runtime";
const FENCED_CORRELATIONS: [(&str, &str); 2] = [
    (
        "message_outbox:routine-runtime:routine_failure_incident:",
        "routine-incident-message-outbox-delivery",
    ),
    (
        "message_outbox:routine-runtime:routine_input:",
        "routine-input-message-outbox-delivery",
    ),
];

pub(super) fn enabled(authorized_outbox_path: bool, source: &str) -> bool {
    authorized_outbox_path && source == SOURCE
}

pub(super) fn nonce(
    enabled: bool,
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<String> {
    if !enabled || source != SOURCE {
        return None;
    }
    let (_, scope) = FENCED_CORRELATIONS
        .iter()
        .find(|(prefix, _)| delivery_id.correlation_id.starts_with(*prefix))?;
    let row_id = delivery_id
        .semantic_event_id
        .strip_prefix("message_outbox:")?
        .strip_suffix(":deliver")?;
    if !row_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let row_id = row_id.parse::<i64>().ok().filter(|value| *value > 0)?;
    Some(outbound_fingerprint(&[*scope, &row_id.to_string()]))
}

#[cfg(test)]
mod tests {
    use super::{ManualOutboundDeliveryId, enabled, nonce};

    fn id<'a>(correlation_id: &'a str, semantic_event_id: &'a str) -> ManualOutboundDeliveryId<'a> {
        ManualOutboundDeliveryId {
            correlation_id,
            semantic_event_id,
        }
    }

    #[test]
    fn incident_nonce_is_stable_per_row_and_refused_off_the_trusted_incident_path() {
        let incident = "message_outbox:routine-runtime:routine_failure_incident:routine:r1:failure_incident:run-1";
        let first = nonce(
            true,
            "routine-runtime",
            id(incident, "message_outbox:41:deliver"),
        );
        assert!(first.is_some());
        assert_eq!(
            first,
            nonce(
                true,
                "routine-runtime",
                id(incident, "message_outbox:041:deliver")
            )
        );
        assert_ne!(
            first,
            nonce(
                true,
                "routine-runtime",
                id(incident, "message_outbox:42:deliver")
            )
        );
        let notice = "message_outbox:routine-runtime:routine_headless_failure:routine:r1:x";
        assert_eq!(
            nonce(
                true,
                "routine-runtime",
                id(notice, "message_outbox:41:deliver")
            ),
            None
        );
        assert_eq!(
            nonce(
                false,
                "routine-runtime",
                id(incident, "message_outbox:41:deliver")
            ),
            None
        );
        assert_eq!(
            nonce(
                true,
                "headless_turn",
                id(incident, "message_outbox:41:deliver")
            ),
            None
        );
        let input = "message_outbox:routine-runtime:routine_input:routine:r1:run:run-1";
        let fresh = nonce(
            true,
            "routine-runtime",
            id(input, "message_outbox:41:deliver"),
        );
        assert!(fresh.is_some());
        assert_ne!(fresh, first);
        assert_eq!(
            fresh,
            nonce(
                true,
                "routine-runtime",
                id(input, "message_outbox:041:deliver")
            )
        );
        assert_eq!(
            nonce(
                false,
                "routine-runtime",
                id(input, "message_outbox:41:deliver")
            ),
            None
        );
        assert!(enabled(true, "routine-runtime"));
        assert!(!enabled(false, "routine-runtime"));
        assert!(!enabled(true, "headless_turn"));
    }
}
