//! Shared actual renderer fixtures for panel, footer, watcher, and drain contracts.
use super::*;

#[cfg(test)]
pub(in crate::services::discord) fn multiline_panels_for_probe_tests() -> Vec<String> {
    let mut panels = Vec::new();
    for separator in ["\n", "\r\n"] {
        for status in [
            DerivedStatus::SubagentRunning {
                desc: format!("first{separator}second"),
            },
            DerivedStatus::WorkflowRunning {
                label: format!("first{separator}second"),
            },
        ] {
            let mut snapshot = StatusPanelState::default();
            snapshot.status = status;
            let panel = render_status_panel(snapshot, &ProviderKind::Claude, "time".into(), None);
            panels.push(panel);
        }
    }
    assert_eq!(panels.len(), 4);
    panels
}
