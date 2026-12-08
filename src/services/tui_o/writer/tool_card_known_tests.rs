use super::*;
use crate::services::tui_o::shadow::UnitKind;

#[test]
fn hidden_summaries_group_by_label_and_status() {
    for status in ['✓', '·'] {
        let rows = ["first", "second"].map(|summary| Row {
            key: UnitKey {
                channel_id: 7,
                provider: ShadowProvider::Claude,
                native_key: summary.into(),
                kind: UnitKind::Tool,
            },
            meta: ToolMeta {
                id: summary.into(),
                label: "Bash".into(),
                summary: Some(summary.into()),
                repl_summary: None,
                skill: None,
                detail: None,
                claude_poll: false,
            },
            status,
        });
        let visible = render(rows.iter(), Layout::Full);
        assert_eq!(visible.lines().count(), 2, "{visible}");
        assert!(!visible.contains('×'), "{visible}");
        assert!(visible.contains("first") && visible.contains("second"));
        let hidden = render(rows.iter(), Layout::Labels);
        assert_eq!(hidden, format!("-# ▸ Bash ×2  {status}"));
    }
}
