use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedRecord,
};
use crate::services::discord::session_termination::http_force::Expected;
use crate::services::hosted_launch::{
    HostedLaunchCommand, HostedLaunchEndpoint, HostedLaunchOutcome, HostedLaunchRequest,
};

use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

use super::super::Node;
use super::*;

const IDENTITY: &str = "execution identity differs";
const SUCCESSOR_NONCE: &str = "successor-execution";
const MOVED_ROOT: &str = "/moved-runtime-root";

const NONCE_SWAP: &str = "UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(jsonb_set(jsonb_set(hosted_execution, '{execution_nonce}', '\"successor-execution\"'), '{source_ref,execution_nonce}', '\"successor-execution\"'), '{expected,binding_nonce}', '\"successor-execution\"'), '{location,pane_id}', '\"w2-1\"') WHERE session_key = $1";
const OWNER_MOVE: &str = "UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{owner,runtime_root}', '\"/moved-runtime-root\"'), '{source_ref,runtime_root}', '\"/moved-runtime-root\"') WHERE session_key = $1";

const EDITS: [(&str, &str, &str); 2] = [
    (NONCE_SWAP, SUCCESSOR_NONCE, ""),
    (OWNER_MOVE, hosted::EXECUTION, MOVED_ROOT),
];

fn rewrite(node: &Node, edit: &'static str, flag: Arc<AtomicBool>) -> SettlementWindowProbe {
    let (pool, key) = (node.pool.clone(), node.key.clone());
    Box::new(move || {
        Box::pin(async move {
            let done = sqlx::query(edit).bind(&key).execute(&pool).await.unwrap();
            assert_eq!(done.rows_affected(), 1);
            flag.store(true, Ordering::SeqCst);
        })
    })
}

async fn recorded_root(node: &Node, nonce: &str) -> String {
    let row = hosted::row(&node.pool, &node.key).await;
    assert_eq!(row, Some((hosted::HostedState::Bound, nonce.to_string())));
    let root =
        "SELECT hosted_execution->'owner'->>'runtime_root' FROM sessions WHERE session_key = $1";
    let root: String = sqlx::query_scalar(root)
        .bind(&node.key)
        .fetch_one(&node.pool)
        .await
        .unwrap();
    root
}

async fn runs(node: &Node, nonce: &str) {
    let turn = test_turn::active(&node.shared, channel()).await;
    let turn = turn.expect("the turn still runs");
    assert_eq!(turn.turn_nonce(), Some(nonce));
    assert!(!turn.cancelled.load(Ordering::SeqCst));
}

async fn rebind(previous: Node, rig: &hosted::P11TerminationRig, dispatch: Option<&str>) -> Node {
    previous.finish().await;
    Node::bind(rig, hosted::HostedState::Bound, dispatch).await
}

async fn forwarded(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let bearer = format!("Bearer {AUTH}");
    let headers = [
        ("authorization", bearer.as_str()),
        JSON,
        ("x-agentdesk-forwarded-by", "origin-node"),
        ("x-agentdesk-session-owner", hosted::NODE),
    ];
    let body = body.to_string();
    crate::server::routes::cancel_route_test_post(app, uri, &headers, &body).await
}

