const LOOPBACK: u8 = 1;
const CLI: u8 = 2;
const DASHBOARD: u8 = 4;

const POLICIES: &[(&str, u8)] = &[
    ("kanban-rules", LOOPBACK),
    ("triage-rules", LOOPBACK),
    ("review-automation", LOOPBACK),
    ("auto-queue", LOOPBACK),
    ("pipeline", LOOPBACK),
    ("system", LOOPBACK),
    ("timeouts", LOOPBACK),
    ("lifecycle_notifier", LOOPBACK),
    ("routing_transition", LOOPBACK),
    ("routine-runtime", LOOPBACK),
    ("slo_alerter", LOOPBACK),
    ("auto-queue-monitor", LOOPBACK),
    ("inventory", LOOPBACK),
    ("github_sync", LOOPBACK),
    ("catch_up_too_old", LOOPBACK),
    ("queue_overflow_notice", LOOPBACK),
    ("retained_input_notice", LOOPBACK),
    ("imessage_input_notice", LOOPBACK),
    ("outbox_delivery_alert", LOOPBACK),
    ("long_turn_watchdog", LOOPBACK),
    ("relay_signal_rollup", LOOPBACK),
    ("dispatch_watchdog", LOOPBACK),
    ("tui_o_alarm", LOOPBACK),
    ("adopt_fence_forward_notice", LOOPBACK),
    ("decision_followup", LOOPBACK),
    ("agentdesk-cli", CLI),
    ("operator", CLI),
    ("dashboard", DASHBOARD),
];

pub const RETIRED_SEND_SOURCES: &[&str] = &[
    "merge-automation",
    "scheduled_message",
    "headless_turn",
    "turn_bridge_tmux_handoff",
];

pub(crate) fn is_allowed_static_source(source: &str, caller_mask: u8) -> bool {
    POLICIES
        .iter()
        .any(|&(label, mask)| label == source && mask & caller_mask != 0)
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) fn static_source_count(caller_mask: u8) -> usize {
        super::POLICIES
            .iter()
            .filter(|&&(_, mask)| mask == caller_mask)
            .count()
    }
}
