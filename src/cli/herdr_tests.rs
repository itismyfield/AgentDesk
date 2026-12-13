//! `agentdesk herdr` against a PG row and an in-process Herdr server: retire only on a read that
//! shows the execution ended, its hold released only after the nonce CAS, and a read-only status.
#![cfg(unix)]

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::PgPool;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState, LIVE, SourceRef,
    list_local_herdr_rows_pg, retire_pg,
};
use crate::services::claude::herdr_turn::HoldRelease;
use crate::services::session_host::PaneReading;
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, KEY, NODE, PANE, PROVIDER, SESSION, SHELL,
};

const CHANNEL: &str = "900000000084785000";
const TOKEN: &str = "discord_0123456789abcdef";
const NONCE: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

/// A Bound execution of `NONCE` on the rig's pane, its row on PG and this node's endpoint.
struct Node {
    rt: tokio::runtime::Runtime,
    db: Option<crate::db::test_postgres_db::TestPostgresDb>,
    pool: PgPool,
    rig: HerdrRig,
    context: PathBuf,
    _guards: Vec<Box<dyn Any>>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Node {
    fn new(tag: &str) -> Self {
        Self::with(tag, bound)
    }

    /// The execution `record` builds on the rig, in place of the Bound one.
    fn with(tag: &str, record: fn(&HerdrRig, &str) -> HostedExecution) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let rig = HerdrRig::start();
        let guards: Vec<Box<dyn Any>> = vec![
            Box::new(rig.registry_on_this_thread()),
            Box::new(crate::config::session_hosts::force_for_test(
                Some(NODE),
                &[],
            )),
        ];
        let record = record(&rig, tag);
        let (db, pool) = rt.block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                       discord_token_hash, channel_id, hosted_execution)
                 VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(format!(
                "claude/{TOKEN}/{NODE}:{}",
                record.owner.logical_key
            ))
            .bind(TOKEN)
            .bind(CHANNEL)
            .bind(serde_json::to_value(&record).unwrap())
            .execute(&pool)
            .await
            .unwrap();
            (db, pool)
        });
        let context = rig.context(NONCE);
        rig.run_provider(&context, false);
        rig.show_panes(&[PANE]);
        Self {
            rt,
            db: Some(db),
            pool,
            rig,
            context,
            _guards: guards,
            _root: root,
        }
    }

    fn row(&self) -> Option<Value> {
        self.rt.block_on(async {
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
                .bind(CHANNEL)
                .fetch_one(&self.pool)
                .await
                .unwrap()
        })
    }

    fn state(&self) -> Option<HostedState> {
        match HostedRecord::decode(self.row().as_ref()) {
            HostedRecord::Known(record) => Some(record.state),
            _ => None,
        }
    }

    fn retire(&self) -> Result<Retired, RetireRefusal> {
        let channel = CHANNEL.parse().unwrap();
        self.rt.block_on(retire(&self.pool, channel))
    }

    /// Only snapshots and process reads reached the server: nothing was written, closed or killed.
    fn wrote_nothing(&self) -> bool {
        self.rig.requests().iter().all(|request| {
            let method = request["method"].as_str().unwrap_or("");
            matches!(method, "session.snapshot" | "pane.process_info")
        })
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let (db, pool) = (self.db.take().unwrap(), self.pool.clone());
        self.rt.block_on(async {
            pool.close().await;
            db.drop().await;
        });
    }
}

fn bound(rig: &HerdrRig, tag: &str) -> HostedExecution {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: TOKEN.into(),
        channel_id: CHANNEL.into(),
        logical_key: format!("AgentDesk-claude-p9c-{tag}"),
        owner_node: NODE.into(),
        runtime_root: "/adk/runtime".into(),
    };
    HostedExecution {
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: NONCE.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(NONCE)),
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    }
}

/// A Pending execution whose pane is recorded but whose launch evidence never came.
fn unproven(rig: &HerdrRig, tag: &str) -> HostedExecution {
    HostedExecution {
        state: HostedState::Pending,
        expected: None,
        ..bound(rig, tag)
    }
}

fn retired(now: bool) -> Result<Retired, RetireRefusal> {
    Ok(Retired {
        nonce: NONCE.into(),
        now,
        hold: HoldRelease::Released,
    })
}

fn hold_of(nonce: &str) -> PathBuf {
    let root = crate::config::runtime_root().unwrap();
    root.join("runtime/herdr_input_holds").join(nonce)
}

/// What an unclear prompt leaves for `nonce`: the hold, recording only its time.
fn hold(nonce: &str) -> String {
    let at = "2026-10-05T07:00:00+00:00";
    std::fs::create_dir_all(hold_of(nonce).parent().unwrap()).unwrap();
    std::fs::write(hold_of(nonce), at).unwrap();
    at.to_string()
}

