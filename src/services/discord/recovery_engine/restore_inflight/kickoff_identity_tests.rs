#![cfg(unix)]

use super::kickoff_identity::*;
use super::*;
use crate::services::discord::{Intervention, InterventionMode, mailbox_snapshot};
use crate::services::platform::tmux::PaneLiveness;

fn reacquired_row(channel: u64) -> inflight::InflightTurnState {
    crate::services::discord::tmux::tmux_watcher::liveness::build_watcher_reacquire_inflight_state(
        super::tests::recovery_state(ProviderKind::Claude, channel),
    )
}

fn assistant_line(text: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n"
    )
}

#[test]
fn ownerless_reacquired_row_has_no_kickoff_identity() {
    let state = reacquired_row(6_029_001);
    assert_eq!((state.request_owner_user_id, state.user_msg_id), (0, 0));
    assert!(recovery_kickoff_identity(&state).is_none());
}

/// A recovered turn, with or without a Discord message id, is released by its own finalizer.
#[tokio::test(flavor = "current_thread")]
async fn recovery_kickoff_is_released_by_the_rows_finalizer() {
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let shared = super::super::make_shared_data_for_tests_with_storage(None);
    for (channel, user_msg_id) in [(6_029_002, 2), (6_029_012, 0)] {
        let mut state = super::tests::recovery_state(ProviderKind::Claude, channel);
        state.user_msg_id = user_msg_id;
        state.turn_nonce = Some(format!("kickoff-{channel}"));
        let identity = recovery_kickoff_identity(&state).expect("owned row kicks off");
        let channel_id = ChannelId::new(channel);
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(
            state.turn_nonce.clone(),
        ));
        let owner = identity.request_owner;
        let kickoff =
            mailbox_recovery_kickoff(&shared, channel_id, token, owner, identity.user_message_id);
        assert!(kickoff.await.activated_turn());
        let key = crate::services::discord::turn_finalizer::TurnKey::new(
            channel_id,
            state.effective_finalizer_turn_id(),
            shared.restart.current_generation,
        )
        .with_episode_nonce(state.turn_nonce.as_deref());
        let provider = ProviderKind::Claude;
        let claim = crate::services::discord::turn_finalizer::claim_normal_episode(
            &shared, &provider, key, false, None,
        );
        let released = claim.await.ok().flatten();
        assert!(
            released.is_some_and(|captured| captured.finish.removed_token.is_some()),
            "user_msg_id={user_msg_id}: the finalizer's guarded release frees the recovered turn"
        );
    }
}

#[test]
fn ownerless_plan_maps_pane_liveness_to_disposition_inputs() {
    let dir = tempfile::tempdir().expect("output dir");
    let output = dir.path().join("out.jsonl");
    let earlier = assistant_line("earlier turn");
    std::fs::write(&output, format!("{earlier}{}", assistant_line("this turn"))).expect("output");
    let output = output.to_string_lossy().into_owned();
    let mut state = reacquired_row(6_029_003);
    state.turn_start_offset = Some(earlier.len() as u64);

    assert_eq!(
        plan_ownerless_dead_pane_row(&state, PaneLiveness::Live, &output),
        None
    );
    let dead = plan_ownerless_dead_pane_row(&state, PaneLiveness::DeadOrAbsent, &output)
        .expect("dead pane plan");
    assert_eq!(
        dead,
        OwnerlessDeadPanePlan {
            stop_source: "recovery_ownerless_dead_pane",
            branch: "ownerless_dead_pane",
            tmux_alive: false,
            best_response: "this turn".to_string(),
            notice_text: interrupted_recovery_message(&state, "this turn"),
        }
    );
    let probe_error = plan_ownerless_dead_pane_row(&state, PaneLiveness::ProbeError, &output)
        .expect("probe error plan");
    assert!(probe_error.tmux_alive);
    assert_eq!(probe_error.best_response, "this turn");

    state.turn_start_offset = None;
    let from_zero = plan_ownerless_dead_pane_row(&state, PaneLiveness::DeadOrAbsent, &output)
        .expect("plan from offset 0");
    assert!(from_zero.best_response.contains("earlier turn"));

    state.turn_start_offset = Some(std::fs::metadata(&output).expect("eof").len());
    state.full_response = "saved partial".to_string();
    let fallback = plan_ownerless_dead_pane_row(&state, PaneLiveness::DeadOrAbsent, &output)
        .expect("fallback plan");
    assert_eq!(fallback.best_response, "saved partial");
    assert_eq!(
        fallback.notice_text,
        interrupted_recovery_message(&state, "saved partial")
    );
}