#[test]
fn e07_initial_execution_identity_is_immutable_pg() {
    let name = "e07_initial_execution_identity_is_immutable_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let mut node = Node::bind(&rig, hosted::HostedState::Bound, Some(DISPATCH)).await;
        for dispatch in [Some(DISPATCH), None] {
            for (edit, nonce, root) in EDITS {
                node = rebind(node, &rig, dispatch).await;
                node.start(51, "turn-a").await;
                test_queue::queue_original(&node.shared, channel()).await;
                let untouched = node.effects(&rig).await;
                let flag = ran();
                probe_before_selection(rewrite(&node, edit, flag.clone()));
                let (status, reply) = node.cancel().await;
                assert!(flag.load(Ordering::SeqCst));
                let refused = (StatusCode::CONFLICT, result("refused", IDENTITY));
                assert_eq!(termination(status, &reply), refused, "{dispatch:?} {reply}");
                let row = Some((hosted::HostedState::Bound, nonce.to_string()));
                assert_eq!(node.effects(&rig).await, Effects { row, ..untouched });
                let moved = recorded_root(&node, nonce).await;
                assert!(root.is_empty() || moved == root, "{moved}");
                runs(&node, "turn-a").await;
            }
        }

        node = rebind(node, &rig, Some(DISPATCH)).await;
        let owner = Some(hosted::NODE);
        node.sql(
            "UPDATE sessions SET instance_id = $2 WHERE session_key = $1",
            owner,
        )
        .await;
        node.start(51, "turn-a").await;
        let untouched = node.effects(&rig).await;
        let flag = ran();
        probe_before_selection(rewrite(&node, NONCE_SWAP, flag.clone()));
        let uri = format!("/turns/{CHANNEL}/cancel");
        let (status, reply) = forwarded(&node.app(), &uri, json!({"force": true})).await;
        assert!(
            flag.load(Ordering::SeqCst),
            "the receiver's selection was reached"
        );
        let refused = (StatusCode::CONFLICT, result("refused", IDENTITY));
        assert_eq!(termination(status, &reply), refused, "{reply}");
        let row = Some((hosted::HostedState::Bound, SUCCESSOR_NONCE.to_string()));
        assert_eq!(node.effects(&rig).await, Effects { row, ..untouched });
        runs(&node, "turn-a").await;

        node = rebind(node, &rig, None).await;
        node.start(51, "turn-a").await;
        let untouched = node.effects(&rig).await;
        let flag = ran();
        probe_before_selection(successor_takes_over(&node, flag.clone()));
        let (status, reply) = node.cancel().await;
        assert!(flag.load(Ordering::SeqCst));
        let refused = result("refused", "row changed under fence");
        assert_eq!(
            termination(status, &reply),
            (StatusCode::CONFLICT, refused),
            "{reply}"
        );
        let session = active(Some(SUCCESSOR));
        assert_eq!(
            node.effects(&rig).await,
            Effects {
                session,
                ..untouched
            }
        );
        runs(&node, "turn-b").await;

        node = rebind(node, &rig, None).await;
        node.start(51, "turn-a").await;
        let untouched = node.effects(&rig).await;
        let (flag, launched) = (ran(), Arc::new(Mutex::new(None)));
        probe_before_selection(successor_launched(&node, flag.clone(), launched.clone()));
        let (status, reply) = node.cancel().await;
        assert!(flag.load(Ordering::SeqCst));
        let b = launched.lock().unwrap().take().expect("B launched");
        assert_ne!(b, hosted::EXECUTION);
        let refused = (StatusCode::CONFLICT, result("refused", IDENTITY));
        assert_eq!(termination(status, &reply), refused, "{reply}");
        let row = Some((hosted::HostedState::Bound, b));
        let after = node.effects(&rig).await;
        let kept = Effects {
            row,
            held: false,
            ..untouched
        };
        assert_eq!((after.closes(), after), (0, kept));
        runs(&node, "turn-b").await;
        node.finish().await;
    });
}

