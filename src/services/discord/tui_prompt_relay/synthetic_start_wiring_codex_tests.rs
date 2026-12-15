//! A Codex observation that turn mode was confirmed under, whether it waited on the start lock or
//! began before the takeover, starts no Legacy turn: no pending start and no inflight row.

use super::*;
use crate::services::discord::tui_direct_pending_start::{channel_lock, load_all};
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::turn_mode::{self, TestConfirmation};

const CHANNEL: u64 = 940_000_000_005_101;

fn adopted_and_selected(adoption: Adoption) -> test_override::ChannelsGuard {
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "w", "name": "W",
            "channels": {"codex": {"id": CHANNEL.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [CHANNEL]}, "turn": {"channels": [CHANNEL]}}
    }))
    .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    test_override::force_boot(boot.adopted(adoption))
}

/// A prompt observed while the takeover turn holds the mailbox, so its start would be deferred.
async fn observed(
    shared: &Arc<SharedData>,
) -> (
    ObservedTuiPrompt,
    RelayObservedPromptInjectionDecision,
    ExternalInputRelayLease,
) {
    let (channel_id, tmux) = (ChannelId::new(CHANNEL), "AgentDesk-codex-takeover-race");
    let running = MessageId::new(940_000_000_005_201);
    let started = crate::services::discord::mailbox_try_start_turn(
        shared.as_ref(),
        channel_id,
        Arc::new(crate::services::provider::CancelToken::new()),
        serenity::UserId::new(42),
        running,
    );
    assert!(started.await, "the takeover turn holds the mailbox");
    let prompt = ObservedTuiPrompt {
        hosted_source: None,
        provider: "codex".into(),
        tmux_session_name: tmux.into(),
        prompt: "next".into(),
        source_event_id: None,
        observed_at: chrono::Utc::now(),
        external_input_lease_generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        row_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    };
    let decision = relay_observed_prompt_injected_prompt_decision(&prompt.prompt);
    assert!(decision.starts_external_turn_lifecycle());
    let lease = ExternalInputRelayLease {
        hosted_source: None,
        channel_id: Some(CHANNEL),
        turn_id: Some(format!("external:codex:{CHANNEL}:{tmux}:test")),
        session_key: Some(format!("session:{tmux}")),
        relay_owner: ExternalInputRelayOwner::TmuxWatcher,
        runtime_kind: Some(RuntimeHandoffKind::CodexTui),
        generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
    };
    (prompt, decision, lease)
}

fn assert_no_legacy_start() {
    let pending = load_all()
        .into_iter()
        .any(|record| record.channel_id == CHANNEL);
    assert!(!pending, "no pending start is persisted after confirmation");
    let present =
        crate::services::discord::tui_direct_pending_start::pending_synthetic_start_present(
            "codex", CHANNEL,
        );
    assert!(!present);
    let row =
        crate::services::discord::inflight::load_inflight_state(&ProviderKind::Codex, CHANNEL);
    assert!(row.is_none(), "no synthetic inflight row is written");
}

/// An observation of a channel not yet awaited still persists only under the start lock: while a
/// confirmation holds it the takeover commits and turn mode is confirmed, so it stands down.
#[test]
fn a_codex_observation_not_yet_awaited_waits_on_the_start_lock_before_persisting() {
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(temp.path());
    crate::services::tui_prompt_dedupe::run_serial_test(
        observation_stands_down_after_confirmation(),
    );
}

async fn observation_stands_down_after_confirmation() {
    let deferred = adopted_and_selected(Adoption::Deferred);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (prompt, decision, mut lease) = observed(&shared).await;
    let lock = channel_lock("codex", CHANNEL);
    let confirming = lock.try_lock().unwrap();
    let anchor = MessageId::new(940_000_000_005_303);
    let channel_id = ChannelId::new(CHANNEL);
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(serenity::Http::new("fixture-token")));
    let lease_generation = lease.generation;
    let lifecycle_anchor = establish_tui_direct_synthetic_lifecycle_anchor(
        &shared,
        None,
        channel_id,
        &prompt,
        anchor,
        &decision,
        lease_generation,
    )
    .await;
    let wiring = wire_tui_direct_synthetic_turn_start(
        &shared,
        channel_id,
        &prompt,
        lifecycle_anchor.message_id,
        &mut lease,
    );
    tokio::pin!(wiring);
    for _ in 0..8 {
        assert!(
            futures::poll!(&mut wiring).is_pending(),
            "it waits on the lock"
        );
        tokio::task::yield_now().await;
    }
    drop(deferred);
    let _committed = adopted_and_selected(Adoption::Committed);
    assert!(turn_mode::confirm(CHANNEL));
    let _confirmed = TestConfirmation::confirmed(CHANNEL);
    drop(confirming);

    assert!(
        !wiring.await,
        "the observer stands down without a Legacy claim"
    );
    release_unclaimed_observation(
        &shared,
        channel_id,
        &prompt,
        lifecycle_anchor,
        lease_generation,
    )
    .await;
    assert_no_legacy_start();
    assert!(
        crate::services::tui_prompt_dedupe::prompt_anchor_for_response(
            "codex",
            &prompt.tmux_session_name,
            CHANNEL,
        )
        .is_none()
    );
    let hourglass: Vec<_> = shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.message_id == anchor && op.emoji == '⏳')
        .map(|op| op.add)
        .collect();
    assert_eq!(hourglass, [true, false]);
}
