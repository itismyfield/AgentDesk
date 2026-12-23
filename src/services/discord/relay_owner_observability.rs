use serde_json::{Value, json};

pub(in crate::services::discord) fn turn_identity_string(
    channel_id: u64,
    user_msg_id: u64,
) -> String {
    format!("discord:{channel_id}:{user_msg_id}")
}

pub(in crate::services::discord) fn finalizer_ledger_owner_extra(
    ledger_relay_owner: &str,
    terminal_event: &str,
    clear_inflight: bool,
) -> Value {
    json!({
        "ledger_relay_owner": ledger_relay_owner,
        "terminal_event": terminal_event,
        "clear_inflight": clear_inflight,
    })
}

pub(in crate::services::discord) fn emit_finalizer_ledger_owner(
    provider: &str,
    channel_id: u64,
    user_msg_id: u64,
    ledger_relay_owner: &str,
    terminal_event: &str,
    clear_inflight: bool,
) {
    let turn_id = (user_msg_id != 0).then(|| turn_identity_string(channel_id, user_msg_id));
    crate::services::observability::emit_inflight_lifecycle_event(
        provider,
        channel_id,
        None,
        None,
        turn_id.as_deref(),
        "finalizer_ledger_owner",
        finalizer_ledger_owner_extra(ledger_relay_owner, terminal_event, clear_inflight),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_identity_string_format() {
        assert_eq!(turn_identity_string(123, 456), "discord:123:456");
        // id-0 (external/injected/TUI-direct) turns keep a stable, JOINable key.
        assert_eq!(turn_identity_string(123, 0), "discord:123:0");
    }

    #[test]
    fn finalizer_ledger_owner_extra_fields() {
        let extra = finalizer_ledger_owner_extra("bridge", "Terminal", false);
        assert_eq!(extra["ledger_relay_owner"], "bridge");
        assert_eq!(extra["terminal_event"], "Terminal");
        assert_eq!(extra["clear_inflight"], false);
    }
}