#[test]
fn e08_initial_execution_identity_is_immutable_pg() {
    let name = "e08_initial_execution_identity_is_immutable_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let undispatched = "UPDATE sessions SET active_dispatch_id = $2 WHERE session_key = $1";
        let mut node = Node::bind_e08(&rig, hosted::HostedState::Bound).await;
        for dispatch in [Some(DISPATCH), None] {
            for (edit, nonce, root) in EDITS {
                node = Node::again_e08(node, &rig).await;
                node.sql(undispatched, dispatch).await;
                node.start(51, "turn-a").await;
                let untouched = node.killed(&rig).await;
                let flag = ran();
                probe_before_selection(rewrite(&node, edit, flag.clone()));
                let (status, reply) = node.kill().await;
                assert!(flag.load(Ordering::SeqCst));
                let refused = (StatusCode::CONFLICT, result("refused", IDENTITY));
                let answered = (status, reply["termination"].clone());
                assert_eq!(answered, refused, "{dispatch:?} {reply}");
                let row = Some((hosted::HostedState::Bound, nonce.to_string()));
                assert_eq!(node.killed(&rig).await, Killed { row, ..untouched });
                let moved = recorded_root(&node, nonce).await;
                assert!(root.is_empty() || moved == root, "{moved}");
                runs(&node, "turn-a").await;
            }
        }

        node = Node::again_e08(node, &rig).await;
        let owner = Some(hosted::NODE);
        node.sql(
            "UPDATE sessions SET instance_id = $2 WHERE session_key = $1",
            owner,
        )
        .await;
        node.start(51, "turn-a").await;
        let untouched = node.killed(&rig).await;
        let flag = ran();
        probe_before_selection(rewrite(&node, NONCE_SWAP, flag.clone()));
        let body = json!({"retry": true, "reason": "e08 test"});
        let (status, reply) = forwarded(&node.app_on(hosted::NODE), &path(&node.key), body).await;
        assert!(
            flag.load(Ordering::SeqCst),
            "the receiver's selection was reached"
        );
        let refused = (StatusCode::CONFLICT, result("refused", IDENTITY));
        assert_eq!((status, reply["termination"].clone()), refused, "{reply}");
        let row = Some((hosted::HostedState::Bound, SUCCESSOR_NONCE.to_string()));
        assert_eq!(node.killed(&rig).await, Killed { row, ..untouched });
        runs(&node, "turn-a").await;

        node = Node::again_e08(node, &rig).await;
        node.sql(undispatched, None).await;
        node.start(51, "turn-a").await;
        let untouched = node.killed(&rig).await;
        let flag = ran();
        probe_before_selection(successor_takes_over(&node, flag.clone()));
        let (status, reply) = node.kill().await;
        assert!(flag.load(Ordering::SeqCst));
        let refused = result("refused", "row changed under fence");
        let answered = (status, reply["termination"].clone());
        assert_eq!(answered, (StatusCode::CONFLICT, refused), "{reply}");
        let session = kept("turn_active", Some(SUCCESSOR));
        assert_eq!(
            node.killed(&rig).await,
            Killed {
                session,
                ..untouched
            }
        );
        runs(&node, "turn-b").await;
        node.finish().await;
    });
}

#[test]
fn agy_http_forced_cancel_retires_only_selected_execution_pg() {
    agy_http_force(
        "agy_http_forced_cancel_retires_only_selected_execution_pg",
        false,
    );
}

#[test]
fn agy_http_force_kill_retires_only_selected_execution_pg() {
    agy_http_force(
        "agy_http_force_kill_retires_only_selected_execution_pg",
        true,
    );
}

fn agy_http_force(name: &str, kill: bool) {
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let node = Node::bind_for(
            &rig,
            Some(hosted::HostedState::Bound),
            None,
            &ProviderKind::Antigravity,
        ).await;
        node.sql("UPDATE sessions SET claude_session_id = $2 WHERE session_key = $1", Some("agy-selector")).await;
        let before = node.killed(&rig).await;
        let original_root = recorded_root(&node, hosted::EXECUTION).await;
        let flag = ran();
        probe_before_selection(rewrite(&node, OWNER_MOVE, flag.clone()));
        let (status, reply) = if kill { node.kill().await } else { node.cancel().await };
        let answered = if kill {
            (status, reply["termination"].clone())
        } else {
            termination(status, &reply)
        };
        assert_eq!(answered, (StatusCode::CONFLICT, result("refused", IDENTITY)), "{reply}");
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!(node.killed(&rig).await, before);
        assert_eq!(recorded_root(&node, hosted::EXECUTION).await, MOVED_ROOT);
        node.sql("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{owner,runtime_root}', to_jsonb($2::text)), '{source_ref,runtime_root}', to_jsonb($2::text)) WHERE session_key = $1", Some(&original_root)).await;
        let (status, reply) = if kill { node.kill().await } else { node.cancel().await };
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["lifecycle_path"], "hosted-terminate", "{reply}");
        assert_eq!(reply["tmux_killed"], false, "{reply}");
        let after = node.killed(&rig).await;
        assert_eq!(after.closes(), before.closes() + 1);
        assert_eq!(after.row, Some((hosted::HostedState::Retired, hosted::EXECUTION.into())));
        assert_eq!(after.session.0, "disconnected");
        assert_eq!(after.session.2.as_deref(), kill.then_some("agy-selector"));
        node.finish().await;
    });
}

pub(crate) fn unbound(rig: &hosted::P11TerminationRig, node: &Node) -> Expected {
    let owner = rig.record(&node.shared.token_hash, &node.key).owner;
    Expected {
        owner,
        dispatch: None,
        captured_dispatch: true,
    }
}

