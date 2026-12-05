//! The policy receipt's lock-held transitions: which fresh rows admit, ack and clear, what a stale
//! write keeps, and that an unknown or old-format receipt is never read as a known one.
use super::*;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::discord::inflight::{self};
const CHANNEL: u64 = 1_479_671_301_387_190_000;
const NONCE: &str = "nonce-before-start";
const ADMITTED: u64 = 5;

/// A change applied to a row.
type Edit = fn(&mut InflightTurnState);

/// A bridge turn's row saved under a fresh test root.
struct Fixture {
    _root: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
    row: InflightTurnState,
}

impl Fixture {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(shape: impl FnOnce(&mut InflightTurnState)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            CHANNEL,
            None,
            1,
            2,
            3,
            "cold input".into(),
            None,
            Some("AgentDesk-claude-before-start".into()),
            None,
            None,
            0,
        );
        row.turn_nonce = Some(NONCE.into());
        row.born_generation = 4;
        shape(&mut row);
        if row.herdr_before_start_stop.is_some() {
            let root = inflight::inflight_runtime_root().unwrap();
            let path = inflight::inflight_state_path(&root, &ProviderKind::Claude, CHANNEL);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, serde_json::to_vec_pretty(&row).unwrap()).unwrap();
        } else {
            inflight::save_inflight_state(&row).unwrap();
        }
        let row = inflight::load_inflight_state(&ProviderKind::Claude, CHANNEL).unwrap();
        Self {
            _root: root,
            _env: env,
            row,
        }
    }

    fn path(&self) -> std::path::PathBuf {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            CHANNEL,
        )
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.path()).ok()
    }

    fn durable(&self) -> Option<InflightTurnState> {
        inflight::load_inflight_state(&ProviderKind::Claude, CHANNEL)
    }

    /// Rewrites the durable row in place, keeping its save generation.
    fn overwrite(&self, row: &InflightTurnState) {
        std::fs::write(self.path(), serde_json::to_vec(row).unwrap()).unwrap();
    }

    fn receipt(&self) -> Option<BeforeStartReceipt> {
        self.durable()?.herdr_before_start_stop
    }
}

async fn admit(row: &InflightTurnState, basis: CloseBasis) -> Option<InflightTurnState> {
    row.admit_before_start_receipt(NONCE, basis, ADMITTED).await
}

fn edited() -> Result<ReplaceLongMessageOutcome, String> {
    Ok(ReplaceLongMessageOutcome::EditedOriginal)
}

fn pending() -> BeforeStartReceipt {
    BeforeStartReceipt(serde_json::json!({
        "protocol": PROTOCOL, "kind": KIND, "turn_nonce": NONCE,
        "admitted_generation": ADMITTED, "basis": "no_attempt", "notice": PENDING,
    }))
}
fn changed_receipt(key: &str, value: serde_json::Value) -> BeforeStartReceipt {
    let mut receipt = pending();
    receipt.0[key] = value;
    receipt
}

/// A receipt write that fails before or at publication leaves the row as it was.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_receipt_write_publishes_nothing() {
    for rename in [false, true] {
        let fixture = Fixture::new();
        let before = fixture.bytes();
        InflightTurnState::arm_before_start_receipt_fault(CHANNEL, rename);
        assert!(
            admit(&fixture.row, CloseBasis::NoAttempt).await.is_none(),
            "rename={rename}"
        );
        assert!(
            InflightTurnState::before_start_receipt_faults_consumed(CHANNEL),
            "rename={rename} ran on the write path"
        );
        assert_eq!(fixture.bytes(), before, "rename={rename}");
    }
}

