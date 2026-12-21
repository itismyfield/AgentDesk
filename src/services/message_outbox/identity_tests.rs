use super::{
    dedupe_key_for_message, delivery_bot_for_target_session, is_actionable_ops_alert,
    is_non_turn_operational_alert, normalized_session_key,
};

#[test]
fn actionable_ops_alert_registry_is_exact_and_excludes_recovery_noise() {
    for (source, reason) in [
        ("outbox_delivery_alert", "outbox_delivery_failed"),
        ("github_sync", "github_sync.terminal_open_issue"),
        ("long_turn_watchdog", "long_turn_cluster"),
        ("relay_signal_rollup", "relay_signal.threshold"),
        ("slo_alerter", "slo_threshold_breach"),
        ("dispatch_watchdog", "dispatch_stuck"),
        ("routine-runtime", "routine_paused_stale"),
        ("routine-runtime", "routine_consecutive_failures"),
        ("auto-queue", "auto_queue.entry_dispatch_failed"),
        ("auto-queue-monitor", "auto_queue.monitor_stuck"),
        ("auto-queue-monitor", "auto_queue.monitor_anomaly"),
    ] {
        assert!(
            is_actionable_ops_alert(source, Some(reason)),
            "missing actionable alert registration for {source}/{reason}"
        );
    }

    for (source, reason) in [
        ("auto-queue-monitor", "auto_queue.monitor_review_long"),
        ("auto-queue-monitor", "auto_queue.monitor_recovery"),
        ("routine-runtime", "routine_recovery_resumed"),
        ("lifecycle_notifier", "runtime_started"),
        ("catch_up", "catch_up.too_old"),
    ] {
        assert!(
            !is_actionable_ops_alert(source, Some(reason)),
            "informational notice must stay notify-only: {source}/{reason}"
        );
    }
    assert!(!is_actionable_ops_alert("github_sync", None));
    assert!(!is_actionable_ops_alert(
        "wrong-source",
        Some("dispatch_stuck")
    ));
}

#[test]
fn operational_alert_registry_includes_notify_only_alerts() {
    for (source, reason) in [
        ("auto-queue-monitor", "auto_queue.monitor_review_long"),
        ("stall_watchdog", "stall_watchdog_suspected_stall"),
        ("queue_overflow_notice", "queue_overflow.evict"),
        (
            "stall_watchdog",
            "relay_reattach_circuit_open:discord:channel-42",
        ),
        ("auto-queue-monitor", "auto_queue.monitor_recovery"),
    ] {
        assert!(
            is_non_turn_operational_alert(source, Some(reason)),
            "missing non-turn provenance registration for {source}/{reason}"
        );
    }
    assert!(!is_non_turn_operational_alert(
        "lifecycle_notifier",
        Some("runtime_started")
    ));
}

#[test]
fn reason_code_dedupe_key_ignores_content() {
    let first = dedupe_key_for_message(
        "channel:123",
        "first rendered lifecycle text",
        Some("relay_terminal_ack_timeout"),
        Some("session-abc"),
    );
    let second = dedupe_key_for_message(
        "channel:123",
        "second rendered lifecycle text",
        Some("relay_terminal_ack_timeout"),
        Some("session-abc"),
    );

    assert_eq!(first, second);
}

#[test]
fn content_dedupe_key_keeps_content_identity_without_reason_code() {
    let first = dedupe_key_for_message("channel:123", "first", None, Some("session-abc"));
    let second = dedupe_key_for_message("channel:123", "second", None, Some("session-abc"));

    assert_ne!(first, second);
}

#[test]
fn dm_session_routes_outbox_delivery_through_provider_bot() {
    let bot = delivery_bot_for_target_session(
        "channel:900000000084780100",
        "announce",
        Some("claude/tok/mac-mini:AgentDesk-claude-dm-343742347"),
    );

    assert_eq!(bot.as_ref(), "claude");
    let notify_bot = delivery_bot_for_target_session(
        "channel:900000000084780100",
        "notify",
        Some("claude/tok/mac-mini:AgentDesk-claude-dm-343742347"),
    );
    assert_eq!(notify_bot.as_ref(), "claude");
    let raw_tmux_bot = delivery_bot_for_target_session(
        "channel:900000000084780100",
        "announce",
        Some("AgentDesk-claude-dm-343742347"),
    );
    assert_eq!(raw_tmux_bot.as_ref(), "claude");
    for (key, expected) in [
        ("codex/tok/host:dm-100000000000000081", "codex"),
        (
            "codex/tok/host:AgentDesk-claude-dm-100000000000000081",
            "announce",
        ),
        ("host:dm-100000000000000081", "announce"),
    ] {
        assert_eq!(
            delivery_bot_for_target_session("channel:900000000084780100", "announce", Some(key)),
            expected
        );
    }
}

#[test]
fn guild_session_keeps_configured_announce_bot() {
    let bot = delivery_bot_for_target_session(
        "channel:900000000084780200",
        "announce",
        Some("claude/tok/mac-mini:AgentDesk-claude-adk-cc"),
    );

    assert_eq!(bot.as_ref(), "announce");
}

#[test]
fn notify_guild_delivery_keeps_info_only_bot() {
    let bot = delivery_bot_for_target_session(
        "channel:900000000084780200",
        "notify",
        Some("codex/tok/mac-mini:AgentDesk-codex-adk-cc"),
    );

    assert_eq!(bot.as_ref(), "notify");
}

#[test]
fn missing_empty_and_padded_session_keep_the_legacy_fallback() {
    for (raw, expected) in [
        (None, "channel:123"),
        (Some(""), "channel:123"),
        (Some("   "), "channel:123"),
        (Some(" route "), "route"),
    ] {
        assert_eq!(
            normalized_session_key(" channel:123 ", raw).as_deref(),
            Some(expected)
        );
    }
    assert_eq!(normalized_session_key("  ", None), None);
}

#[test]
fn dedupe_wire_keys_keep_the_legacy_v1_bytes() {
    assert_eq!(
        dedupe_key_for_message(" channel:123 ", "body", None, Some(" session-abc ")).as_deref(),
        Some("message_outbox:v1:a3dd137aeed6c9e9aa81a0943e4b57cfd54e6f77d85de2a23494a826a998ef0d")
    );
    assert_eq!(
        dedupe_key_for_message(
            "channel:123",
            "ignored body",
            Some(" lifecycle.done "),
            Some("session-abc")
        )
        .as_deref(),
        Some("message_outbox:v1:0eccb846df8d5f39cba65cd21b7a642a390d38d46a848015fb96d9feff54e917")
    );
}