// T-R3: anything but a read showing the execution ended leaves the row and holds as they were; a
// pane gone from a complete snapshot retires it and releases its own hold only, once.
#[test]
fn t_r3_retire_needs_a_read_that_shows_the_execution_ended_pg() {
    let node = Node::new("retire");
    hold(NONCE);
    hold(OTHER);
    let row = node.row();
    let unchanged = |label: &str| {
        assert_eq!(node.row(), row, "{label}: row");
        assert!(
            hold_of(NONCE).exists() && hold_of(OTHER).exists(),
            "{label}: holds"
        );
    };

    assert_eq!(node.retire(), Err(RetireRefusal::ProviderRunning));
    unchanged("provider running");

    node.rig.answer("session.snapshot", json!({"type": "ok"}));
    let refused = node.retire();
    assert!(
        matches!(refused, Err(RetireRefusal::Unproven(_))),
        "{refused:?}"
    );
    unchanged("off-contract snapshot");

    // The recorded root pid now names another process, so it is not proven gone.
    node.rig.show_panes(&[PANE]);
    node.rig.restart_shell(&node.context);
    node.rig.foreground(&[SHELL]);
    node.rig.exists(SHELL, true);
    node.rig.exists(PROVIDER, false);
    assert_eq!(
        node.retire(),
        Err(RetireRefusal::Unproven("root shell replaced"))
    );
    unchanged("root shell replaced");

    node.rig.show_panes(&["w1-9"]);
    assert_eq!(node.retire(), retired(true));
    assert_eq!(node.state(), Some(HostedState::Retired));
    assert!(!hold_of(NONCE).exists(), "the retired execution's hold");
    assert!(hold_of(OTHER).exists(), "another execution's hold");

    let retired_row = node.row();
    assert!(matches!(node.retire(), Err(RetireRefusal::NoRow(_))));
    assert_eq!(node.row(), retired_row);
    assert!(hold_of(OTHER).exists());
    assert!(node.wrote_nothing());
}

// A provider that exited leaves the recorded root shell alone in the pane: that retires too.
#[test]
fn a_lone_recorded_root_shell_retires_its_execution_pg() {
    let node = Node::new("exited");
    hold(NONCE);
    node.rig.foreground(&[SHELL]);
    assert_eq!(node.retire(), retired(true));
    assert_eq!(node.state(), Some(HostedState::Retired));
    assert!(!hold_of(NONCE).exists());
    assert!(node.wrote_nothing());
}

// A restarted server restored the pane as another shell alone: status reads no process, and
// retire waits until both recorded processes are proven gone, then releases only its own hold.
#[test]
fn retire_root_replaced_both_absent_pg() {
    let node = Node::new("restored");
    hold(NONCE);
    hold(OTHER);
    let row = node.row();
    node.rig.restore_as_new_shell(&node.context);
    node.rig.exists(SHELL, false);
    node.rig.exists(PROVIDER, true);
    let shown = node.rt.block_on(status(&node.pool)).unwrap();
    assert_eq!(shown["executions"][0]["pane"], "root_replaced");
    assert_eq!(node.rig.exists_reads(), 0, "status reads no process");
    let alive = Err(RetireRefusal::Unproven("root shell replaced"));
    assert_eq!(node.retire(), alive, "the recorded provider lives");
    assert_eq!(node.row(), row);
    assert!(hold_of(NONCE).exists() && hold_of(OTHER).exists());

    node.rig.exists(PROVIDER, false);
    assert_eq!(node.retire(), retired(true));
    assert_eq!(node.state(), Some(HostedState::Retired));
    assert!(!hold_of(NONCE).exists(), "the retired execution's hold");
    assert!(hold_of(OTHER).exists(), "another execution's hold");
    assert!(node.wrote_nothing());
}

// The row changed between the read and the CAS: the retire is refused and the hold stays.
#[test]
fn a_retire_whose_cas_fails_keeps_the_hold_pg() {
    let node = Node::new("stale");
    hold(NONCE);
    let rows = node
        .rt
        .block_on(list_local_herdr_rows_pg(&node.pool, NODE, LIVE))
        .unwrap();
    let HostedRecord::Known(record) = &rows[0].record else {
        panic!("{rows:?}");
    };
    let fresh = rows[0].clone();
    let owner = record.owner.clone();
    node.rt
        .block_on(retire_pg(&node.pool, &fresh, &owner, NONCE))
        .unwrap();
    let after = node.row();
    let refused = node.rt.block_on(retire_on_reading(
        &node.pool,
        &rows[0],
        record,
        &PaneReading::Missing,
        true,
    ));
    assert!(
        matches!(refused, Err(RetireRefusal::Changed(_))),
        "{refused:?}"
    );
    assert!(hold_of(NONCE).exists(), "a failed CAS keeps the hold");
    assert_eq!(node.row(), after);
}

