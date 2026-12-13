pub(in crate::services::discord) use super::footer_activity_test_support::{
    START, assert_terminal_subagent_count, rollover_splits,
};
use super::*;
use crate::config::ToolActivityDisplay;
use crate::services::discord::SharedData;
use std::sync::Arc;

pub(in crate::services::discord) fn six_tool_fixture(
    mode: ToolActivityDisplay,
    channel: ChannelId,
) -> Arc<SharedData> {
    footer_activity_test_support::six_tool_shared(
        mode,
        channel,
        crate::services::discord::make_shared_data_for_tests(),
    )
}

#[test]
fn completion_footer_task_marker_parity() {
    use completion_footer::SlotKey;
    use task_panel::TaskToolSlot;

    let long = "설".repeat(common::EVENT_LINE_MAX_CHARS * 2);
    for (status, summary, terminal) in [
        (Some("  oK  "), "build", Some("✓")),
        (Some("cancelled but DONE"), "build", Some("✓")),
        (Some("user-CaNcElLeD"), "build", Some("✗")),
        (Some("  "), "build", None),
        (None, "build", None),
        (Some("completed"), long.as_str(), Some("✓")),
    ] {
        for background in [false, true] {
            let mut snapshot = StatusPanelState::default();
            snapshot.tasks.push(TaskToolSlot {
                name: if background { "Bash" } else { "Task" }.into(),
                task_id: (!background).then(|| "task".into()),
                summary: Some(summary.into()),
                status: status.map(str::to_owned),
                tool_use_id: background.then(|| "tool".into()),
                background,
                ordinal: 0,
                created_at: panel_now(),
            });
            let footer = render_completion_footer(snapshot, &ProviderKind::Claude, "⠸", None);
            let line = footer.block.as_deref().unwrap().lines().last().unwrap();
            assert!(
                line.ends_with(terminal.unwrap_or("⠸")),
                "{status:?} background={background}: {line}"
            );
            assert_eq!(line.matches(['✓', '✗', '⠸']).count(), 1, "{line}");
            assert!(line.chars().count() <= common::EVENT_LINE_MAX_CHARS);
            assert_eq!(footer.has_unfinished_entries, terminal.is_none());
            let key = if background {
                SlotKey::ToolUseId("tool".into())
            } else {
                SlotKey::TaskId("task".into())
            };
            assert_eq!(
                footer.delivered_terminal_ids,
                terminal.map(|_| TerminalSlotId::Task(key)).as_slice()
            );
        }
    }
}
