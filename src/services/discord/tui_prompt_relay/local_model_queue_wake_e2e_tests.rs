//! Scenario: a local-only `/model` observation must wake an idle durable queue
//! through the production workers, without dispatching the queued turn twice.
//!
//! The mock Discord transport, the `serenity::Context` over it and the
//! production entry points live in [`super::relay_e2e`].

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use poise::serenity_prelude::MessageId;

use super::relay_e2e::{self, RelayE2eHarness};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::SharedData;
use crate::services::discord::health::HerdrReadyChannel;
use crate::services::discord::mailbox_finish::unwind_unstarted_turn;
use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;

const A_MESSAGE_ID: u64 = 940_487_400_000_011;
const B_MESSAGE_ID: u64 = 940_487_400_000_012;

fn started(shared: &Arc<SharedData>, least: usize) -> impl FnMut() -> BoxFuture<'static, bool> {
    let shared = shared.clone();
    move || {
        let ops = shared.turn_view_reconciler.ops();
        let of_b = ops
            .iter()
            .filter(|op| op.add && op.emoji == '⏳' && op.target.message_id.get() == B_MESSAGE_ID);
        Box::pin(std::future::ready(of_b.count() >= least))
    }
}

#[tokio::test]
async fn local_model_observation_wakes_idle_durable_queue_through_production_workers_pg() {
    let mut db = None;
    let mut harness = RelayE2eHarness::start_bound_on(async {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        db = Some(fixture);
        pool
    })
    .await;
    harness._hosting = None;
    let shared = harness.shared.clone();
    let channel_id = harness.channel_id;
    let _herdr = HerdrReadyChannel::claude(channel_id.get());

    let a = harness.hold_turn(A_MESSAGE_ID).await;

    harness
        .deliver_user_message(B_MESSAGE_ID, "B must survive as durable pending intake")
        .await
        .expect("B traverses FullEvent intake");
    let queued_b = harness.mailbox().await;
    assert_eq!(
        queued_b.active_user_message_id,
        Some(MessageId::new(A_MESSAGE_ID))
    );
    assert_eq!(queued_b.intervention_queue.len(), 1);
    assert_eq!(
        queued_b.intervention_queue[0].message_id,
        MessageId::new(B_MESSAGE_ID)
    );
    let durable_b = harness.durable_queue();
    assert_eq!(
        durable_b.len(),
        1,
        "B must be durably persisted by BusyActiveTurn"
    );
    assert_eq!(durable_b[0].message_id, MessageId::new(B_MESSAGE_ID));

    harness.cache_relay_transport();
    let (kicked, resume) = install_owner_race_pause(channel_id, "kickoff_before_take");
    assert!(unwind_unstarted_turn(&shared, channel_id, &a).await);
    assert!(
        shared
            .restart
            .deferred_hook_channels
            .contains_key(&channel_id),
        "the release leaves idle durable B behind an armed normal worker"
    );
    let before_model = harness.mailbox().await;
    assert!(before_model.active_user_message_id.is_none());
    assert_eq!(
        before_model.intervention_queue[0].message_id,
        MessageId::new(B_MESSAGE_ID)
    );

    let mut completions = harness.subscribe_completions();
    let tmux = "AgentDesk-claude-4874-local-model-wake";
    let command_half = "<command-message>x</command-message>\n<command-name>/model</command-name>";
    let stdout_half = "<local-command-stdout>Set model to Fable 5</local-command-stdout>";
    for (body, event) in [
        (command_half, "model-command"),
        (stdout_half, "model-stdout"),
    ] {
        let prompt = crate::services::tui_prompt_dedupe::ObservedTuiPrompt {
            hosted_source: None,
            provider: "claude".into(),
            tmux_session_name: tmux.into(),
            prompt: body.into(),
            source_event_id: Some(event.into()),
            observed_at: chrono::Utc::now(),
            external_input_lease_generation:
                crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
            ssh_direct_observation_generation:
                crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
            hook_prompt_id: None,
            native_turn_id: None,
            steer_echo: false,
        };
        let decision = super::relay_observed_prompt_injected_prompt_decision(body);
        let kind = decision.local_only_control.unwrap().kind;
        super::relay_local_only_control(&shared, &prompt, channel_id, kind.as_str()).await;
    }

    tokio::time::timeout(Duration::from_millis(1500), kicked.notified())
        .await
        .expect("local /model must wake the occupied two-second deferred worker");
    resume.notify_one();
    assert!(
        relay_e2e::wait_until(Duration::from_secs(10), started(&shared, 1)).await,
        "the local /model observation must start B"
    );
    assert!(
        !relay_e2e::wait_until(Duration::from_secs(3), started(&shared, 2)).await,
        "coalesced two-half wake must not dispatch B twice"
    );
    assert!(harness.durable_queue().is_empty(), "B left the queue once");
    assert_eq!(harness.local_note_posts(), 1);

    assert!(!harness.relay_lease_present(tmux));
    assert!(!harness.ssh_direct_observation_pending(tmux));
    assert_eq!(harness.prompt_anchor(tmux), None);
    while let Ok(event) = completions.try_recv() {
        assert_eq!(
            event.turn_id,
            Some(B_MESSAGE_ID),
            "local-only halves must not publish a completion event"
        );
    }

    // A 404 the mock never routed reads as green while production degrades.
    let unhandled = harness.unhandled_requests();
    assert!(
        unhandled.is_empty(),
        "mock Discord swallowed production calls as 404: {unhandled:?}"
    );
}
