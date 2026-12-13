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

#[test]
fn subagent_clock_expires_only_the_unfinished_background_slot_at_the_ttl() {
    use status_panel::{force_abort_stuck_subagent_slots, panel_time};
    use std::time::{Duration, Instant};
    use task_panel::STUCK_BACKGROUND_TASK_TTL as TTL;

    let source: String = include_str!("status_panel.rs").split_whitespace().collect();
    let clock = source
        .split_once("fnpanel_now(")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0;
    assert!(!clock.contains("#[cfg(not("));

    let initial = test_clock::offset();
    let outer = test_clock::Guard::new();
    let mut state = StatusPanelState::default();
    test_clock::aged_stamp(&mut state, TTL);
    {
        let _inner = test_clock::Guard::new();
        assert_eq!(test_clock::offset(), Duration::ZERO);
        test_clock::aged_stamp(&mut state, Duration::from_secs(3));
    }
    assert_eq!(test_clock::offset(), TTL);
    let base = Instant::now();
    assert_eq!(panel_time(base, Duration::ZERO), base);
    for (id, background) in [("open", true), ("done", true), ("foreground", false)] {
        state.apply(StatusEvent::SubagentStart {
            subagent_type: None,
            desc: None,
            agent_id: None,
            tool_use_id: Some(id.into()),
            background,
        });
    }
    for slot in &mut state.subagents {
        slot.started_at = base;
    }
    state.subagents[1].finished = Some(true);
    let edge = panel_time(base, test_clock::offset());
    let before = panel_time(base, TTL - Duration::from_nanos(1));
    assert_eq!(
        force_abort_stuck_subagent_slots(&mut state.subagents, before),
        0
    );
    assert_eq!(
        force_abort_stuck_subagent_slots(&mut state.subagents, edge),
        1
    );
    assert_eq!(
        force_abort_stuck_subagent_slots(&mut state.subagents, edge),
        0
    );
    assert_eq!(state.subagents[0].finished, Some(false));
    assert_eq!(state.subagents[1].finished, Some(true));
    assert_eq!(state.subagents[2].finished, None);
    drop(outer);
    assert_eq!(test_clock::offset(), initial);
}
