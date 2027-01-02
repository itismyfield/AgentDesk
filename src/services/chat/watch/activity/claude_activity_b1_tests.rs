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
async fn stop(r: &Rig, id: &str) {
    r.hook_payload(
        "SubagentStop",
        json!({
            "session_id":r.ctx.expected_native_session_id,"transcript_path":r.path,
            "hook_event_name":"SubagentStop","agent_id":id,"agent_transcript_path":child_path(r,id)
        }),
    )
    .await;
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
#[tokio::test]
async fn child_a_stop_cannot_complete_b_or_parent_and_last_stop_keeps_interactive_state() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    launch(&r, "child-a");
    launch(&r, "child-b");
    complete_parent(&r);
    for (id, pending) in [("child-a", true), ("child-b", false)] {
        stop(&r, id).await;
        collector::poll_for_tests();
        assert_eq!(
            collector::observe(&r.session).foreground,
            Foreground::Idle,
            "child Stop cannot mutate parent"
        );
        assert_eq!(
            collector::observe(&r.session).background,
            if pending {
                collector::Background::ChildPending
            } else {
                collector::Background::Clear
            },
            "child A Stop must not finish sibling B"
        );
    }
}

#[tokio::test]
async fn restart_with_unassigned_async_ack_never_publishes_an_empty_child_set() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    r.append(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"missing-launch","content":"launched"}]},
        "toolUseResult":{"isAsync":true,"agentId":"child-a"}}));
    assert!(
        complete_parent(&r),
        "an unassigned launch cannot become an empty completed child set"
    );
}

fn notice(tool: &str, task: &str) -> String {
    format!(
        "<task-notification><task-id>{task}</task-id><tool-use-id>{tool}</tool-use-id><status>completed</status><summary>done</summary></task-notification>"
    )
}
fn notify(r: &Rig, tool: &str, task: &str) {
    r.append(json!({"type":"user","isMeta":true,"message":{"content":notice(tool,task)}}));
}
#[tokio::test]
async fn automatic_background_bash_blocks_idle_until_its_notification() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = Rig::new();
    r.append(json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","id":"build","name":"Bash","input":{"command":"make"}}
    ]}}));
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    r.append(json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"build","content":"running"}
    ]},"toolUseResult":{"backgroundTaskId":"build-job","timedOutAfterMs":120000}}));
    assert!(complete_parent(&r));
    collector::advance_clock_for_tests(&r.session, chrono::Duration::minutes(91));
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    notify(&r, "build", "build-job");
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}

#[tokio::test]
async fn automatic_background_results_survive_replay_until_stop_and_terminal_output() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = Rig::new();
    for (tool, task) in [("build", "build-job"), ("check", "check-job")] {
        r.append(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":tool}
        ]},"toolUseResult":{"backgroundTaskId":task}}));
    }
    r.append(json!({"type":"system","subtype":"turn_duration"}));
    let (pin, _) = events::claude_history(
        r.ctx.channel_id.unwrap(),
        &r.session,
        Some(&r.ctx.execution_nonce),
    )
    .unwrap();
    let idle = || {
        collector::recorded_idle(collector::RecordedBinding {
            context: &r.ctx,
            pin: pin.as_ref().unwrap(),
        })
    };
    assert!(!idle());
    let result = |id: &str, name: &str, task: &str, data: Value| {
        r.append(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":id,"name":name,"input":{"task_id":task}}
        ]}}));
        r.append(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":id}
        ]},"toolUseResult":data}));
        r.append(json!({"type":"system","subtype":"turn_duration"}));
    };
    result(
        "stop",
        "TaskStop",
        "build-job",
        json!({"task_type":"local_bash","task_id":"build-job"}),
    );
    result(
        "poll",
        "TaskOutput",
        "check-job",
        json!({"retrieval_status":"not_ready","task":{"task_id":"check-job","status":"running"}}),
    );
    assert!(!idle());
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    result(
        "read",
        "TaskOutput",
        "check-job",
        json!({"retrieval_status":"success","task":{"task_id":"check-job","status":"completed"}}),
    );
    assert!(idle());
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}

