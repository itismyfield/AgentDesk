//! #3983: status-panel activity + time-line rendering for the Discord footer.
//!
//! Offloaded from the at-cap `status_panel.rs` (mirrors the #3811 `turn_anchor.rs`
//! split): `status_panel.rs` keeps only the panel-assembly call site, while the
//! derived-status activity label and the store-facing time-line builder live here
//! with their tests.
//!
//! Class and summary headers share one renderer across panels and footers.
//! Stable event stamps keep heartbeat text identical; Discord refreshes relative ages.

use poise::serenity_prelude::ChannelId;

use super::common::{escape_status_panel_markdown, tool_prefix, truncate_chars};
use super::status_panel::{CompletedKind, DerivedStatus, LastToolCall};

pub(super) fn render_panel_activity_line(
    snapshot: &super::status_panel::StatusPanelState,
    provider: &crate::services::provider::ProviderKind,
) -> String {
    // Eligibility follows the snapshot, before Codex's display-only projection:
    // a completed turn can retain a stale Task and display a Running header.
    let mark_placeholder = !snapshot.status.is_terminal();
    let codex_subagent_projection =
        matches!(provider, crate::services::provider::ProviderKind::Codex)
            && matches!(snapshot.status, DerivedStatus::SubagentRunning { .. });
    let codex_task_projection = matches!(provider, crate::services::provider::ProviderKind::Codex)
        && snapshot
            .last_tool
            .as_ref()
            .is_some_and(|tool| super::status_events::is_task_tool(&tool.name));
    let header_status = if codex_subagent_projection || codex_task_projection {
        DerivedStatus::Running
    } else {
        snapshot.status.clone()
    };
    // #4601: the header opens with the derived-status ACTIVITY label, followed by
    // the request anchor when present, then the start/update TIME fields. Keep the
    // entire header in one section so each field occupies the immediately following
    // physical line and section-wise truncation preserves the header atomically.
    // #4367: Codex subagent evidence stays hidden after launch acknowledgement,
    // terminal completion, and later turns. Status alone cannot provide the gate
    // because `last_tool` persists for the provider session.
    let visible_last_tool = (!codex_task_projection)
        .then_some(snapshot.last_tool.as_ref())
        .flatten();
    let mut activity_line = render_activity_line_with_last_tool(&header_status, visible_last_tool);
    if snapshot.tool_activity_display == crate::config::ToolActivityDisplay::Summary
        && !snapshot.status.is_terminal()
        && !snapshot.tool_activity.is_empty()
    {
        let tools = snapshot.tool_activity.render(6);
        activity_line = if matches!(
            header_status,
            DerivedStatus::Running | DerivedStatus::ToolRunning { .. }
        ) {
            tools
        } else {
            let label = crate::domain::tool_summary::safe_section(&activity_line)
                .unwrap_or_else(|| "🔧 도구 활동".to_string());
            format!("{label}\n{tools}")
        };
    }
    if mark_placeholder {
        // Insert before LF/CRLF so footer composition can remove this header suffix.
        let first_line_end = activity_line.lines().next().unwrap_or("").len();
        activity_line.insert_str(
            first_line_end,
            super::super::formatting::PLACEHOLDER_PROBE_MARKER,
        );
    }
    activity_line
}

impl super::PlaceholderLiveEvents {
    /// #3983: builds the panel's time line from the channel's STABLE last-activity
    /// unix stamp (set once when the content arrived, never recomputed at render
    /// time), falling back to the turn's `started_at_unix` when no live content has
    /// arrived yet. The store hook lives here (not in the at-cap `mod.rs` /
    /// `status_panel.rs`), mirroring the #3811 `turn_anchor.rs` split.
    pub(super) fn panel_time_line(&self, channel_id: ChannelId, started_at_unix: i64) -> String {
        let last_activity_unix = self
            .last_recent_event_unix
            .get(&channel_id)
            .map(|stamp| *stamp.value());
        render_time_line(last_activity_unix, started_at_unix)
    }
}

/// #4572: renders a stable Unix stamp as a fixed KST time for the footer.
fn render_kst_time(unix: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0)
        .expect("status-panel timestamps must be valid Unix seconds")
        .with_timezone(&chrono_tz::Asia::Seoul)
        .format("%m-%d %H:%M:%S")
        .to_string()
}

