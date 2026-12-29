use crate::logging::tests::capture_logs_with_default_filter;

#[test]
fn default_agentdesk_filter_keeps_observability_targets_and_drops_policy_target() {
    let logs = capture_logs_with_default_filter(|| {
        tracing::info!(
            target: crate::api_caller_observability::LOG_TARGET,
            "api caller production filter marker"
        );
        tracing::warn!(target: "maintenance", "maintenance failure marker");
        tracing::info!(target: "maintenance", "maintenance result marker");
        tracing::info!(
            target: "policy",
            "policy production filter marker"
        );
    });

    assert!(
        logs.contains("api caller production filter marker"),
        "logs={logs}"
    );
    assert!(
        logs.contains(crate::api_caller_observability::LOG_TARGET),
        "logs={logs}"
    );
    assert!(logs.contains("maintenance failure marker"), "logs={logs}");
    assert!(logs.contains("maintenance result marker"), "logs={logs}");
    assert!(
        !logs.contains("policy production filter marker"),
        "logs={logs}"
    );
    assert!(!logs.contains("policy"), "logs={logs}");
}

#[test]
fn default_filter_keeps_chat_info_and_warnings() {
    let logs = capture_logs_with_default_filter(|| {
        tracing::info!(target: "adk_chat::services::chat", "chat started");
        tracing::warn!(target: "adk_chat::services::chat", "chat warning");
    });
    assert!(logs.contains("chat started"), "logs={logs}");
    assert!(logs.contains("chat warning"), "logs={logs}");
}