fn queued(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("queued {id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

struct ApplyCase {
    outcome: RecoveryRelayOutcome,
    liveness: PaneLiveness,
    budget_exhausted: bool,
    row_kept: bool,
}

async fn run_apply_case(channel: u64, case: ApplyCase) {
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let shared = super::super::make_shared_data_for_tests_with_storage(None);
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(channel);
    let output = root.path().join("out.jsonl");
    std::fs::write(&output, assistant_line("partial")).expect("output");
    let mut state = reacquired_row(channel);
    state.born_generation = 0;
    state.output_path = Some(output.to_string_lossy().into_owned());
    state.turn_start_offset = Some(0);
    if case.budget_exhausted {
        state.recovery_relay_attempts = inflight::RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET - 1;
    }
    inflight::save_inflight_state(&state).expect("persist ownerless row");
    let state = inflight::load_inflight_state(&provider, channel).expect("persisted row");
    let queued_ids = [6_029_901, 6_029_902];
    for id in queued_ids {
        crate::services::discord::mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            queued(id),
        )
        .await;
    }

    let plan = plan_ownerless_dead_pane_row(
        &state,
        case.liveness,
        state.output_path.as_deref().expect("output"),
    )
    .expect("non-live plan");
    apply_ownerless_dead_pane_outcome(&shared, &provider, &state, &plan, case.outcome).await;

    let row = inflight::load_inflight_state(&provider, channel);
    assert_eq!(row.is_some(), case.row_kept, "{:?}", case.outcome);
    if let Some(row) = row {
        assert_eq!(
            row.recovery_relay_attempts,
            state.recovery_relay_attempts + 1
        );
    }
    let snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert!(snapshot.cancel_token.is_none(), "no recovery anchor minted");
    assert!(snapshot.active_request_owner.is_none());
    let remaining: Vec<u64> = snapshot
        .intervention_queue
        .iter()
        .map(|item| item.message_id.get())
        .collect();
    assert_eq!(
        remaining, queued_ids,
        "queue is neither dropped nor superseded"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ownerless_apply_disposes_row_per_relay_outcome_without_anchor_or_queue_loss() {
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let cases = [
        // Delivered notice finishes and clears the row.
        (
            RecoveryRelayOutcome::Delivered,
            PaneLiveness::DeadOrAbsent,
            false,
            false,
        ),
        // A permanent Discord verdict force-clears the row.
        (
            RecoveryRelayOutcome::PermanentFailure,
            PaneLiveness::DeadOrAbsent,
            false,
            false,
        ),
        // A transient failure within budget keeps the row and counts the attempt.
        (
            RecoveryRelayOutcome::TransientFailure,
            PaneLiveness::DeadOrAbsent,
            false,
            true,
        ),
        // A confirmed-dead pane lets budget exhaustion clear the row.
        (
            RecoveryRelayOutcome::TransientFailure,
            PaneLiveness::DeadOrAbsent,
            true,
            false,
        ),
        // A failed probe never budget-clears.
        (
            RecoveryRelayOutcome::TransientFailure,
            PaneLiveness::ProbeError,
            true,
            true,
        ),
    ];
    for (index, (outcome, liveness, budget_exhausted, row_kept)) in cases.into_iter().enumerate() {
        run_apply_case(
            6_029_100 + index as u64,
            ApplyCase {
                outcome,
                liveness,
                budget_exhausted,
                row_kept,
            },
        )
        .await;
    }
}

// An ownerless row is disposed only when tmux confirms its pane dead and the host guard admits
// the stored rows; a failed probe or a refused host keeps the row and its attempt count.
#[tokio::test]
async fn ownerless_dead_pane_needs_the_host_guard_before_any_notice_pg() {
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
    use crate::services::session_host::test_support::InjectedLivenessGuard;
    use crate::services::session_host::{HostLiveness, HostSessionRef};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    let provider = ProviderKind::Claude;
    let probe_error = (Stored::Legacy, HostLiveness::ProbeError);
    let cases = Stored::ALL
        .into_iter()
        .map(|stored| (stored, HostLiveness::DeadOrAbsent))
        .chain([probe_error]);
    for (n, (stored, pane)) in cases.enumerate() {
        let channel = 1_479_671_301_387_100_000 + n as u64;
        let state = reacquired_row(channel);
        let name = state.tmux_session_name.clone().expect("tmux name");
        seed(&pool, &channel_key(&shared, &name), &name, channel, stored).await;
        let _pane = InjectedLivenessGuard::set(HostSessionRef::tmux(&name), pane);
        inflight::save_inflight_state(&state).expect("persist ownerless row");
        let state = inflight::load_inflight_state(&provider, channel).expect("persisted row");

        let admitted = pane == HostLiveness::DeadOrAbsent
            && matches!(stored, Stored::Legacy | Stored::Missing);
        let label = format!("{stored:?} {pane:?}");
        let dead = ownerless_pane_dead_admitted(&shared, &provider, &state, &name).await;
        assert_eq!(dead, admitted, "{label}");
        if admitted {
            continue;
        }
        // Refused rows return before any Discord call, so the dummy client is never used.
        dispose_ownerless_row(&http, &shared, &provider, &state, &name, "/nonexistent").await;
        let row = inflight::load_inflight_state(&provider, channel).expect("row kept");
        assert_eq!(
            row.recovery_relay_attempts, state.recovery_relay_attempts,
            "{label}"
        );
    }
    pool.close().await;
    db.drop().await;
}
