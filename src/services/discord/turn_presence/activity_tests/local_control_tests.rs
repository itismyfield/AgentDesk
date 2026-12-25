use super::*;

fn user(id: String, content: String, meta: bool) -> serde_json::Value {
    json!({"type":"user","isMeta":meta,"uuid":id,"message":{"role":"user","content":content}})
}

fn effort(id: &str, args: &str, stdout: &str) -> [serde_json::Value; 3] {
    let caveat = "<local-command-caveat>The command below was run directly in Claude Code, not sent \
        to you as a request, and its output goes straight to the user.</local-command-caveat>";
    let command = format!(
        "<command-name>/effort</command-name>\n            <command-message>effort</command-message>\n            <command-args>{args}</command-args>"
    );
    [
        user(format!("{id}-caveat"), caveat.into(), true),
        user(format!("{id}-command"), command, false),
        user(
            format!("{id}-stdout"),
            format!("<local-command-stdout>{stdout}</local-command-stdout>"),
            false,
        ),
    ]
}

#[test]
fn an_effort_echo_reads_idle_while_real_prompts_keep_their_turn() {
    let root = tempfile::tempdir().unwrap();
    let stale = STALE_OPEN_AFTER + Duration::from_secs(1);
    for (id, args, stdout) in [
        ("cancelled", "", "Cancelled"),
        ("applied", "high", "Set effort level to high"),
    ] {
        let (probe, path) = claude(&root.path().join(id), &[prompt("a"), end()]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"));
        write(&path, &effort(id, args, stdout));
        assert_eq!(probe.settle(), (Activity::Idle, "local_only"), "{id}");
        probe.age(stale);
        assert_eq!(probe.ask_presence(), (Activity::Idle, "local_only"), "{id}");
        write(&path, &effort("again", args, stdout));
        assert_eq!(probe.settle(), (Activity::Idle, "local_only"), "{id}");
        write(&path, &[prompt("b")]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"), "{id}");
        write(&path, &effort("inside", "low", "Set effort level to low"));
        assert_eq!(probe.settle(), (Activity::Busy, "open"), "{id}");
        probe.age(stale);
        let unknown = (Activity::Unknown, "open_without_progress");
        assert_eq!(probe.ask(), unknown, "{id}");
        write(&path, &[end()]);
        assert_eq!(probe.settle(), (Activity::Idle, "closed"), "{id}");
    }
}

fn fast_rows(on: bool) -> Vec<serde_json::Value> {
    include_str!("../../../../../tests/fixtures/fast_transcript_rows.jsonl")
        .lines()
        .skip(if on { 0 } else { 4 })
        .take(if on { 4 } else { 5 })
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn assert_fast_echo_stays_idle(on: bool) {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("a"), end()]);
    assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    let rows = fast_rows(on);
    let stdout = rows[3]["message"]["content"].as_str().unwrap();
    assert_eq!(
        crate::services::tui_prompt_control::classify_local_only_slash_control(stdout)
            .unwrap()
            .kind,
        "local-command-stdout"
    );
    write(&path, &rows);
    assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    assert_eq!(probe.ask_presence(), (Activity::Idle, "local_only"));
    write(&path, &[prompt("b")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    write(&path, &fast_rows(!on));
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    assert_eq!(probe.ask(), (Activity::Unknown, "open_without_progress"));
}

#[test]
fn fast_on_ansi_echo_stays_idle_while_real_prompts_keep_their_turn() {
    assert_fast_echo_stays_idle(true);
    assert_fast_echo_stays_idle(false);
}

#[test]
fn an_assistant_after_fast_echo_immediately_makes_the_turn_busy() {
    for on in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (probe, path) = claude(root.path(), &fast_rows(on));
        assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
        write(
            &path,
            &[
                json!({"type":"assistant","uuid":"answer","apiBlockIndex":0,"message":{
                    "id":"answer","role":"assistant","content":[{"type":"text","text":"Working"}]
                }}),
            ],
        );
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
    }
}

#[test]
fn remote_letter_and_standalone_local_command_stay_idle() {
    let transcript =
        include_str!("../../../../../tests/fixtures/claude_letter_local_command.jsonl");
    for rows in [transcript, transcript.split_once('\n').unwrap().1] {
        let root = tempfile::tempdir().unwrap();
        let native = "00000000-0000-4000-8000-000091090004";
        let path = root.path().join(format!("{native}.jsonl"));
        std::fs::write(&path, rows).unwrap();
        let source = source_id_for(native, &path).unwrap();
        let provider = ShadowProvider::Claude;
        let probe = Probe::new(provider, vec![bound(1, SESSION, &source, provider)]);
        let initial = probe.settle();
        probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
        assert_eq!(
            [initial, probe.ask_presence()],
            [(Activity::Idle, "closed"); 2]
        );
        write(&path, &[prompt("next")]);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
    }
}

#[test]
fn local_command_cannot_close_a_prompt_or_running_tool() {
    let local = json!({"type":"system","subtype":"local_command","parentUuid":"a"});
    let slash = json!({"type":"user","uuid":"a","message":{"content":"/letter"}});
    let tool = json!({"type":"assistant","uuid":"tool","apiBlockIndex":0,"message":{
        "id":"answer","role":"assistant","content":[{"type":"tool_use","name":"Bash","id":"call","input":{}}]
    }});
    for rows in [
        vec![prompt("a")],
        vec![user("b".into(), "/letter".into(), false)],
        vec![slash.clone(), tool],
        vec![prompt("real"), slash],
    ] {
        let root = tempfile::tempdir().unwrap();
        let (probe, path) = claude(root.path(), &rows);
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
        write(&path, std::slice::from_ref(&local));
        assert_eq!(probe.settle(), (Activity::Busy, "open"));
    }
}

fn manual_compact_rows() -> [serde_json::Value; 7] {
    [
        json!({"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual"},"sessionId":"parent","timestamp":"2026-12-26T17:36:10.960Z"}),
        json!({"type":"attachment","attachment":{"type":"agent_listing_delta"},"sessionId":"parent","timestamp":"2026-12-26T17:36:10.848Z"}),
        json!({"type":"user","uuid":"summary","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"This session is being continued from a previous conversation."},"sessionId":"parent","timestamp":"2026-12-26T17:36:10.844Z"}),
        json!({"type":"user","uuid":"caveat","isMeta":true,"message":{"content":"<local-command-caveat>Local command</local-command-caveat>"},"sessionId":"parent","timestamp":"2026-12-26T17:36:01.606Z"}),
        json!({"type":"user","uuid":"compact-command","promptId":"compact","message":{"content":"<command-name>/compact</command-name><command-message>compact</command-message>"},"sessionId":"parent","timestamp":"2026-12-26T17:36:01.606Z"}),
        json!({"type":"user","uuid":"compact-out","promptId":"compact","message":{"content":"<local-command-stdout>\u{1b}[2mCompacted (fixture)\u{1b}[22m</local-command-stdout>"},"sessionId":"parent","timestamp":"2026-12-26T17:36:11.059Z"}),
        json!({"type":"attachment","attachment":{"type":"deferred_tools_delta"},"sessionId":"parent","timestamp":"2026-12-26T17:36:10.848Z"}),
    ]
}

#[test]
fn completed_manual_compact_reads_idle_as_local_only() {
    let root = tempfile::tempdir().unwrap();
    let rows = manual_compact_rows();
    let (probe, path) = claude(&root.path().join("incremental"), &[prompt("old"), end()]);
    assert_eq!(probe.settle(), (Activity::Idle, "closed"));
    for (index, row) in rows.iter().enumerate() {
        write(&path, std::slice::from_ref(row));
        let activity = probe.settle();
        if index == 4 {
            assert_eq!(activity, (Activity::Busy, "open"));
        } else if index >= 5 {
            assert_eq!(activity, (Activity::Idle, "local_only"));
        }
    }
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    assert_eq!(probe.ask_presence(), (Activity::Idle, "local_only"));

    let (probe, _) = claude(&root.path().join("rebuilt"), &rows);
    assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
    probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
    assert_eq!(probe.ask_presence(), (Activity::Idle, "local_only"));
}

#[test]
fn auto_compact_keeps_the_original_active_presence_window() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &[prompt("active")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    let mut rows = manual_compact_rows();
    rows[0]["compactMetadata"]["trigger"] = json!("auto");
    write(&path, &rows[..3]);
    write(
        &path,
        &[
            json!({"type":"system","subtype":"informational","content":"{\"idleCompaction\":true}","sessionId":"parent"}),
        ],
    );
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    write(&path, &manual_compact_rows());
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
}

#[test]
fn real_input_after_manual_compact_restores_busy_presence() {
    let root = tempfile::tempdir().unwrap();
    let (probe, path) = claude(root.path(), &manual_compact_rows());
    assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
    write(&path, &[prompt("real-next")]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    write(&path, &[user("model".into(), "/model".into(), false)]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    write(&path, &[end()]);
    assert_eq!(probe.settle(), (Activity::Idle, "closed"));

    let (probe, path) = claude(&root.path().join("assistant"), &manual_compact_rows());
    assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
    write(
        &path,
        &[json!({"type":"assistant","uuid":"answer","apiBlockIndex":0,
        "message":{"id":"answer","role":"assistant","content":[{"type":"text","text":"Working"}]}})],
    );
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
}

#[test]
fn actual_manual_compact_fixture_reads_local_only_unless_a_real_turn_is_open() {
    let transcript =
        include_str!("../../../../../tests/fixtures/claude_compact/local-command-2.1.322.jsonl");
    for active in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("parent.jsonl");
        let prefix = if active {
            format!("{}\n", prompt("active"))
        } else {
            String::new()
        };
        std::fs::write(&path, [prefix.as_str(), transcript].concat()).unwrap();
        let provider = ShadowProvider::Claude;
        let source = source_id_for("parent", &path).unwrap();
        let probe = Probe::new(provider, vec![bound(1, SESSION, &source, provider)]);
        assert_eq!(
            probe.settle(),
            if active {
                (Activity::Busy, "open")
            } else {
                (Activity::Idle, "local_only")
            }
        );
        if !active {
            probe.age(STALE_OPEN_AFTER + Duration::from_secs(1));
            assert_eq!(probe.ask_presence(), (Activity::Idle, "local_only"));
        }
    }
}

#[test]
fn command_without_compact_completion_is_not_local_only() {
    let root = tempfile::tempdir().unwrap();
    let (probe, _) = claude(&root.path().join("command"), &manual_compact_rows()[..5]);
    assert_eq!(probe.settle(), (Activity::Busy, "open"));
    let (probe, _) = claude(&root.path().join("stdout"), &manual_compact_rows()[5..6]);
    assert_eq!(probe.settle(), (Activity::Idle, "local_only"));
}
