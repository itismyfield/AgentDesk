use super::*;
use crate::db::session_transcripts::{
    PersistSessionTranscript, SessionTranscriptEvent as Event, persist_turn_db,
    record_terminal_clear,
};
use crate::db::turns::discord_turn_id;
use crate::domain::provider::ProviderKind::{self, Claude, Codex};
use crate::services::chat::finish::transcript_lines::{WatcherToolState, process_watcher_lines};
use crate::services::chat::terminal::relay_e2e::discord_mock as mock;
use crate::services::session_backend::StreamLineState;
use serde_json::json;
use std::path::Path;

fn record(provider: &ProviderKind, rows: &[Value]) -> Vec<Event> {
    let mut tools = if *provider == Codex {
        WatcherToolState::for_native_codex_run(None)
    } else {
        WatcherToolState::for_native_claude_run(None, "native")
    };
    let mut state = StreamLineState::new();
    let mut response = String::new();
    for row in rows {
        process_watcher_lines(&row.to_string(), &mut state, &mut response, &mut tools);
    }
    if *provider == Claude {
        let dir = tempfile::tempdir().unwrap();
        tools.attach_native_claude_tools(&dir.path().join("native"));
    }
    tools.transcript_events
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"type":"assistant","sessionId":"native","message":{"content":[
        {"type":"tool_use","id":id,"name":name,"input":input}]}})
}

fn result(id: &str, error: bool) -> Value {
    json!({"type":"user","sessionId":"native","message":{"content":[
        {"type":"tool_result","tool_use_id":id,"is_error":error,
         "content":if error {"permission denied"} else {"success"}}]}})
}

fn edit(id: &str, path: &Path) -> Value {
    tool(
        id,
        "Edit",
        json!({"file_path":path,"new_string":"not for prompt"}),
    )
}

fn codex_patch(path: &str, id: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":id,
        "name":"apply_patch","input":format!("*** Begin Patch\n*** Update File: {path}\n@@\n+line\n*** End Patch")}})
}

fn codex_output(id: &str, output: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":id,"output":output}})
}

fn start() -> Value {
    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"ours"}})
}

async fn editor_session(
    pool: &PgPool,
    from: &ProviderKind,
    previous: &Path,
) -> anyhow::Result<&'static str> {
    let channel = mock::CHANNEL_ID.to_string();
    let key = if *from == Claude {
        "claude-edits"
    } else {
        "codex-edits"
    };
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, channel_id, cwd) VALUES ($1,$2,$3,$4)",
    )
    .bind(key)
    .bind(from.as_str())
    .bind(&channel)
    .bind(previous.to_str().unwrap())
    .execute(pool)
    .await?;
    Ok(key)
}

