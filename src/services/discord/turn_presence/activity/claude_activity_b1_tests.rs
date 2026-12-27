use super::*;

fn child_path(r: &Rig, id: &str) -> PathBuf {
    r.path
        .with_extension("")
        .join("subagents")
        .join(format!("agent-{id}.jsonl"))
}
fn child_row(r: &Rig, id: &str, terminal: bool) {
    let path = child_path(r, id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut row = if terminal {
        json!({"type":"result","is_error":false})
    } else {
        json!({"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}})
    };
    row["timestamp"] = json!(Utc::now());
    row["sessionId"] = json!(r.ctx.expected_native_session_id);
    row["agentId"] = json!(id);
    row["isSidechain"] = json!(true);
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .unwrap(),
        "{row}"
    )
    .unwrap();
}
fn launch(r: &Rig, id: &str) {
    let tool = format!("task-{id}");
    let row = json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":tool,
        "name":"Agent","input":{"description":id}}]}});
    r.append(row);
    let ack = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tool,"content":"launched"}]},
        "toolUseResult":{"isAsync":true,"status":"async_launched","agentId":id,"totalTokens":0}});
    r.append(ack);
    child_row(r, id, false);
}
fn named() -> Rig {
    Rig::named(format!("AgentDesk-claude-b1-t{}", 8918081))
}
fn complete_parent(r: &Rig) -> bool {
    r.append(json!({"type":"system","subtype":"turn_duration"}));
    let snapshot = collector::observe(&r.session);
    assert_eq!(snapshot.foreground, Foreground::Idle);
    !snapshot.current() || snapshot.background != collector::Background::Clear
}
#[tokio::test]
async fn an_async_ack_keeps_its_child_pending_and_the_child_terminal_repairs_a_lost_stop() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    launch(&r, "child-a");
    let pending = complete_parent(&r);
    assert!(
        pending,
        "current transcript child must survive an empty/narrow/capture-failed screen"
    );
    let original = fs::read(&r.path).unwrap();
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    child_row(&r, "child-a", true);
    collector::poll_for_tests();
    assert_eq!(fs::read(&r.path).unwrap(), original);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear,
        "the exact child terminal must finish the child even when Stop was lost"
    );
}

fn notify(r: &Rig, tool: &str, task: &str) {
    let xml = format!(
        "<task-notification><task-id>{task}</task-id><tool-use-id>{tool}</tool-use-id><status>completed</status><summary>done</summary></task-notification>"
    );
    r.append(json!({"type":"user","isMeta":true,"message":{"content":xml}}));
}
#[tokio::test]
async fn bash_task_id_completion_clears_the_collector_without_reopening() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    r.append(
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"bash-one","name":"Bash","input":{"run_in_background":true,"description":"work"}}]}}),
    );
    r.append(
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"bash-one","content":"running"}]},"toolUseResult":{"backgroundTaskId":"task-one","stdout":"","stderr":""}}),
    );
    complete_parent(&r);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    notify(&r, "bash-one", "other-task");
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending,
        "wrong task cannot complete exact tool"
    );
    notify(&r, "other-tool", "task-one");
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending,
        "wrong tool cannot complete exact task"
    );
    notify(&r, "bash-one", "task-one");
    let done = collector::observe(&r.session);
    assert_eq!(done.background, collector::Background::Clear);
    assert!(done.children.iter().all(|c| c.finished == Some(true)));
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}
