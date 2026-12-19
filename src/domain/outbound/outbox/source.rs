#[derive(Copy, Clone, Debug)]
struct SourcePolicy {
    label: &'static str,
    caller_mask: u8,
}

const LOOPBACK: u8 = 1;
const CLI: u8 = 2;
const DASHBOARD: u8 = 4;

macro_rules! policy {
    ($label:literal, $mask:expr) => {
        SourcePolicy {
            label: $label,
            caller_mask: $mask,
        }
    };
}

const POLICIES: &[SourcePolicy] = &[
    policy!("kanban-rules", LOOPBACK),
    policy!("triage-rules", LOOPBACK),
    policy!("review-automation", LOOPBACK),
    policy!("auto-queue", LOOPBACK),
    policy!("pipeline", LOOPBACK),
    policy!("system", LOOPBACK),
    policy!("timeouts", LOOPBACK),
    policy!("lifecycle_notifier", LOOPBACK),
    policy!("routing_transition", LOOPBACK),
    policy!("routine-runtime", LOOPBACK),
    policy!("headless_turn", LOOPBACK),
    policy!("slo_alerter", LOOPBACK),
    policy!("auto-queue-monitor", LOOPBACK),
    policy!("inventory", LOOPBACK),
    policy!("github_sync", LOOPBACK),
    policy!("catch_up_too_old", LOOPBACK),
    policy!("boot_custody_notice", LOOPBACK),
    policy!("queue_overflow_notice", LOOPBACK),
    policy!("retained_input_notice", LOOPBACK),
    policy!("imessage_input_notice", LOOPBACK),
    policy!("outbox_delivery_alert", LOOPBACK),
    policy!("long_turn_watchdog", LOOPBACK),
    policy!("relay_signal_rollup", LOOPBACK),
    policy!("dispatch_watchdog", LOOPBACK),
    policy!("stall_watchdog", LOOPBACK),
    policy!("tui_o_alarm", LOOPBACK),
    policy!("adopt_fence_forward_notice", LOOPBACK),
    policy!("decision_followup", LOOPBACK),
    policy!("agentdesk-cli", CLI),
    policy!("operator", CLI),
    policy!("dashboard", DASHBOARD),
];

pub const RETIRED_SEND_SOURCES: &[&str] = &["merge-automation", "scheduled_message"];

pub(crate) fn is_allowed_static_source(source: &str, caller_mask: u8) -> bool {
    POLICIES
        .iter()
        .any(|policy| policy.label == source && policy.caller_mask & caller_mask != 0)
}

pub(crate) fn is_static_loopback_source(source: &str) -> bool {
    is_allowed_static_source(source, LOOPBACK)
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) fn static_source_count(caller_mask: u8) -> usize {
        super::POLICIES
            .iter()
            .filter(|policy| policy.caller_mask == caller_mask)
            .count()
    }
}
