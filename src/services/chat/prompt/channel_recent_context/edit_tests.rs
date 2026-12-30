use super::*;
use crate::db::session_transcripts::{
    PersistSessionTranscript, SessionTranscriptEvent as Event, SessionTranscriptEventKind::ToolUse,
    persist_turn_db, record_terminal_clear,
};
use crate::db::turns::discord_turn_id;
use std::path::Path;

fn tool(name: &str, content: Value) -> Event {
    Event {
        tool_name: Some(name.into()),
        content: content.to_string(),
        status: Some("running".into()),
        ..Event::new(ToolUse)
    }
}

async fn handoff(root: &Path, events: &[Event], text: &str) -> anyhow::Result<String> {
    use crate::db::agents::{channel_ai, finish_switch, resolve_channel_ai, visible};
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use crate::services::chat::terminal::relay_e2e::discord_mock as mock;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ch = mock::CHANNEL_ID;
    let channel = ch.to_string();
    let state = mock::DiscordMockState::new();
    let n = (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
    let old = [tool("Edit", serde_json::json!({"file_path":"before.rs"}))];
    std::fs::write(root.join("before.rs"), "")?;
    for (i, calls) in [old.as_slice(), events].into_iter().enumerate() {
        let id = n + i as u64;
        let turn = discord_turn_id(ch, id);
        let receipt = TurnReceipt {
            turn_id: &turn,
            channel_id: &channel,
            provider: "claude",
            agent_id: None,
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[],
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        };
        record_turn_receipt(&pool, &receipt).await?;
        assert!(
            persist_turn_db(
                Some(&pool),
                PersistSessionTranscript {
                    turn_id: &turn,
                    channel_id: Some(&channel),
                    provider: Some("claude"),
                    session_key: None,
                    agent_id: None,
                    user_message: text,
                    assistant_message: "done",
                    events: calls,
                    duration_ms: None,
                    turn_started_at_millis: None,
                }
            )
            .await?
        );
        if i == 0 {
            record_terminal_clear(&pool, ch, chrono::Utc::now()).await?;
            resolve_channel_ai(&pool, ch, ch, &Claude, None, Some(id)).await?;
            HistoryFloor::prepare_without_message(Some(&pool), ch).await?;
        }
        state.seed_history_message(mock::history_message_json(id, text, false));
        visible(&pool, ch, "claude", &[id], None).await?;
    }
    channel_ai(&pool, ch, ch, &Claude, Some(&Codex)).await?;
    finish_switch(&pool, ch, &Claude, &Codex).await?;
    let (proxy, gateway, server) = mock::start(state).await;
    let ctx = mock::serenity_context(proxy, gateway).await;
    let (_, history) = ChannelRecentContextManifestInput::unread_in(
        Some(&pool),
        "codex",
        Some(ctx.http.as_ref()),
        ChannelId::new(ch),
        (None, root.to_str().unwrap()),
        (n + 2, &[]),
        |_| false,
    )
    .await?;
    server.abort();
    pool.close().await;
    db.drop().await;
    Ok(history.unwrap().rendered_context)
}

#[tokio::test]
async fn switch_quotes_only_recent_workspace_edits_pg() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join("src"))?;
    for path in [
        "first.rs",
        "src/latest.rs",
        "shell.rs",
        "refused.rs",
        "alex@example.org",
        "../outside.rs",
    ] {
        std::fs::write(root.join(path), "")?;
    }
    std::os::unix::fs::symlink(tmp.path().join("outside.rs"), root.join("link.rs"))?;
    let edit = |path: &Path| {
        tool(
            "Edit",
            serde_json::json!({"file_path":path,"new_string":"not for prompt"}),
        )
    };
    let mut failed = edit(Path::new("refused.rs"));
    failed.is_error = true;
    let events = [
        edit(Path::new("src/latest.rs")),
        tool(
            "Write",
            serde_json::json!({"file_path":root.join("first.rs")}),
        ),
        edit(Path::new("alex@example.org")),
        edit(Path::new("../outside.rs")),
        edit(&tmp.path().join("outside.rs")),
        edit(Path::new("link.rs")),
        tool(
            "Bash",
            serde_json::json!({"command":"touch shell.rs","file_path":"shell.rs"}),
        ),
        failed,
        tool(
            "apply_patch",
            "*** Begin Patch\n*** Update File: src/latest.rs\n@@\n+line\n*** End Patch".into(),
        ),
    ];
    let prompt = handoff(&root, &events, "continue").await?;
    assert!(prompt.contains("앞 AI가 고친 파일"), "{prompt}");
    assert!(prompt.contains("***@***"));
    assert_eq!(prompt.matches("src/latest.rs").count(), 1);
    assert!(prompt.find("src/latest.rs").unwrap() < prompt.find("first.rs").unwrap());
    for hidden in [
        "before.rs",
        "outside.rs",
        "link.rs",
        "shell.rs",
        "refused.rs",
        "alex",
        "not for prompt",
        root.to_str().unwrap(),
    ] {
        assert!(!prompt.contains(hidden), "{prompt}");
    }
    Ok(())
}

#[tokio::test]
async fn switch_counts_omitted_edits_inside_quote_budget_pg() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut calls = Vec::new();
    for i in 0..300 {
        let name = format!("수정{i:03}_{}.rs", "경로".repeat(10));
        std::fs::write(tmp.path().join(&name), "")?;
        calls.push(tool("Edit", serde_json::json!({"file_path":name})));
    }
    let prompt = handoff(tmp.path(), &calls, &"긴 입력".repeat(2100)).await?;
    assert!(prompt.len() <= 16_000 && prompt.ends_with(RESTORE_END));
    assert!(prompt.contains("수정299_"));
    let shown = prompt.matches(".rs").count();
    assert!(shown < 300 && prompt.contains(&format!("외 {}개", 300 - shown)));
    Ok(())
}

#[test]
fn codex_literal_patches_exclude_shell_text_and_interpolated_paths() -> anyhow::Result<()> {
    use crate::domain::tool_summary::edited_files;
    let tmp = tempfile::tempdir()?;
    for file in ["one.py", "two.py", "shell.py", "inferred.py"] {
        std::fs::write(tmp.path().join(file), "")?;
    }
    let source = r#"
        text(await tools.exec_command({cmd:"echo '*** Update File: shell.py'"}))
        text(await tools.apply_patch(`*** Begin Patch
*** Update File: one.py
@@
+one
*** Add File: two.py
+two
*** End Patch`))
        text(await tools.apply_patch(`*** Begin Patch
*** Update File: ${file}
+inferred.py
*** End Patch`))
    "#;
    let calls = vec![("functions.exec".into(), Value::from(source).to_string())];
    assert_eq!(
        edited_files(tmp.path().to_str().unwrap(), calls),
        ["two.py", "one.py"]
    );
    Ok(())
}
