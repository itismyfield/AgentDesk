use super::super::pieces::UnitDeriver;
use super::*;
use crate::services::tui_o::shadow::CapturedRecord;
use serde_json::json;

#[test]
fn accuracy_codex_rollout_code_mode_and_spawn_launch_card() {
    let mut derive = UnitDeriver::new(7, ShadowProvider::Codex).with_tool_cards(ToolCardInputs {
        known: BTreeSet::new(),
        recorded_cards: BTreeSet::new(),
        switch: Arc::new(|| true),
    });
    let mut work = Vec::new();
    for value in [
        json!({"type":"response_item","timestamp":"2026-10-18T10:00:00Z","payload":{"type":"custom_tool_call","id":"native-js","call_id":"js","name":"exec","input":"text(await tools.exec_command({cmd:'cargo check'}));"}}),
        json!({"type":"response_item","payload":{"type":"function_call","id":"native-spawn","call_id":"spawn","name":"spawn_agent","arguments":"{\"message\":\"PRIVATE_PROMPT\"}"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"spawn","output":"{\"agent_id\":\"agent-1\"}","is_error":false}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
    ] {
        work.extend(derive.derive(&CapturedRecord {
            start: 0,
            end: 1,
            line: serde_json::to_vec(&value).unwrap(),
        }));
    }
    let cards: Vec<_> = work
        .iter()
        .filter_map(|w| match w {
            Derived::Piece(p) => Some(p.payload.as_str()),
            _ => None,
        })
        .collect();
    let out = cards.join("\n");
    assert!(
        out.contains("cargo check") && out.contains("Task") && !out.contains("PRIVATE_PROMPT"),
        "{out}"
    );
    assert!(!out.contains("Task  ✓"), "{out}");
}

#[test]
fn tool_cards_prefer_safe_first_line_descriptions_and_keep_long_shell_targets() {
    use crate::domain::tool_summary::safe_tool_summary;

    let cards = ToolCardRun::new(ToolCardInputs {
        known: BTreeSet::new(),
        recorded_cards: BTreeSet::new(),
        switch: Arc::new(|| true),
    });
    for (prefix, command, expected) in [
        ("// 파일 목록 확인", "ls", "Bash · 파일 목록 확인"),
        (
            "\n// @exec: {}\n// 파일 목록 확인",
            "ls",
            "Bash · 파일 목록 확인",
        ),
        (
            "// TOKEN=FixtureValue 확인",
            "cargo check",
            "Bash · cargo check",
        ),
        ("// @exec: {}", "cargo check", "Bash · cargo check"),
    ] {
        let input = format!("{prefix}\ntext(await tools.exec_command({{cmd:'{command}'}}));");
        let event = json!({"payload":{"type":"custom_tool_call","name":"exec","input":input}});
        let meta = cards.tools(ShadowProvider::Codex, &event).pop().unwrap();
        let row = Line {
            meta: &meta,
            status: '?',
        };
        assert_eq!(
            render_payload(std::iter::once(row), false),
            format!("-# ▸ Bash  {expected}  ?")
        );
    }
    assert_eq!(safe_tool_summary("exec", "// 설명만", None), None);
    assert_eq!(
        safe_tool_summary(
            "exec",
            "// 목록\ntools.exec_command({cmd:'gh auth login'})",
            None
        )
        .as_deref(),
        Some("Bash · 목록")
    );

    let bash = |command: &str| {
        safe_tool_summary(
            "Bash",
            &json!({"command":command}).to_string(),
            Some("/repo"),
        )
    };
    assert_eq!(bash("# TOKEN=FixtureValue 확인\nls").as_deref(), Some("ls"));
    let no_target = format!("rg {} --line-number find.me", "--hidden ".repeat(9));
    assert!(
        bash(&no_target)
            .unwrap()
            .starts_with("rg --hidden --hidden")
    );
    for (command, expected) in [
        (
            r#"rg --max-columns 300 --max-filesize 2M --glob '!target/**' --line-number "safe_tool_summary" src/domain/tool_summary.rs"#,
            r"rg src/domain/tool\_summary.rs",
        ),
        (
            "cd 'build; room' && MODE=dev git -C /repo log --oneline --author=integration -- /repo/src/domain/tool_summary.rs",
            r"git log src/domain/tool\_summary.rs",
        ),
        (
            "cd .ssh; ls --all --human-readable --sort=time --group-directories-first --time-style=full-iso known_hosts",
            r"ls \[비공개 파일\]",
        ),
    ] {
        assert!(command.chars().count() > 80);
        assert_eq!(bash(command).as_deref(), Some(expected));
    }
}