// Status shows each row's pane as read and every hold by nonce and time, without a path, and
// changes nothing.
#[test]
fn status_shows_rows_panes_and_holds_without_paths_pg() {
    let channel = CHANNEL.parse::<u64>().unwrap();
    assert_ne!(channel, RACE_CHANNEL);
    assert_eq!(channel / 1_000_000, 900_000_000_084);
    assert_eq!(RACE_CHANNEL / 1_000_000, 900_000_000_084);
    let node = Node::new("status");
    let (at, other_at) = (hold(NONCE), hold(OTHER));
    let row = node.row();
    let status = node.rt.block_on(status(&node.pool)).unwrap();
    let expected = json!({
        "executions": [{"channel": CHANNEL, "provider": "claude", "state": "bound",
            "nonce": NONCE, "launch_evidence": "recorded", "pane": "provider_running",
            "input_hold": {"recorded_at": at}}],
        "other_input_holds": [{"nonce": OTHER, "recorded_at": other_at}],
    });
    assert_eq!(status, expected);
    let text = status.to_string();
    let root = crate::config::runtime_root().unwrap();
    assert!(!text.contains(&*root.to_string_lossy()));
    assert!(!text.contains(&*node.rig.socket().to_string_lossy()));
    assert_eq!(node.row(), row);
    assert!(hold_of(NONCE).exists() && hold_of(OTHER).exists());
    assert!(node.wrote_nothing());
}

// A launch that recorded its pane but no evidence is still read: a complete snapshot without the
// pane retires it and releases its own hold only.
#[test]
fn an_execution_without_launch_evidence_retires_once_a_snapshot_lacks_its_pane_pg() {
    let node = Node::with("unproven-gone", unproven);
    hold(NONCE);
    hold(OTHER);
    node.rig.show_panes(&["w1-9"]);
    let result = node.retire();
    assert_eq!(node.state(), Some(HostedState::Retired), "{result:?}");
    assert!(!hold_of(NONCE).exists(), "the retired execution's hold");
    assert!(hold_of(OTHER).exists(), "another execution's hold");
    assert_eq!(result, retired(true));
    assert!(node.wrote_nothing());
}

// Without launch evidence nothing proves a lone shell is the launch's own, so only a missing pane
// retires: a running provider, a lone shell, an unreadable or incomplete snapshot keep everything.
#[test]
fn an_execution_without_launch_evidence_keeps_its_row_while_its_pane_may_run_pg() {
    let node = Node::with("unproven-present", unproven);
    hold(NONCE);
    hold(OTHER);
    let row = node.row();
    let refused = |label: &str| {
        let refused = node.retire();
        assert_eq!(node.row(), row, "{label}: row {refused:?}");
        let holds = hold_of(NONCE).exists() && hold_of(OTHER).exists();
        assert!(holds, "{label}: holds");
        refused
    };
    assert_eq!(refused("running"), Err(RetireRefusal::ProviderRunning));
    node.rig.foreground(&[SHELL]);
    let lone = Err(RetireRefusal::Unproven("no recorded root shell"));
    assert_eq!(refused("lone shell"), lone);
    node.rig.answer("session.snapshot", json!({"type": "ok"}));
    let unproven = refused("off-contract snapshot");
    assert!(matches!(unproven, Err(RetireRefusal::Unproven(_))));
    node.rig.show_panes(&["w1-9"]);
    node.rig.serve_as(&[7, 8, 7]);
    let unproven = refused("another server's snapshot");
    assert!(matches!(unproven, Err(RetireRefusal::Unproven(_))));
    assert!(node.wrote_nothing());
}

// A hold the retire could not remove is reported as left, shown under its retired row, and
// removed by the next retire, which changes nothing else.
#[test]
fn a_hold_a_retire_left_is_shown_and_removed_by_the_next_retire_pg() {
    let node = Node::new("left");
    std::fs::create_dir_all(hold_of(NONCE).join("stuck")).unwrap();
    node.rig.show_panes(&["w1-9"]);
    let first = node.retire().unwrap();
    assert_eq!(node.state(), Some(HostedState::Retired));
    assert!(hold_of(NONCE).exists());
    assert!(matches!(first.hold, HoldRelease::Kept(_)), "{first:?}");
    let shown = node.rt.block_on(status(&node.pool)).unwrap();
    let left = json!([{"channel": CHANNEL, "provider": "claude", "state": "retired",
        "nonce": NONCE, "input_hold": {"recorded_at": null}}]);
    assert_eq!(shown["executions"], left);

    std::fs::remove_dir_all(hold_of(NONCE)).unwrap();
    hold(NONCE);
    hold(OTHER);
    let row = node.row();
    let again = node.retire();
    assert!(!hold_of(NONCE).exists(), "the hold left behind");
    assert!(hold_of(OTHER).exists());
    assert_eq!(node.row(), row);
    assert_eq!(again, retired(false));
    assert!(matches!(node.retire(), Err(RetireRefusal::NoRow(_))));
    assert!(node.wrote_nothing());
}