/// #4572/#4601: renders the footer's fixed KST and relative time fields on
/// separate lines, with turn start before last update. `last_activity_unix` is
/// the store's STABLE per-channel last-live-content arrival stamp; it falls back
/// to the turn start when no live content has arrived yet. The injected stamps
/// keep the text identical across heartbeat ticks (never re-edited) while
/// Discord can still show the localized relative age.
pub(super) fn render_time_line(last_activity_unix: Option<i64>, started_at_unix: i64) -> String {
    let last = last_activity_unix.unwrap_or(started_at_unix);
    format!(
        "턴 시작 : {} (<t:{started_at_unix}:R>)\n마지막 업데이트 : {} (<t:{last}:R>)",
        render_kst_time(started_at_unix),
        render_kst_time(last),
    )
}

/// #3983/#4892: the panel's first (activity) line. Generic running/tool states
/// render the latest observed tool instead of duplicating the answer message's
/// spinner/progress state. Wait states retain their specific labels because the
/// spinner does not communicate monitor, wakeup, subagent, or workflow details.
/// Completed turns retain the pre-#4892 labels.
#[cfg(test)]
pub(super) fn render_activity_line(status: &DerivedStatus) -> String {
    render_activity_line_with_last_tool(status, None)
}

pub(super) fn render_activity_line_with_last_tool(
    status: &DerivedStatus,
    last_tool: Option<&LastToolCall>,
) -> String {
    match status {
        DerivedStatus::Completed {
            kind: CompletedKind::Background,
        } => "✅ 백그라운드 완료".to_string(),
        DerivedStatus::Completed {
            kind: CompletedKind::Foreground,
        } => "✅ 완료".to_string(),
        DerivedStatus::Running => render_last_tool(last_tool),
        DerivedStatus::MonitorWait => "💤 monitor 대기".to_string(),
        DerivedStatus::ScheduleWakeup(Some(eta_secs)) => {
            format!("⏰ scheduled wakeup ({eta_secs}s 후)")
        }
        DerivedStatus::ScheduleWakeup(None) => "⏰ scheduled wakeup".to_string(),
        DerivedStatus::ToolRunning { name, summary: _ } => render_tool_activity(name),
        DerivedStatus::SubagentRunning { desc } => {
            let desc = escape_status_panel_markdown(desc);
            format!("🧵 subagent 실행 중 ({})", truncate_chars(&desc, 120))
        }
        DerivedStatus::WorkflowRunning { label } => {
            let label = escape_status_panel_markdown(label);
            format!("🧬 workflow 실행 중 ({})", truncate_chars(&label, 120))
        }
    }
}

fn render_last_tool(last_tool: Option<&LastToolCall>) -> String {
    last_tool.map_or_else(
        || "🔧 마지막 도구 (아직 없음)".to_string(),
        |tool| render_tool_activity(&tool.name),
    )
}

/// #4892: tool inputs and names are untrusted and may contain credentials,
/// tenant identifiers, signed URLs, private paths, or arbitrary payloads. The
/// classifier returns only static labels, so no caller-controlled bytes reach
/// this channel-visible surface.
fn render_tool_activity(name: &str) -> String {
    format!("🔧 마지막 도구 ({})", tool_prefix(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_raw_tool_input_hidden(name: &str, raw: &str) {
        let last_tool = LastToolCall {
            name: name.to_string(),
            summary: Some(raw.to_string()),
        };
        let rendered =
            render_activity_line_with_last_tool(&DerivedStatus::Running, Some(&last_tool));

        assert!(
            !rendered.contains(raw),
            "raw tool input must not reach the status panel: {rendered}"
        );
        assert!(
            !rendered.contains("Hunter2")
                && !rendered.contains("hvs.CAES")
                && !rendered.contains("secret/prod/db"),
            "sensitive tool detail must not reach the status panel: {rendered}"
        );
    }

    #[test]
    fn last_tool_hides_bash_database_url() {
        assert_raw_tool_input_hidden(
            "Bash",
            "psql postgresql://svc:Hunter2@db.prod:5432/main -c SELECT",
        );
    }

    #[test]
    fn unknown_tool_names_fail_closed_without_namespace_disclosure() {
        let rendered = render_activity_line_with_last_tool(
            &DerivedStatus::ToolRunning {
                name: "internal_prod_deploy_secret".to_string(),
                summary: None,
            },
            None,
        );

        assert_eq!(rendered, "🔧 마지막 도구 ([Tool])");
        assert!(
            !rendered.contains("internal_prod"),
            "unknown tool identity must fail closed: {rendered}"
        );
    }
}