async fn record_input(
    pool: &PgPool,
    from: &ProviderKind,
    key: &str,
    id: u64,
    text: &str,
    calls: &[Event],
) -> anyhow::Result<()> {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    let ch = mock::CHANNEL_ID;
    let channel = ch.to_string();
    let turn = discord_turn_id(ch, id);
    let receipt = TurnReceipt {
        turn_id: &turn,
        channel_id: &channel,
        provider: from.as_str(),
        agent_id: None,
        session_key: Some(key),
        started_at: None,
        consumed_origin_ids: &[],
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(pool, &receipt).await?;
    assert!(
        persist_turn_db(
            Some(pool),
            PersistSessionTranscript {
                turn_id: &turn,
                channel_id: Some(&channel),
                provider: Some(from.as_str()),
                session_key: Some(key),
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
    Ok(())
}

async fn handoff(
    root: &Path,
    previous: &Path,
    from: &ProviderKind,
    events: &[Event],
    text: &str,
) -> anyhow::Result<String> {
    use crate::db::agents::{channel_ai, finish_switch, resolve_channel_ai, visible};

    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ch = mock::CHANNEL_ID;
    let state = mock::DiscordMockState::new();
    let n = (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
    let to = if *from == Claude { Codex } else { Claude };
    let key = editor_session(&pool, from, previous).await?;
    let old = record(
        &Claude,
        &[edit("old", Path::new("before.rs")), result("old", false)],
    );
    std::fs::write(root.join("before.rs"), "")?;
    for (i, calls) in [old.as_slice(), events].into_iter().enumerate() {
        let id = n + i as u64;
        record_input(&pool, from, key, id, text, calls).await?;
        if i == 0 {
            record_terminal_clear(&pool, ch, chrono::Utc::now()).await?;
            resolve_channel_ai(&pool, ch, ch, from, None, Some(id)).await?;
            HistoryFloor::prepare_without_message(Some(&pool), ch).await?;
        }
        state.seed_history_message(mock::history_message_json(id, text, false));
        visible(&pool, ch, from.as_str(), &[id], None).await?;
    }
    channel_ai(&pool, ch, ch, from, Some(&to)).await?;
    finish_switch(&pool, ch, from, &to).await?;
    let (proxy, gateway, server) = mock::start(state).await;
    let ctx = mock::serenity_context(proxy, gateway).await;
    let (_, history) = ChannelRecentContextManifestInput::unread_in(
        Some(&pool),
        to.as_str(),
        Some(ctx.http.as_ref()),
        ChannelId::new(ch),
        (None, root.to_str().unwrap()),
        (n + 2, &[]),
        (|_| false, crate::services::chat::messenger::post_url),
    )
    .await?;
    server.abort();
    pool.close().await;
    db.drop().await;
    Ok(history.unwrap().rendered_context)
}

#[tokio::test]
async fn returning_ai_reads_missed_turns_once_on_synthetic_resume_pg() -> anyhow::Result<()> {
    use super::ChannelRecentContextManifestInput as History;
    use crate::db::agents::{
        can_join_turn, channel_ai, channel_snapshot, finish_switch, resolve_channel_ai, visible,
    };
    use crate::domain::human_input::SYNTHETIC_KEY_BASE;
    use crate::domain::provider::ProviderKind::Antigravity;
    use crate::services::chat::messenger::post_url;

    let _runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    std::fs::write(root.join("missed.rs"), "")?;
    let key = editor_session(&pool, &Codex, root).await?;
    let ch = mock::CHANNEL_ID;
    let state = mock::DiscordMockState::new();
    let (proxy, gateway, server) = mock::start(state.clone()).await;
    let ctx = mock::serenity_context(proxy, gateway).await;
    let n = (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
    let synthetic = SYNTHETIC_KEY_BASE + 12551;
    let history = |id, connected: bool| {
        History::unread_in(
            Some(&pool),
            "claude",
            connected.then_some(ctx.http.as_ref()),
            ChannelId::new(ch),
            (Some("original"), root.to_str().unwrap()),
            (id, &[]),
            (
                crate::services::chat::actions::text_command_match::is_text_command,
                post_url,
            ),
        )
    };
    let switch = async |from: ProviderKind, to: ProviderKind| -> anyhow::Result<()> {
        channel_ai(&pool, ch, ch, &from, Some(&to)).await?;
        finish_switch(&pool, ch, &from, &to).await
    };
    let reply = async |provider: ProviderKind, bot, id, body: &str| -> anyhow::Result<()> {
        let mut message = mock::history_message_json(id, body, true);
        message["author"] = mock::discord_user_json(bot, provider.as_str(), true);
        state.seed_history_message(message);
        visible(&pool, ch, provider.as_str(), &[id], Some(bot)).await
    };

    let before = crate::db::session_transcripts::clear_request_floor();
    record_input(&pool, &Codex, key, before, "before-clear", &[]).await?;
    state.seed_history_message(mock::history_message_json(before, "before-clear", false));
    record_terminal_clear(&pool, ch, chrono::Utc::now()).await?;
    resolve_channel_ai(&pool, ch, ch, &Claude, None, Some(n + 1)).await?;
    history(n + 1, true).await?;
    visible(&pool, ch, "claude", &[n + 1], None).await?;
    reply(Claude, mock::BOT_ID, n + 2, "already-known").await?;
    switch(Claude, Codex).await?;
    let edits = record(
        &Codex,
        &[
            start(),
            codex_patch("missed.rs", "a"),
            codex_output(
                "a",
                r#"{"output":"Success. Updated the following files:\nM missed.rs","metadata":{"exit_code":0}}"#,
            ),
        ],
    );
    record_input(&pool, &Codex, key, n + 3, "keep-the-limit", &edits).await?;
    state.seed_history_message(mock::history_message_json(n + 3, "keep-the-limit", false));
    visible(&pool, ch, "codex", &[n + 3], None).await?;
    reply(Codex, mock::BOT_ID + 1, n + 4, "codex-change").await?;
    switch(Codex, Antigravity).await?;
    reply(Antigravity, mock::BOT_ID + 2, n + 5, "agy-check").await?;
    switch(Antigravity, Claude).await?;
    assert!(!can_join_turn(&pool, ch, "claude").await);
    let first = history(synthetic, true)
        .await?
        .1
        .expect("resumed Claude missed Codex and Antigravity")
        .rendered_context;
    for marker in ["keep-the-limit", "codex-change", "agy-check", "> missed.rs"] {
        assert_eq!(first.matches(marker).count(), 1, "{marker}: {first}");
    }
    assert!(
        !first.contains("already-known") && !first.contains("before-clear"),
        "{first}"
    );
    assert!(history(synthetic, false).await.is_err());
    assert_eq!(
        history(synthetic, true).await?.1.unwrap().rendered_context,
        first
    );
    reply(Codex, mock::BOT_ID + 1, n + 6, "late-result").await?;
    #[cfg(unix)]
    {
        use crate::services::chat::finish::test_support::native_turn::{
            SupplyCapture, b2b_active, effect_fixture_at, native_poll, primary_rows, r3_boot,
            receipt_target,
        };
        let base = _runtime.path().canonicalize()?;
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let shared = r3_boot(&base, &authority, &pool, 1);
        let (fixture, _, _owner) = effect_fixture_at(
            &shared,
            &base.join("runtime/resumed.json"),
            ch,
            synthetic,
            true,
            receipt_target(&shared, &base, ch).await,
        )
        .await;
        b2b_active(&fixture, &shared).await;
        drop(primary_rows(&fixture, false));
        let mut capture = SupplyCapture::new(&fixture, &base.join("writer"), true);
        native_poll(&mut capture, &shared).await;
    }
    #[cfg(not(unix))]
    visible(&pool, ch, "claude", &[synthetic], None).await?;
    let snapshot = channel_snapshot(&pool, ch).await?;
    assert_eq!(snapshot["read"]["claude"]["seen"], n + 5);
    assert_eq!(snapshot["last"], n + 6);
    assert_eq!(snapshot["consumed"], n + 3);
    assert!(!can_join_turn(&pool, ch, "claude").await);
    let next = history(n + 7, true).await?.1.unwrap();
    assert_eq!(next.pair_count, 1, "{}", next.rendered_context);
    assert!(next.rendered_context.contains("late-result"));
    visible(&pool, ch, "claude", &[n + 7], None).await?;
    let own = editor_session(&pool, &Claude, root).await?;
    for id in [n + 8, n + 10] {
        assert!(can_join_turn(&pool, ch, "claude").await);
        record_input(&pool, &Claude, own, id, "joined", &[]).await?;
        state.seed_history_message(mock::history_message_json(id, "joined", false));
        visible(&pool, ch, "claude", &[id], None).await?;
    }
    assert!(can_join_turn(&pool, ch, "claude").await);
    assert!(
        history(n + 11, true)
            .await?
            .1
            .is_none_or(|h| h.rendered_context.is_empty())
    );
    visible(&pool, ch, "claude", &[n + 11], None).await?;
    reply(Codex, mock::BOT_ID + 1, n + 9, "older-result").await?;
    let late = history(n + 12, true).await?.1.unwrap();
    assert!(late.rendered_context.contains("older-result"));
    assert!(
        !late.rendered_context.contains("joined"),
        "{}",
        late.rendered_context
    );
    server.abort();
    pool.close().await;
    db.drop().await;
    Ok(())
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
        "pending.rs",
        "child.rs",
        "refused-child.rs",
        "alex@example.org",
        "../outside.rs",
    ] {
        std::fs::write(root.join(path), "")?;
    }
    std::os::unix::fs::symlink(tmp.path().join("outside.rs"), root.join("link.rs"))?;
    let mut rows = Vec::new();
    for path in [
        "src/latest.rs",
        "alex@example.org",
        "../outside.rs",
        "link.rs",
    ] {
        rows.extend([edit(path, Path::new(path)), result(path, false)]);
    }
    rows.extend([
        edit("abs", &tmp.path().join("outside.rs")),
        result("abs", false),
        tool(
            "shell",
            "Bash",
            json!({"command":"touch shell.rs","file_path":"shell.rs"}),
        ),
        result("shell", false),
        tool("write", "Write", json!({"file_path":root.join("first.rs")})),
        edit("failed", Path::new("refused.rs")),
        edit("unfinished", Path::new("pending.rs")),
        result("failed", true),
        result("write", false),
        result("unknown", false),
        edit("last", Path::new("src/latest.rs")),
        result("last", false),
        tool("parent", "Agent", json!({})),
    ]);
    for mut row in [
        edit("child", &root.join("child.rs")),
        result("child", false),
        edit("denied", &root.join("refused-child.rs")),
        result("denied", true),
    ] {
        row["parent_tool_use_id"] = "parent".into();
        rows.push(row);
    }
    let events = record(&Claude, &rows);
    assert!(
        events
            .iter()
            .any(|e| e.span_id.as_deref() == Some("failed") && e.is_error)
    );
    let prompt = handoff(&root, &root, &Claude, &events, "continue").await?;
    assert!(prompt.contains("앞 AI가 고친 파일"), "{prompt}");
    assert!(prompt.contains("***@***"));
    assert!(prompt.contains("> child.rs\n"), "{prompt}");
    assert_eq!(prompt.matches("src/latest.rs").count(), 1);
    assert!(prompt.find("src/latest.rs").unwrap() < prompt.find("first.rs").unwrap());
    for hidden in [
        "before.rs",
        "outside.rs",
        "link.rs",
        "shell.rs",
        "refused.rs",
        "pending.rs",
        "refused-child.rs",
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
        calls.extend([edit(&name, Path::new(&name)), result(&name, false)]);
    }
    let prompt = handoff(
        tmp.path(),
        tmp.path(),
        &Claude,
        &record(&Claude, &calls),
        &"긴 입력".repeat(2100),
    )
    .await?;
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
    let root = tmp.path().to_str().unwrap();
    let calls = vec![(
        root.into(),
        "functions.exec".into(),
        Value::from(source).to_string(),
    )];
    assert_eq!(edited_files(root, calls).unwrap(), ["two.py", "one.py"]);
    Ok(())
}

#[tokio::test]
async fn switch_requires_a_successful_codex_result_pg() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for path in [
        "ok.rs",
        "failed.rs",
        "rejected.rs",
        "pending.rs",
        "script.rs",
        "unknown.rs",
    ] {
        std::fs::write(root.join(path), "")?;
    }
    let events = record(
        &Codex,
        &[
            start(),
            codex_patch("ok.rs", "a"),
            codex_patch("failed.rs", "b"),
            codex_patch("rejected.rs", "c"),
            codex_patch("pending.rs", "d"),
            codex_patch("unknown.rs", "e"),
            codex_output(
                "b",
                "apply_patch verification failed: Failed to find expected lines in failed.rs:\nmissing before",
            ),
            codex_output(
                "c",
                r#"{"output":"user rejected patch","metadata":{"exit_code":1}}"#,
            ),
            codex_output(
                "a",
                r#"{"output":"Success. Updated the following files:\nM ok.rs","metadata":{"exit_code":0}}"#,
            ),
            codex_output("e", "unrecognized"),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"functions.exec",
            "call_id":"f","input":r#"await tools.apply_patch("*** Begin Patch\n*** Update File: script.rs\n@@\n+line\n*** End Patch")"#}}),
            codex_output(
                "f",
                "Script failed\nWall time: 0.0 seconds\nOutput:\nScript error:\napply_patch verification failed: Failed to find expected lines in script.rs:",
            ),
        ],
    );
    for id in ["b", "c", "f"] {
        assert!(
            events
                .iter()
                .any(|e| e.span_id.as_deref() == Some(id) && e.is_error)
        );
    }
    let prompt = handoff(root, root, &Codex, &events, "continue").await?;
    assert!(prompt.contains("> ok.rs\n"), "{prompt}");
    assert_eq!(prompt.matches(".rs").count(), 1, "{prompt}");
    Ok(())
}

#[tokio::test]
async fn switch_does_not_rebase_edits_onto_another_worktree_pg() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let claude = tmp.path().join("claude-tree");
    let codex = tmp.path().join("codex-tree");
    for dir in [&claude, &codex] {
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::write(dir.join("src/a.rs"), "unchanged")?;
    }
    let cases = [
        (
            &claude,
            &codex,
            Claude,
            vec![edit("x", &claude.join("src/a.rs")), result("x", false)],
        ),
        (
            &codex,
            &claude,
            Codex,
            vec![
                start(),
                codex_patch("src/a.rs", "x"),
                codex_output("x", "Success. Updated the following files:\nM src/a.rs"),
            ],
        ),
    ];
    for (previous, current, from, rows) in cases {
        let continued =
            handoff(previous, previous, &from, &record(&from, &rows), "continue").await?;
        assert!(continued.contains("앞 AI가 고친 파일"), "{continued}");
        assert!(continued.contains("src/a.rs"), "{continued}");
        assert!(
            !continued.contains("앞 AI는 다른 작업 폴더에서 일했습니다"),
            "{continued}"
        );
        let prompt = handoff(current, previous, &from, &record(&from, &rows), "continue").await?;
        assert_eq!(
            prompt
                .matches("> 앞 AI는 다른 작업 폴더에서 일했습니다\n")
                .count(),
            1,
            "{prompt}"
        );
        for hidden in [
            "앞 AI가 고친 파일",
            "src/a.rs",
            "claude-tree",
            "codex-tree",
            tmp.path().to_str().unwrap(),
        ] {
            assert!(!prompt.contains(hidden), "{prompt}");
        }
        assert!(prompt.len() <= 16_000 && prompt.ends_with(RESTORE_END));
    }
    Ok(())
}

#[test]
fn deleted_and_moved_patch_paths_stay_inside_the_workspace() -> anyhow::Result<()> {
    use crate::domain::tool_summary::edited_files;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("project");
    std::fs::create_dir_all(dir.join("src"))?;
    std::fs::write(dir.join("src/new.rs"), "")?;
    std::os::unix::fs::symlink(tmp.path(), dir.join("outside"))?;
    std::os::unix::fs::symlink(tmp.path().join("absent"), dir.join("dangling"))?;
    let source = r#"
        const patch = `*** Begin Patch
*** Delete File: src/deleted.rs
*** Delete File: outside/hidden.rs
*** Delete File: ../hidden.rs
*** Delete File: dangling
*** Delete File: .env
*** Update File: src/old.rs
*** Move to: src/new.rs
*** End Patch`;
        await tools.apply_patch(patch);
        const assembled = "*** Begin Patch\n*** Delete File: guess.rs\n*** End Patch" + suffix;
        await tools.apply_patch(assembled);
    "#;
    let root = dir.to_str().unwrap();
    let calls = vec![(
        root.into(),
        "functions.exec".into(),
        Value::from(source).to_string(),
    )];
    assert_eq!(
        edited_files(root, calls).unwrap(),
        ["src/new.rs", "src/old.rs", "src/deleted.rs"]
    );
    for script in [
        format!("if (false) {{ {source} }}"),
        format!("try {{ {source} }} catch {{}}"),
    ] {
        let calls = vec![(
            root.into(),
            "functions.exec".into(),
            Value::from(script).to_string(),
        )];
        assert!(edited_files(root, calls).unwrap().is_empty());
    }
    Ok(())
}

#[test]
fn alerts_do_not_take_user_priority_and_attachments_have_a_history_row() {
    use crate::domain::outbound::alert_origin::mailbox_content;
    let mut message = Message::default();
    message.author.bot = true;
    message.content = "[origin=monitor_auto_turn] 작업 알림".into();
    fn entry(m: &Message) -> (bool, String) {
        history_entry(m, None, |_| false).unwrap()
    }
    let (low, row) = entry(&message);
    assert!(low && row.starts_with("> 자동 알림") && !row.contains("origin="));
    message.content = "지시".into();
    let (low, row) = entry(&message);
    assert!(!low && row.starts_with("> 사용자 입력(봇 경유)"));
    message.content.clear();
    message.embeds.push(
        serde_json::from_value(json!({"type":"rich","description":mailbox_content("운영","n")}))
            .unwrap(),
    );
    let (low, row) = entry(&message);
    assert!(low && row.starts_with("> 자동 알림") && row.contains("운영"));
    message.embeds.clear();
    message.author.bot = false;
    message.attachments.push(serde_json::from_value(json!({"id":"123","filename":"private.rs","size":1,"url":"https://example.org","proxy_url":"https://example.org"})).unwrap());
    let (low, row) = entry(&message);
    assert!(!low && row.contains("[첨부 파일]") && !row.contains("private.rs"));
}