const RACE_CHANNEL: u64 = 900_000_000_084_794_002;

// A manual retire inside the close-to-CAS window on the real CLI path: the service reports the
// stale CAS and settles nothing, and the captured turn waits for the operator's lease release.
#[test]
fn m2t_u9_manual_retire_inside_the_terminate_cas_window_pg() {
    use crate::services::discord::herdr_terminate::{
        OperatorTerminate, TerminationResult, terminate_explicit_herdr_for_test, test_turn,
    };
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
    use crate::services::discord::turn_lease;
    let path = concat!(
        module_path!(),
        "::m2t_u9_manual_retire_inside_the_terminate_cas_window_pg"
    );
    if !herdr::in_child(path, RACE_CHANNEL) {
        return;
    }
    let rig = herdr::P11TerminationRig::boot(RACE_CHANNEL);
    let install = rig.thread_installer();
    install();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap();
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let host = crate::services::platform::hostname_short();
        // The runtime token hash `make_shared_data_for_tests` gives its shared state.
        let token_hash = "test-token-hash".to_string();
        let session_key = format!("claude/{token_hash}/{host}:AgentDesk-claude-p11-race");
        let state = herdr::HostedState::Bound;
        let switches = rig.bind(&pool, &token_hash, &session_key, state).await;
        let channel = serenity::model::id::ChannelId::new(RACE_CHANNEL);
        let token = test_turn::start(&shared, channel, 51, "turn-a").await;

        let pause = rig.pause_end_check();
        let (arrived, release) = (pause.arrived, pause.release);
        let manual = async {
            arrived.await.expect("the service reached its end check");
            let manual = retire(&pool, RACE_CHANNEL).await;
            release.send(()).unwrap();
            manual
        };
        let request = OperatorTerminate {
            session_key: session_key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        };
        let service = terminate_explicit_herdr_for_test(request, shared.clone(), &pool);
        let (result, manual) = tokio::join!(service, manual);
        let won = Retired {
            nonce: herdr::EXECUTION.into(),
            now: true,
            hold: HoldRelease::Released,
        };
        assert_eq!(manual, Ok(won), "the manual retire won the CAS");
        assert_eq!(
            result,
            TerminationResult::Indeterminate("retire CAS stale".into())
        );
        // The service's close is the one write; the manual retire only read the pane.
        let writes = rig.writes();
        assert!(
            matches!(writes.as_slice(), [(_, pane)] if pane == "w1-1"),
            "{writes:?}"
        );
        let row = herdr::row(&pool, &session_key).await;
        assert_eq!(
            row,
            Some((herdr::HostedState::Retired, herdr::EXECUTION.into()))
        );
        assert!(!herdr::held(), "the manual retire released the hold");
        // Nothing settled the captured turn: it still holds the channel.
        let active = test_turn::active(&shared, channel).await;
        assert!(active.is_some_and(|active| Arc::ptr_eq(&active, &token)));
        assert_eq!(
            test_turn::inflight(channel),
            Some((51, Some("turn-a".into())))
        );

        // The operator's lease release is the recovery: it ends exactly that turn.
        let registry = crate::services::discord::health::HealthRegistry::new();
        registry.register("claude".into(), shared.clone()).await;
        let provider = crate::services::provider::ProviderKind::Claude;
        let lease = turn_lease::inspect(&registry, &provider, channel).await;
        let lease = lease.expect("the lease is inspectable").expect("a lease");
        let request = turn_lease::ReleaseRequest {
            expected: lease,
            reason: "terminate raced a manual retire".into(),
        };
        let released = turn_lease::release(&registry, request).await.unwrap();
        assert_eq!(released["status"], "operator_released", "{released}");
        assert!(test_turn::active(&shared, channel).await.is_none());
        assert_eq!(test_turn::inflight(channel), None);
        assert!(!token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(rig.writes().len(), 1, "the release writes nothing to Herdr");
        drop(switches);
        pool.close().await;
        db.drop().await;
    });
}
