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

#[test]
fn long_cards_shed_detail_first_without_moving_card_keys() {
    let rows = |extras: bool| {
        let rows: Vec<_> = (0..14)
            .map(|n| {
                let skill = n == 13 && extras;
                let summary = format!("src/{n:02}{}", ".abcdefgh".repeat(12));
                Row {
                    key: UnitKey {
                        channel_id: 7,
                        provider: ShadowProvider::Claude,
                        native_key: format!("x-{n}"),
                        kind: UnitKind::Tool,
                    },
                    meta: ToolMeta {
                        id: format!("x-{n}"),
                        label: if n == 13 { "Skill" } else { "Read" }.into(),
                        detail: (extras && n < 13)
                            .then(|| format!("{summary} · 20줄부터 최대 80줄")),
                        summary: (n < 13).then_some(summary),
                        repl_summary: None,
                        skill: skill.then(|| "review-pr".into()),
                        claude_poll: false,
                    },
                    status: '✓',
                }
            })
            .collect();
        rows
    };
    let (rich, plain) = (rows(true), rows(false));
    assert_eq!(
        render(rich.iter(), Layout::Boundary),
        render(plain.iter(), Layout::Boundary)
    );
    let out = payload(&rich, false);
    assert!(units(&out) <= MAX_UNITS, "{out}");
    assert!(!out.contains("줄부터"), "{out}");
    assert!(out.ends_with("-# ▸ Skill review-pr  ✓"), "{out}");
    assert_eq!(out.matches("abcdefgh  ✓").count(), 13, "{out}");
}
