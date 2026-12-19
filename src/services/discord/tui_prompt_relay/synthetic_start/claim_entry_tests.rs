//! The stale-owner reclaim, reached through the claim entry rather than the
//! helper: a finished owner must not keep a new TUI-direct turn out.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use ::serenity::model::id::{MessageId, UserId};
use poise::serenity_prelude::ChannelId;

use crate::services::discord::inflight::{self, InflightTurnState, TurnSource};
use crate::services::discord::{mailbox_snapshot, mailbox_try_start_turn_kinded};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::ExternalInputRelayLease;
use crate::services::turn_orchestrator::ActiveTurnKind;

use super::super::stale_reclaim;
use super::super::tests::{
    old_owner_started_at, seed_rowless_synthetic_owner, seed_synthetic_mailbox_owner,
    synthetic_owner, synthetic_state, young_owner_started_at,
};
use super::release_reclaimable_stale_synthetic_mailbox_owner_if_current;

const REAL_OWNER: u64 = 5_997_007;

fn readopted_row(channel_id: ChannelId, user_msg_id: MessageId, tmux: &str) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        channel_id.get(),
        None,
        REAL_OWNER,
        user_msg_id.get(),
        user_msg_id.get(),
        "real user turn spanning a dcserver restart".to_string(),
        Some("session-5997".to_string()),
        Some(tmux.to_string()),
        Some("/tmp/agentdesk-5997.jsonl".to_string()),
        None,
        0,
    );
    state.turn_source = TurnSource::ExternalInput;
    state.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    state
}

/// A re-adopted owner whose terminal delivery committed and whose row was
/// cleared still holds the mailbox; the next TUI-direct claim must free it and start.
#[tokio::test(flavor = "current_thread")]
async fn claim_entry_reclaims_a_finished_readopted_owner_and_starts_the_new_turn() {
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(5_997_301);
    let tmux = "AgentDesk-claude-5997-claim-entry";
    super::super::tests::install_covering_watcher(&shared, channel_id, tmux, "");
    let finished_id = MessageId::new(5_997_401);
    let next_id = MessageId::new(5_997_501);

    let row = readopted_row(channel_id, finished_id, tmux);
    inflight::save_inflight_state(&row).expect("seed pre-restart inflight");
    assert!(
        crate::services::discord::recovery::reregister_active_turn_from_inflight(&shared, &row)
            .await,
        "restart must re-adopt the live turn"
    );
    shared.restart.global_active.store(1, Ordering::Relaxed);
    let finished_token = mailbox_snapshot(&shared, channel_id)
        .await
        .cancel_token
        .expect("re-adopted mailbox holds a cancel token");
    shared.mark_readopted_mailbox_owner_finished(
        &provider,
        channel_id.get(),
        REAL_OWNER,
        finished_id.get(),
    );
    assert!(inflight::clear_inflight_state(&provider, channel_id.get()));
    shared
        .mailbox(channel_id)
        .age_active_turn_for_test(std::time::Duration::from_secs(
            super::STALE_SYNTHETIC_MAILBOX_OWNER_MIN_AGE_SECS as u64 + 1,
        ))
        .await;

    let mut lease = ExternalInputRelayLease::unassigned(Some(channel_id.get()));
    lease.session_key = Some("session-5997-next".to_string());
    lease.turn_id = Some("external:claude:5997-next".to_string());
    let claim = super::super::claim_tui_direct_synthetic_turn(
        &shared, &provider, channel_id, tmux, "continue", next_id, &lease,
    )
    .await;

    assert!(
        finished_token.cancelled.load(Ordering::Relaxed),
        "the claim entry must retire the finished owner it found on the mailbox"
    );
    assert!(
        claim.claimed,
        "the new TUI-direct turn must start once the owner is freed"
    );
    let snapshot = mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(snapshot.active_user_message_id, Some(next_id));
    assert_eq!(
        snapshot.active_request_owner,
        Some(UserId::new(super::TUI_DIRECT_SYNTHETIC_OWNER_USER_ID))
    );
    assert!(!Arc::ptr_eq(
        snapshot.cancel_token.as_ref().expect("new actor"),
        &finished_token
    ));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
    let persisted = inflight::load_inflight_state(&provider, channel_id.get())
        .expect("the new synthetic turn persists its row");
    assert_eq!(persisted.user_msg_id, next_id.get());
}

// Keep the global event ring isolated while checking both invariant outcomes.
#[test]
fn witnessless_reclaim_records_the_i20_violation_and_a_witnessed_one_does_not() {
    let _telemetry = crate::services::observability::lock_env_then_runtime();
    crate::services::observability::reset_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
        .block_on(witnessless_reclaim_violation_body());
}

