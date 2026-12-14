use super::ManualOutboundDeliveryId;
use crate::services::discord::outbound::outbound_fingerprint;

const HEADLESS_TURN_SOURCE: &str = "headless_turn";
const BOOT_CUSTODY_SOURCE: &str = "boot_custody_notice";
const MESSAGE_OUTBOX_SEMANTIC_PREFIX: &str = "message_outbox:";
const MESSAGE_OUTBOX_SEMANTIC_SUFFIX: &str = ":deliver";
const HEADLESS_DISCORD_NONCE_FLAG: &str = "AGENTDESK_HEADLESS_DISCORD_NONCE";

pub(super) fn headless_delivery_nonce(
    enabled: bool,
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<String> {
    resolve_headless_delivery_nonce(enabled, source, delivery_id)
        .or_else(|| super::routine_incident_nonce::nonce(enabled, source, delivery_id))
        .or_else(|| boot_custody_nonce(enabled, source, delivery_id))
}

pub(super) fn boot_custody_nonce_enabled(trusted_outbox: bool, source: &str) -> bool {
    trusted_outbox && source == BOOT_CUSTODY_SOURCE
}

fn boot_custody_nonce(
    enabled: bool,
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<String> {
    if !boot_custody_nonce_enabled(enabled, source)
        || !delivery_id
            .correlation_id
            .starts_with("message_outbox:boot_custody_notice:boot_custody.notice:boot_custody/")
    {
        return None;
    }
    let row_id = durable_outbox_row_id(source, delivery_id)?;
    Some(outbound_fingerprint(&[
        "boot-custody-message-outbox-delivery",
        &row_id.to_string(),
    ]))
}

pub(super) fn headless_discord_nonce_enabled(authorized_outbox_path: bool) -> bool {
    resolve_rollout_enabled(
        authorized_outbox_path,
        crate::utils::env_flag(HEADLESS_DISCORD_NONCE_FLAG, false),
    )
}

fn resolve_rollout_enabled(authorized_outbox_path: bool, rollout_flag_enabled: bool) -> bool {
    authorized_outbox_path && rollout_flag_enabled
}

/// Resolves the nonce for the <=2,000-character manual/v3 inline send path.
/// Oversize attachment and chunk delivery return before this resolver and do
/// not currently receive a Discord nonce.
pub(super) fn resolve_headless_delivery_nonce(
    enabled: bool,
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<String> {
    enabled.then_some(())?;
    let row_id = durable_headless_outbox_row_id(source, delivery_id)?;
    Some(outbound_fingerprint(&[
        "headless-message-outbox-delivery",
        &row_id.to_string(),
    ]))
}

pub(super) fn image_delivery_nonce(
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<String> {
    let row_id = durable_headless_outbox_row_id(source, delivery_id)?;
    Some(outbound_fingerprint(&[
        "image-message-outbox-delivery",
        &row_id.to_string(),
    ]))
}

#[cfg(test)]
fn resolve_opt_in_flag(raw: Option<&str>) -> bool {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _restore = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock(
        HEADLESS_DISCORD_NONCE_FLAG,
    );
    match raw {
        Some(raw) => unsafe { std::env::set_var(HEADLESS_DISCORD_NONCE_FLAG, raw) },
        None => unsafe { std::env::remove_var(HEADLESS_DISCORD_NONCE_FLAG) },
    }
    headless_discord_nonce_enabled(true)
}

fn durable_headless_outbox_row_id(
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<i64> {
    if source != HEADLESS_TURN_SOURCE {
        return None;
    }
    durable_outbox_row_id(source, delivery_id)
}

pub(super) fn durable_outbox_row_id(
    source: &str,
    delivery_id: ManualOutboundDeliveryId<'_>,
) -> Option<i64> {
    // `PendingMessageOutboxRow::delivery_ids` owns both shapes. The caller
    // authority gate is resolved separately before this shape validation.
    if !delivery_id
        .correlation_id
        .starts_with(&format!("message_outbox:{source}:"))
    {
        return None;
    }
    let row_id = delivery_id
        .semantic_event_id
        .strip_prefix(MESSAGE_OUTBOX_SEMANTIC_PREFIX)?
        .strip_suffix(MESSAGE_OUTBOX_SEMANTIC_SUFFIX)?;
    if row_id.is_empty() || !row_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    row_id.parse::<i64>().ok().filter(|value| *value > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery_id(
        correlation_id: &'static str,
        semantic_event_id: &'static str,
    ) -> ManualOutboundDeliveryId<'static> {
        ManualOutboundDeliveryId {
            correlation_id,
            semantic_event_id,
        }
    }

    #[test]
    fn flag_is_compiled_default_off_and_only_explicitly_enabled() {
        assert!(!resolve_opt_in_flag(None));
        assert!(!resolve_opt_in_flag(Some("0")));
        assert!(!resolve_opt_in_flag(Some("false")));
        assert!(resolve_opt_in_flag(Some("1")));
        assert!(resolve_opt_in_flag(Some(" TRUE ")));
        assert!(!resolve_rollout_enabled(false, true));
        assert!(!resolve_rollout_enabled(true, false));
        assert!(resolve_rollout_enabled(true, true));
    }

    #[test]
    fn nonce_requires_flag_source_and_complete_durable_identity() {
        let complete = delivery_id(
            "message_outbox:headless_turn:terminal:session-a",
            "message_outbox:41:deliver",
        );
        assert!(resolve_headless_delivery_nonce(true, "headless_turn", complete).is_some());
        let other = delivery_id("message_outbox:system:other", "message_outbox:41:deliver");
        assert!(image_delivery_nonce("headless_turn", other).is_none());
        assert!(image_delivery_nonce("system", other).is_none());
        assert_eq!(
            resolve_headless_delivery_nonce(false, "headless_turn", complete),
            None
        );
        assert_eq!(
            resolve_headless_delivery_nonce(true, "lifecycle_notifier", complete),
            None
        );
        assert_eq!(
            resolve_headless_delivery_nonce(
                true,
                "headless_turn",
                delivery_id("manual:headless_turn", "message_outbox:41:deliver"),
            ),
            None
        );
    }
}