async fn observed(pool: &sqlx::PgPool, key: &str) -> (HostedObservation, HostedExecution) {
    let lookup =
        hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await;
    let HostedLookup::Found(observed) = lookup else {
        panic!("{lookup:?}");
    };
    let HostedRecord::Known(record) = observed.record.clone() else {
        panic!("{observed:?}");
    };
    (observed, *record)
}

fn successor_launched(
    node: &Node,
    flag: Arc<AtomicBool>,
    launched: Arc<Mutex<Option<String>>>,
) -> SettlementWindowProbe {
    let (shared, pool, key, app) = (
        node.shared.clone(),
        node.pool.clone(),
        node.key.clone(),
        node.app(),
    );
    Box::new(move || {
        Box::pin(async move {
            let a = test_turn::active(&shared, channel()).await.unwrap();
            test_turn::finish_naturally(&shared, channel(), 51, "turn-a", &a).await;
            let (row, record) = observed(&pool, &key).await;
            let (owner, nonce) = (&record.owner, &record.execution_nonce);
            let retired = hosted_execution::retire_pg(&pool, &row, owner, nonce).await;
            assert_eq!(retired, Ok(HostedCasOutcome::Written));
            let b = launch_successor(&pool, &record).await;
            let (row, _) = observed(&pool, &key).await;
            let bound = hosted_execution::bind_pg(&pool, &row, owner, &b).await;
            assert_eq!(bound, Ok(HostedCasOutcome::Written));
            let marker = json!({"session_key": key, "status": "turn_active", "provider": "claude",
                "channel_id": CHANNEL.to_string(), "turn_start_nonce": "turn-b"});
            let bearer = format!("Bearer {AUTH}");
            let headers = [("authorization", bearer.as_str()), JSON];
            let uri = "/dispatched-sessions/webhook";
            let post = crate::server::routes::cancel_route_test_post;
            let (status, reply) = post(&app, uri, &headers, &marker.to_string()).await;
            assert!(status.is_success(), "{status}: {reply}");
            test_turn::start(&shared, channel(), 61, "turn-b").await;
            *launched.lock().unwrap() = Some(b);
            flag.store(true, Ordering::SeqCst);
        })
    })
}

async fn launch_successor(pool: &sqlx::PgPool, a: &HostedExecution) -> String {
    let location = a.location.as_ref().expect("a recorded pane");
    let endpoint = HostedLaunchEndpoint {
        execution_node: location.execution_node.clone(),
        config_key: location.endpoint_config_key.clone(),
        socket_addr: location.socket_addr.clone(),
        session_name: location.named_session.clone(),
    };
    let owner = a.owner.clone();
    let cwd = crate::config::runtime_root().unwrap().join("successor-cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let session_for_launch = session.clone();
    let prepare = move |prepared: &PreparedIncarnation| {
        let config = crate::services::claude_tui::session::ClaudeTuiLaunchConfig {
            tmux_session_name: prepared.context.tmux_session.clone(),
            working_dir: cwd.clone(),
            claude_bin: crate::services::claude_command::ClaudeBinary::from_fixture_path(
                "/usr/local/bin/claude",
            ),
            agentdesk_exe: std::path::PathBuf::from("/usr/local/bin/agentdesk"),
            hook_endpoint: "http://127.0.0.1:1".into(),
            session_id: session.clone(),
            system_prompt: None,
            model: None,
            resume: false,
        };
        let files = crate::services::claude_tui::session::prepare_claude_tui_launch(&config)?;
        Ok(HostedLaunchCommand {
            cwd: cwd.clone(),
            command: format!("bash {}", files.launch_script_path.display()),
        })
    };
    let launch = HostedLaunchRequest {
        child: None,
        endpoint: Some(endpoint),
        owner,
        channel_id: Some(CHANNEL),
        expected_native_session_id: Some(session_for_launch),
        resume: false,
        provider_root: None,
        resume_start: None,
    };
    let outcome = crate::services::session_host::hosted_turn_launch::tests::start_session(
        pool, launch, prepare, None,
    )
    .await;
    let Ok(HostedLaunchOutcome::Launched {
        execution_nonce, ..
    }) = outcome
    else {
        panic!("{outcome:?}");
    };
    execution_nonce
}

#[path = "http_force_forward_tests.rs"]
mod forward;
