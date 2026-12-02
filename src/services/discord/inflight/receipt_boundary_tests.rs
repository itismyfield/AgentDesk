use super::stale_read_test_support::{FIXED_NOW, GUARD_READS};
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;

const CHANNEL: u64 = 1_479_671_301_387_250_000;
const FIELD: &str = "herdr_before_start_stop";

async fn pg() -> (TestPostgresDb, sqlx::PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    (db, pool)
}

struct Fixture {
    _root: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
    row: InflightTurnState,
    dir: PathBuf,
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        HERDR_SETTLEMENT_OVERRIDE.set(false);
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let dir = inflight_runtime_root().unwrap();
        let path = inflight_state_path(&dir, &ProviderKind::Claude, CHANNEL);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            CHANNEL,
            None,
            7,
            11,
            12,
            "relay".into(),
            Some("session".into()),
            None,
            Some("/tmp/relay".into()),
            None,
            0,
        );
        row.turn_nonce = Some("receipt-boundary".into());
        row.started_at = "2000-01-01 00:00:00".into();
        row.updated_at = row.started_at.clone();
        row.born_generation = 1;
        row.save_generation = 3;
        row.full_response = "relay body".into();
        row.ensure_finalizer_turn_id();
        Self {
            _root: root,
            _env: env,
            row,
            dir,
            path,
        }
    }
    fn seed(&self, receipt: Option<serde_json::Value>) -> Vec<u8> {
        let mut raw = serde_json::to_value(&self.row).unwrap();
        if let Some(receipt) = receipt {
            raw[FIELD] = receipt;
        }
        let bytes = serde_json::to_vec_pretty(&raw).unwrap();
        fs::write(&self.path, &bytes).unwrap();
        bytes
    }
    fn bytes(&self) -> Option<Vec<u8>> {
        fs::read(&self.path).ok()
    }
    fn loaded(&self) -> InflightTurnState {
        parse_inflight_state_content(&fs::read_to_string(&self.path).unwrap()).unwrap()
    }
}
fn receipt(notice: &str) -> serde_json::Value {
    serde_json::json!({"protocol":1,"kind":"unsubmitted_before_start_stop", "turn_nonce":"receipt-boundary",
        "admitted_generation":2,"basis":"no_attempt","notice":notice})
}
fn shapes() -> Vec<serde_json::Value> {
    let mut extra = receipt("pending");
    extra["future"] = serde_json::json!({"nested":[1,null]});
    let mut wrong_type = receipt("pending");
    wrong_type["protocol"] = "1".into();
    let mut wrong_notice = receipt("pending");
    wrong_notice["notice"] = 7.into();
    vec![
        receipt("pending"),
        receipt("delivered"),
        extra,
        wrong_type,
        wrong_notice,
        serde_json::json!({"protocol":1}),
        serde_json::Value::Null,
        serde_json::json!([1, "future"]),
        serde_json::json!("future"),
        serde_json::json!(7),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_generic_store_cannot_mint_or_raise_receipt_pg() {
    let f = Fixture::new();
    let (_db, pool) = pg().await;
    f.seed(Some(receipt("pending")));
    let pending = f.loaded();
    let mut value = serde_json::to_value(&pending).unwrap();
    value[FIELD]["notice"] = "delivered".into();
    let raised: InflightTurnState = serde_json::from_value(value).unwrap();
    save_inflight_state(&raised).unwrap();
    assert_eq!(
        serde_json::to_value(f.loaded()).unwrap()[FIELD],
        receipt("pending"),
        "generic raise forbidden"
    );
    let mut introductions = Vec::new();
    for create in 0..3 {
        fs::remove_file(&f.path).unwrap();
        let result = match create {
            0 => save_inflight_state(&pending)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            1 => save_inflight_state_create_new(&pending).map_err(|e| e.to_string()),
            _ => save_inflight_state_if_absent(&pending)
                .map(|_| ())
                .map_err(|e| e.to_string()),
        };
        eprintln!("generic introduction {create}: {result:?}");
        introductions.push((create, result.is_err() && !f.path.exists()));
        f.seed(None);
    }
    assert!(
        introductions.iter().all(|(_, refused)| *refused),
        "all three introductions evaluated: {introductions:?}"
    );
    HERDR_SETTLEMENT_OVERRIDE.set(true);
    let admitted = f
        .loaded()
        .admit_before_start_receipt(
            "receipt-boundary",
            crate::services::provider::herdr_before_start::CloseBasis::NoAttempt,
            2,
        )
        .await
        .unwrap();
    let acked = admitted
        .ack_before_start_notice(&Ok(
            crate::services::discord::formatting::ReplaceLongMessageOutcome::EditedOriginal,
        ))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(acked).unwrap()[FIELD],
        receipt("delivered"),
        "authorized admission/ACK positive"
    );
    HERDR_SETTLEMENT_OVERRIDE.set(false);
    pool.close().await;
}

fn writer(f: &Fixture, row: &InflightTurnState, op: &str) -> String {
    let id = InflightTurnIdentity::from_state(row);
    match op {
            "save" => format!("{:?}", save_inflight_state(row)),
            "create" => format!("{:?}", save_inflight_state_create_new(row)),
            "if_absent" => format!("{:?}", save_inflight_state_if_absent(row)),
            "identity_anchor" => format!("{:?}", bind_recovery_anchor_if_matches_identity(&ProviderKind::Claude, CHANNEL, (&id, row.turn_start_offset, row.turn_nonce.as_deref()), row.current_msg_id, Some(row.current_msg_len), 13, 1, None, None)),
            "identity_rebind" => format!("{:?}", save_store::identity_gate::save_existing_inflight_rebind_adoption_if_matches_identity_in_root(&f.dir, &row, &id, row.turn_start_offset)),
            "rewind" => format!("{:?}", save_inflight_delivery_rewind_if_matches_identity(&row, row.turn_nonce.as_deref(), StreamRelayAuthority::from_state(row), store::InflightDeliveryRewindReason::TerminalErrorReset)),
            "anchor_repost" => format!("{:?}", anchor_repost::mark_anchor_reposted_if_matches_identity_in_root(&f.dir, &ProviderKind::Claude, CHANNEL, &id, row.turn_start_offset)),
            "budget" => format!("{:?}", budget::bump_recovery_relay_attempts_if_matches_identity_in_root(&f.dir, &ProviderKind::Claude, CHANNEL, &id, row.turn_start_offset)),
            "clear" => format!("{:?}", clear_inflight_state_if_matches(&ProviderKind::Claude, CHANNEL, row.user_msg_id)),
            "abandon" => format!("{:?}", request_inflight_abandon_if_matches(&ProviderKind::Claude, CHANNEL, row.user_msg_id, "fixture")),
            "offset" => format!("{:?}", refresh_inflight_last_offset_if_matches_identity(&ProviderKind::Claude, CHANNEL, &id, row.turn_start_offset, "/tmp/relay", Some(row.current_msg_id), 9, RelayOwnerKind::None)),
            _ => match set_inflight_restart_mode_under_lock(&f.path, InflightRestartMode::DrainRestart) {
                restart_mark::MarkOutcome::Marked => "true".into(),
                other => format!("{other:?}"),
            },
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_writer_matrix_carries_raw_receipt_pg() {
    let f = Fixture::new();
    let (_db, pool) = pg().await;
    for shape in shapes() {
        for op in [
            "save",
            "identity_anchor",
            "identity_rebind",
            "rewind",
            "anchor_repost",
            "budget",
            "offset",
        ] {
            f.seed(Some(shape.clone()));
            let row = f.loaded();
            let result = writer(&f, &row, op);
            assert!(
                matches!(result.as_str(), "Ok(())" | "Ok(true)" | "Saved" | "true"),
                "{op}: {result}"
            );
            let saved: serde_json::Value = serde_json::from_slice(&f.bytes().unwrap()).unwrap();
            assert_eq!(saved[FIELD], shape, "writer {op} preserved subtree");
        }
        // Restart marking leaves a receipt row byte-identical instead of carrying the receipt.
        let before = f.seed(Some(shape.clone()));
        let result = writer(&f, &f.loaded(), "restart");
        assert_eq!(result, "SkippedPolicyReceipt", "restart on {shape}");
        assert_eq!(
            f.bytes(),
            Some(before),
            "restart left {shape} byte-identical"
        );
    }
    pool.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_clear_entrypoint_matrix_pg() {
    let mut f = Fixture::new();
    let (_db, pool) = pg().await;
    let original = f.row.clone();
    for op in [
        "identity",
        "returning",
        "nonce",
        "captured",
        "snapshot",
        "reconcile",
        "rebind",
        "lifecycle",
        "archive",
        "zero",
        "abandon_zero",
        "abandon_episode",
        "delivery",
        "tmux",
        "operator",
        "native",
    ] {
        for protected in [true, false] {
            f.row = original.clone();
            if matches!(op, "zero" | "abandon_zero") {
                f.row.user_msg_id = 0;
            }
            if matches!(op, "rebind" | "lifecycle") {
                f.row.rebind_origin = true;
            }
            if op == "reconcile" {
                f.row.born_generation = 0;
            }
            if op == "tmux" {
                f.row.tmux_session_name = Some("fixture-no-live".into());
            }
            if op == "native" {
                f.row.tui_terminal_kind =
                    Some(crate::services::agent_protocol::NativeTerminalKind::Aborted);
                f.row.terminal_delivery_committed = true;
            }
            let before = f.seed(protected.then(|| receipt("pending")));
            let row = f.loaded();
            guard_reads();
            let id = InflightTurnIdentity::from_state(&row);
            let provider = &ProviderKind::Claude;
            let result = match op {
                "identity" => clear_inflight_state_if_matches_identity(provider, CHANNEL, &id),
                "returning" => {
                    clear_inflight_state_if_matches_identity_returning_row(provider, CHANNEL, &id).0
                }
                "nonce" => clear_inflight_state_if_matches_identity_turn_nonce(
                    provider,
                    CHANNEL,
                    &id,
                    row.turn_nonce.as_deref(),
                ),
                "captured" => clear_store::clear_inflight_state_for_captured_episode(
                    provider,
                    CHANNEL,
                    &id,
                    row.turn_nonce.as_deref(),
                ),
                "snapshot" => clear_inflight_state_for_snapshot(provider, &row),
                "reconcile" => {
                    match clear_store::clear_inflight_state_for_reconcile(provider, &row) {
                        ReconcileClearOutcome::Delegated(outcome) => outcome,
                        _ => GuardedClearOutcome::UserMsgMismatch,
                    }
                }
                "rebind" => clear_rebind_origin_inflight_state_if_matches_identity(
                    provider,
                    CHANNEL,
                    &id,
                    row.turn_nonce.as_deref(),
                ),
                "lifecycle" => {
                    clear_lifecycle_inflight_state_if_matches_identity_after_death_evidence(
                        provider,
                        CHANNEL,
                        &id,
                        &row.updated_at,
                        row.save_generation,
                    )
                }
                "archive" => clear_store::archive_inflight_state_if_matches_identity_generation(
                    provider,
                    CHANNEL,
                    &id,
                    &row.updated_at,
                    row.save_generation,
                    "fixture",
                ),
                "zero" => clear_inflight_state_if_matches_zero_owned(provider, CHANNEL),
                "abandon_zero" => {
                    request_inflight_abandon_if_matches_zero_owned(provider, CHANNEL, "fixture")
                }
                "abandon_episode" => clear_store::request_inflight_abandon_for_captured_episode(
                    provider,
                    CHANNEL,
                    &InflightEpisodePin::from_state(&row),
                    "fixture",
                ),
                "delivery" => {
                    clear_store::clear_inflight_state_if_matches_identity_after_delivery_in_root(
                        &f.dir,
                        provider,
                        CHANNEL,
                        &id,
                        row.turn_start_offset,
                        &row.full_response,
                        row.full_response.len(),
                        row.last_offset,
                    )
                    .0
                }
                "tmux" => clear_store::clear_inflight_state_if_matches_tmux_response_in_root(
                    &f.dir,
                    provider,
                    CHANNEL,
                    "fixture-no-live",
                    &row.full_response,
                ),
                "operator" => {
                    let lock = lock_inflight_state_path(&f.path).unwrap();
                    clear_store::operator_disposition_remove_pinned(
                        &lock,
                        &InflightEpisodePin::from_state(&row),
                    )
                    .0
                }
                _ => clear_store::clear_admitted_restart_terminal(
                    provider,
                    &row,
                    "receipt-boundary",
                    9,
                    false,
                ),
            };
            assert!(guard_reads() > 0, "raw guard really read {op}");
            assert_eq!(
                result == GuardedClearOutcome::Cleared,
                !protected,
                "entrypoint {op} protected={protected}: {result:?}"
            );
            if protected {
                assert_eq!(f.bytes(), Some(before), "entrypoint {op}");
            } else {
                assert!(!f.path.exists(), "positive {op}");
            }
        }
    }
    pool.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn s3act_b3b_receipt_commit_wins_concurrent_clear_pg() {
    let f = Fixture::new();
    let (_db, pool) = pg().await;
    f.seed(None);
    let lock = lock_inflight_state_path(&f.path).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let a = barrier.clone();
    let delete = std::thread::spawn(move || {
        a.wait();
        delete_inflight_state_file(&ProviderKind::Claude, CHANNEL)
    });
    let b = barrier.clone();
    let clear = std::thread::spawn(move || {
        b.wait();
        clear_inflight_state(&ProviderKind::Claude, CHANNEL)
    });
    barrier.wait();
    let before = f.seed(Some(receipt("pending")));
    drop(lock);
    assert!(
        !delete.join().unwrap(),
        "delete re-read under canonical lock"
    );
    assert!(!clear.join().unwrap(), "clear re-read under canonical lock");
    assert_eq!(f.bytes(), Some(before));
    pool.close().await;
}

struct FixedClock(Option<&'static str>);
impl FixedClock {
    fn new() -> Self {
        Self(FIXED_NOW.replace(Some("2000-01-01 00:00:00")))
    }
}
impl Drop for FixedClock {
    fn drop(&mut self) {
        FIXED_NOW.set(self.0);
    }
}

fn guard_reads() -> usize {
    GUARD_READS.replace(0)
}