async fn witnessless_reclaim_violation_body() {
    let provider = ProviderKind::Codex;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let refused_channel = ChannelId::new(4_018_206);
    let witnessed_channel = ChannelId::new(4_018_207);
    let tmux = "AgentDesk-codex-4018-i20";
    let stale_id = MessageId::new(4_018_308);
    let next_id = MessageId::new(4_018_406);

    let stale_token = seed_rowless_synthetic_owner(
        &shared,
        &provider,
        refused_channel,
        tmux,
        stale_id,
        "external:codex:4018-i20",
    )
    .await;
    assert!(
        !release_reclaimable_stale_synthetic_mailbox_owner_if_current(
            &shared,
            &provider,
            refused_channel,
            tmux,
            stale_id,
            Some(synthetic_owner()),
            ActiveTurnKind::Background,
            old_owner_started_at(),
            stale_token.turn_nonce().map(str::to_owned),
            next_id,
        )
        .await
    );

    // #5996 M1 pin. The same owner, the same rowless state, the same absent
    // witness as the call above — only the clock differs. The observation
    // block sits AFTER the age gate, so this call is refused upstream of the
    // grade and must contribute ZERO violations. Hoisting the block above
    // the age gate makes this call emit one, and the count below goes to 2:
    // that is the burial §I20 forbids when it requires an age fallback
    // "must be countable apart from a witness". The placement is held by a
    // number here, not by a comment at the call site.
    assert!(
        !release_reclaimable_stale_synthetic_mailbox_owner_if_current(
            &shared,
            &provider,
            refused_channel,
            tmux,
            stale_id,
            Some(synthetic_owner()),
            ActiveTurnKind::Background,
            young_owner_started_at(),
            stale_token.turn_nonce().map(str::to_owned),
            next_id,
        )
        .await,
        "a young owner is refused by the age gate, upstream of the witness grade"
    );

    // `synthetic_state` builds a Claude row, so the witnessed arm reads
    // Claude; the rowless arm above keeps Codex. Distinct channels either
    // way, and the point is the reason, not the provider.
    let witnessed_provider = ProviderKind::Claude;
    let witnessed_tmux = "AgentDesk-claude-4018-i20-witnessed";
    let witnessed_token = seed_synthetic_mailbox_owner(&shared, witnessed_channel, stale_id).await;
    let committed = synthetic_state(witnessed_channel, stale_id, witnessed_tmux, true);
    inflight::save_inflight_state(&committed).expect("save finalized synthetic inflight");
    assert!(
        release_reclaimable_stale_synthetic_mailbox_owner_if_current(
            &shared,
            &witnessed_provider,
            witnessed_channel,
            witnessed_tmux,
            stale_id,
            Some(synthetic_owner()),
            ActiveTurnKind::Background,
            old_owner_started_at(),
            witnessed_token.turn_nonce().map(str::to_owned),
            next_id,
        )
        .await,
        "the row bit is a readable witness and must still retire without a clock"
    );

    let events = crate::services::observability::events::recent(200);
    // Scope to the two channels THIS test drives. `recent` reads the
    // process-global ring that sibling fixtures also write, so an unscoped
    // count asserts over their output too: it dies for reasons that are not
    // this test's, and a mutant it should survive kills it anyway.
    let violations: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "invariant_violation")
        .filter(|event| {
            event.payload["invariant"] == stale_reclaim::LIVE_TURN_PROVEN_BY_PROGRESS_INVARIANT
        })
        .filter(|event| {
            event.channel_id == Some(refused_channel.get())
                || event.channel_id == Some(witnessed_channel.get())
        })
        .collect();
    assert_eq!(
        violations.len(),
        1,
        "exactly the aged witnessless call violates — the witnessed call has a \
         readable witness and the young call never reaches the grade; present: {events:?}"
    );
    let violation = violations[0];
    assert_eq!(violation.channel_id, Some(refused_channel.get()));
    assert_eq!(
        violation.payload["details"]["decided_by"],
        "no_readable_witness"
    );
    assert_eq!(
        violation.payload["details"]["reclaim_reason"],
        "owner_inflight_absent"
    );
    assert_eq!(
        violation.payload["details"]["reclaimable_owner"],
        "synthetic_owner"
    );
    assert_eq!(violation.payload["details"]["retired"], false);
    assert_eq!(
        stale_reclaim::LIVE_TURN_PROVEN_BY_PROGRESS_INVARIANT,
        "live_turn_proven_by_progress_not_presence",
        "the invariant key is the alert table's status filter and §I20's key; a status \
         absent from `RELAY_SIGNAL_DEFINITIONS` counts zero forever (#5175)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn stale_synthetic_owner_finalized_row_reclaims_for_new_turn() {
    let root = tempfile::tempdir().expect("runtime root");
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel_id = ChannelId::new(4_018_203);
    let tmux = "AgentDesk-claude-4018-finalized";
    let stale_id = MessageId::new(4_018_303);
    let next_id = MessageId::new(4_018_403);
    let stale_token = seed_synthetic_mailbox_owner(&shared, channel_id, stale_id).await;
    let state = synthetic_state(channel_id, stale_id, tmux, true);
    inflight::save_inflight_state(&state).expect("save finalized synthetic inflight");

    let reclaimed = release_reclaimable_stale_synthetic_mailbox_owner_if_current(
        &shared,
        &provider,
        channel_id,
        tmux,
        stale_id,
        Some(synthetic_owner()),
        ActiveTurnKind::Background,
        young_owner_started_at(),
        stale_token.turn_nonce().map(str::to_owned),
        next_id,
    )
    .await;
    assert!(
        reclaimed,
        "finalized synthetic inflight row remains positively stale without age gate"
    );
    assert!(stale_token.cancelled.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

    let next_claimed = mailbox_try_start_turn_kinded(
        &shared,
        channel_id,
        Arc::new(CancelToken::new()),
        synthetic_owner(),
        next_id,
        ActiveTurnKind::Background,
    )
    .await;
    assert!(next_claimed, "new synthetic turn must claim after reclaim");
}