/// The ack needs a shown notice and the same admission on the fresh row; it is idempotent.
#[tokio::test(flavor = "current_thread")]
async fn the_ack_needs_a_shown_notice_and_the_same_admission() {
    let fixture = Fixture::new();
    let admitted = admit(&fixture.row, CloseBasis::NoAttempt).await.unwrap();
    let partial = Ok(ReplaceLongMessageOutcome::PartialContinuationFailure {
        sent_chunks: 1,
        total_chunks: 2,
        failed_chunk_index: 1,
        sent_continuation_message_ids: Vec::new(),
        cleanup_errors: Vec::new(),
        error: "second chunk".into(),
    });
    for sent in [Err("send failed".to_string()), partial] {
        assert!(admitted.ack_before_start_notice(&sent).await.is_none());
        assert_eq!(fixture.receipt(), Some(pending()));
    }
    let fallback = Ok(ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
        edit_error: "gone".into(),
        replacement_anchor: None,
    });
    let acked = admitted.ack_before_start_notice(&fallback).await.unwrap();
    let durable = fixture.durable().unwrap();
    assert_eq!(
        durable.herdr_before_start_stop.as_ref().unwrap().0["notice"],
        DELIVERED
    );
    assert_eq!(acked.save_generation, durable.save_generation);
    let again = admitted.ack_before_start_notice(&edited()).await.unwrap();
    assert_eq!(again.save_generation, durable.save_generation, "no rewrite");
    let conflicts: [(&str, Edit); 3] = [
        ("other admission", |row| {
            row.herdr_before_start_stop = Some(changed_receipt(
                "admitted_generation",
                (ADMITTED + 1).into(),
            ))
        }),
        ("no receipt", |row| row.herdr_before_start_stop = None),
        ("native terminal", |row| {
            row.tui_terminal_kind =
                Some(crate::services::agent_protocol::NativeTerminalKind::Aborted)
        }),
    ];
    for (case, change) in conflicts {
        let mut fresh = fixture.row.clone();
        fresh.herdr_before_start_stop = Some(pending());
        change(&mut fresh);
        fixture.overwrite(&fresh);
        let before = fixture.bytes();
        assert!(
            admitted.ack_before_start_notice(&edited()).await.is_none(),
            "{case}"
        );
        assert_eq!(fixture.bytes(), before, "{case}");
    }
}

/// Restart's clear re-reads the row under its lock: only the snapshot's exact delivered receipt
/// row, admitted and born before this process, is removed.
#[test]
fn restart_clear_rechecks_the_delivered_receipt_under_its_lock() {
    const CURRENT: u64 = 9;
    let fixture = Fixture::with(|row| {
        row.herdr_before_start_stop = Some(changed_receipt("notice", DELIVERED.into()))
    });
    let snapshot = fixture.row.clone();
    let changes: [(&str, Edit); 12] = [
        ("receipt removed", |row| row.herdr_before_start_stop = None),
        ("notice pending", |row| {
            row.herdr_before_start_stop.as_mut().unwrap().0["notice"] = PENDING.into()
        }),
        ("receipt replaced", |row| {
            row.herdr_before_start_stop.as_mut().unwrap().0["admitted_generation"] =
                (ADMITTED - 1).into()
        }),
        ("unknown notice", |row| {
            row.herdr_before_start_stop.as_mut().unwrap().0["notice"] = "shown_v2".into()
        }),
        ("save generation", |row| row.save_generation += 1),
        ("nonce", |row| row.turn_nonce = Some("other".into())),
        ("anchor", |row| row.current_msg_id += 1),
        ("planned restart", |row| {
            row.restart_mode = Some(InflightRestartMode::DrainRestart)
        }),
        ("rebind origin", |row| row.rebind_origin = true),
        ("native terminal", |row| {
            row.tui_terminal_kind =
                Some(crate::services::agent_protocol::NativeTerminalKind::Aborted)
        }),
        ("delivered body", |row| {
            row.terminal_delivery_committed = true
        }),
        ("born now", |row| row.born_generation = CURRENT),
    ];
    for (case, change) in changes {
        let mut fresh = snapshot.clone();
        change(&mut fresh);
        fixture.overwrite(&fresh);
        let before = fixture.bytes();
        let outcome = snapshot.clear_before_start_receipt(CURRENT);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "{case}");
        assert_eq!(fixture.bytes(), before, "{case}");
    }
    fixture.overwrite(&snapshot);
    for current in [ADMITTED, ADMITTED - 1] {
        let outcome = snapshot.clear_before_start_receipt(current);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "{current}");
    }
    let outcome = snapshot.clear_before_start_receipt(CURRENT);
    assert_eq!(outcome, inflight::GuardedClearOutcome::Cleared);
    assert!(fixture.durable().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn admission_refuses_a_fresh_zero_anchor_without_minting() {
    let fixture = Fixture::new();
    assert!(inflight::clear_current_msg_if_matches(
        &ProviderKind::Claude,
        CHANNEL,
        fixture.row.current_msg_id,
        fixture.row.tmux_session_name.as_deref(),
    ));
    let before = fixture.bytes();
    assert_eq!(fixture.durable().unwrap().current_msg_id, 0);
    assert!(admit(&fixture.row, CloseBasis::NoAttempt).await.is_none());
    assert_eq!(fixture.bytes(), before);
    assert!(fixture.receipt().is_none());
    inflight::save_inflight_state(&fixture.row).unwrap();
    let admitted = admit(&fixture.row, CloseBasis::NoAttempt).await.unwrap();
    assert_eq!(admitted.current_msg_id, fixture.row.current_msg_id);
    assert_eq!(fixture.receipt(), Some(pending()));
}