#[tokio::test]
async fn bash_task_id_completion_clears_the_collector_without_reopening() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    let bash = |tool: &str, task: &str| {
        r.append(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":tool,"name":"Bash","input":{"run_in_background":true,"description":"work"}}
        ]}}));
        r.append(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":tool,"content":"running"}
        ]},"toolUseResult":{"backgroundTaskId":task,"stdout":"","stderr":""}}));
    };
    bash("bash-one", "task-one");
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
    let events = format!(
        r#"<event nonce="a" kind="task-notification">{}</event>
        <event nonce="b" kind="task-notification">{}</event>"#,
        notice("missing", "task-two"),
        notice("bash-two", "task-two")
    );
    r.append(json!({"type":"attachment","attachment":{"type":"poll_events","envelopes":[events]}}));
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    bash("bash-two", "task-two");
    complete_parent(&r);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    bash("bash-one", "task-three");
    assert!(complete_parent(&r));
    bash("bash-one", "task-four");
    assert!(complete_parent(&r));
    notify(&r, "bash-one", "task-three");
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    notify(&r, "bash-one", "task-four");
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    collector::forget_for_tests(&r.session);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}
#[tokio::test]
async fn web_fetch_completed_allows_idle_cleanup_after_subagent_stop() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    r.append(json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","id":"web1","name":"Agent","input":{"subagent_type":"web-fetch",
            "description":"Fetch page title","prompt":"Read https://example.com and return its title."}}
    ]}}));
    stop(&r, "webagent").await;
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Unknown("unmatched_stop")
    );
    r.append(json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"web1","is_error":false,"content":"Example Domain"}
    ]},"toolUseResult":{"status":"completed","agentId":"webagent","totalDurationMs":2400,
        "totalTokens":1100,"totalToolUseCount":1}}));
    complete_parent(&r);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}
#[tokio::test]
async fn batched_sync_results_remain_terminal_across_collector_reads() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = named();
    for id in ["a", "b", "c"] {
        r.append(
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":"Task","input":{"description":id,"subagent_type":id}}]}}),
        );
    }
    assert_eq!(collector::observe(&r.session).children.len(), 3);
    stop(&r, "agent-a").await;
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Unknown("unmatched_stop")
    );
    r.append(
        json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"a","is_error":false},
        {"type":"tool_result","tool_use_id":"b","is_error":false},
        {"type":"tool_result","tool_use_id":"c","is_error":false},
        {"type":"tool_result","tool_use_id":"ordinary","is_error":false}]},
        "toolUseResult":{"agentId":"agent-a","totalToolUseCount":7,"totalTokens":4200,"totalDurationMs":21000}}),
    );
    complete_parent(&r);
    let done = collector::observe(&r.session);
    assert_eq!(done.children.len(), 3);
    assert!(
        done.children.iter().all(|c| c.finished == Some(true)),
        "every synchronous exact result is terminal"
    );
    assert_eq!(
        done.background,
        collector::Background::Unknown("unmatched_stop")
    );
    r.append(json!({"type":"user","message":{"content":[
        {"type":"tool_result","tool_use_id":"ordinary","is_error":false},
        {"type":"tool_result","tool_use_id":"a","is_error":false,
            "toolUseResult":{"agentId":"agent-a","totalToolUseCount":7,"totalTokens":4200,"totalDurationMs":21000}}]}}));
    complete_parent(&r);
    let done = collector::observe(&r.session);
    assert_eq!(done.children.len(), 3);
    assert!(done.children.iter().all(|c| c.finished == Some(true)));
    assert_eq!(done.background, collector::Background::Clear);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    for (tool, agent) in [("d", "agent-d"), ("e", "agent-a")] {
        r.append(json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":tool,"name":"Agent","input":{}}]}}));
        r.append(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tool}]},"toolUseResult":{"agentId":agent}}));
        complete_parent(&r);
        stop(&r, agent).await;
        assert_eq!(
            collector::observe(&r.session).background,
            collector::Background::Clear
        );
    }
    collector::forget_for_tests(&r.session);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
}
#[tokio::test]
async fn unmatched_subagent_stop_does_not_block_background_state() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let r = Rig::new();
    let channel = r.ctx.channel_id.unwrap();
    let nonce = &r.ctx.execution_nonce;
    let pending = || collector::pending_child(&r.session, channel, nonce);
    complete_parent(&r);
    stop(&r, "unmatched-child").await;
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    assert!(!pending());
    launch(&r, "live-child");
    complete_parent(&r);
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::ChildPending
    );
    assert!(pending());
    stop(&r, "live-child").await;
    assert_eq!(
        collector::observe(&r.session).background,
        collector::Background::Clear
    );
    assert!(!pending());
    collector::forget_for_tests(&r.session);
}
