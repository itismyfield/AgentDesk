pub mod autonomous;
pub mod boot_recovery;
mod live;
pub(crate) use crate::services::tui_o::store::agy_delivery::plan;
pub mod projection;
pub mod recovery_ports;
mod saved_cards;
mod translate;

pub(in crate::services::chat) use live::running_transcript;
pub use live::{LatePort, LiveReplay, LiveTransport, hash_echo};

mod producer;
#[cfg(unix)]
pub(in crate::services::chat) use producer::resident_ready;
pub use producer::{
    ApprovedTurn, Placement, ProduceFailure, PromptHandedOff, REPLACE_REQUIRED_WAIT, can_reattach,
    for_discord_turn, keeps_own_conversation, number_conversation, official_ready, open_recorded,
    prepare_recorded, produce_recorded, recorded_conversation, recorded_resume_selector,
    replace_quiet, retire_recorded, stop_screen,
};

#[cfg(all(unix, any(test, feature = "test-support")))]
pub async fn observe_screen_for_tests(
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) {
    let gate = std::sync::Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
    gate.acquired();
    let screen = producer::hosted_screen(record, &gate, None).unwrap();
    screen.status().await.unwrap();
}

mod recovery;
#[cfg(windows)]
pub use recovery::scan_recorded_custody;
#[cfg(test)]
mod recorded_exit_tests;
#[cfg(test)]
#[cfg(unix)]
mod recorded_tests;
#[cfg(all(test, unix))]
mod relay_tests;
#[cfg(any(test, feature = "test-support"))]
pub use recovery::recover_custody;
pub use recovery::{
    SettledInput, Unfinished, close_for_clear, custody_for, custody_open, finish_live_recorded,
    finish_recorded, has_clear_work, idle_clear, idle_scan_complete, pending_for,
    record_custody_scan, settled_input, unfinished, unfinished_all, wait_for_channel_writers,
};

mod replay;
pub use plan::{DONE_FOOTER, Piece, Plan, hash};
pub use replay::{
    Effect, Entry, EntryPlace, Error, Evidence, Post, Projection, QueueEvidence, SteeredInputs,
    TranscriptMetadata, TranscriptSource, Transport, TurnLease,
};

#[cfg(all(test, unix))]
mod agy_delivery_tests;

#[cfg(all(test, unix))]
pub(crate) mod recovery_tests {
    use super::*;
    use crate::services::tui_o::ownership::OwnershipGate;
    pub(crate) use agy_delivery_tests::{
        Delivery, Settled, Wire, agy_screen_takes_people, check_timer_settlement, contents,
        finish_switch_reply, restarted_footer,
    };
    use std::num::NonZeroU64;

    pub(crate) fn share(wire: &Wire) -> Wire {
        live::LatePort::late_port(wire)
    }

    pub(crate) fn seal(
        root: &std::path::Path,
        prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
        seconds: Option<i64>,
    ) -> (
        crate::db::turns::TerminalOutcome,
        serde_json::Value,
        Vec<String>,
    ) {
        seal_with_inputs(root, prompt, seconds, &[])
    }

    pub(crate) fn seal_with_inputs(
        root: &std::path::Path,
        prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
        seconds: Option<i64>,
        inputs: &[String],
    ) -> (
        crate::db::turns::TerminalOutcome,
        serde_json::Value,
        Vec<String>,
    ) {
        let (key, execution) = prompt.ownership();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let source = (execution, inputs, None);
        let mut live =
            LiveReplay::reserve_recorded(root, &gate, epoch, lease, source, None).unwrap();
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        let start = chrono::DateTime::UNIX_EPOCH;
        let times = seconds.map(|n| (start, start + chrono::Duration::seconds(n)));
        let outcome = live
            .seal(prompt, times, Default::default(), None)
            .unwrap()
            .outcome();
        drop(live);
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root, key.destination.get());
        let states = states.unwrap();
        let state = states.iter().find(|state| state.lease() == lease).unwrap();
        let plan = Plan::restore(state).unwrap();
        assert_eq!(plan.outcome(), outcome);
        let to_post = plan.body.into_iter().map(|piece| piece.payload).collect();
        (outcome, serde_json::to_value(state).unwrap(), to_post)
    }

    pub(crate) async fn check_resume_footer(
        root: &std::path::Path,
        gate: &OwnershipGate,
        prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
        (context_lost, pairs): (bool, usize),
    ) {
        use agy_delivery_tests::Effects;

        let (key, execution) = prompt.ownership();
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let epoch = gate.acquired();
        let mut live =
            LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
                .unwrap();
        let plan = live.seal(prompt, None, Default::default(), None).unwrap();
        drop(live);
        let port = Wire::default();
        let effects = Effects::default();
        for _ in 0..2 {
            assert!(
                finish_recorded(root, gate, epoch, &plan, &port, &Delivery, &effects)
                    .await
                    .unwrap()
            );
        }
        let messages = port.messages.lock().unwrap();
        let (footer, body) = messages.split_last().unwrap();
        assert_eq!(body.len(), usize::from(plan.done_body().is_some()));
        assert!(body.iter().all(|message| message.content == "answer"));
        assert_eq!(
            footer.content.matches("최근 대화").count(),
            usize::from(pairs > 0)
        );
        if pairs > 0 {
            assert!(
                footer
                    .content
                    .contains(&format!("최근 대화 {pairs}개를 불러왔어요."))
            );
        }
        assert_eq!(
            footer
                .content
                .matches("이전 대화를 이어 가지 못했어요.")
                .count(),
            usize::from(context_lost)
        );
    }

    pub(crate) async fn check_recovered_delivery(
        root: &std::path::Path,
        launch: &crate::services::agy_acp::relay::launch::RelayLaunch,
        request: crate::services::agy_acp::relay::launch::RecordedRequest<'_>,
        gate: &OwnershipGate,
        answered: bool,
    ) {
        use crate::services::agy_acp::relay::launch::{RecordedObserver, prompt_recorded};
        use crate::services::agy_acp::relay::output::RecordedPrompt;
        use agy_delivery_tests::Effects;

        struct Observer<'a> {
            live: LiveReplay<'a>,
            plan: Option<Plan>,
        }
        impl RecordedObserver for Observer<'_> {
            fn may_recover(&self) -> bool {
                self.live.may_recover()
            }

            async fn discard(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }

            async fn bind(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }

            async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
                if prompt.terminal.is_some() {
                    self.plan = Some(
                        self.live
                            .seal(prompt, None, Default::default(), None)
                            .unwrap(),
                    );
                }
                Ok(())
            }
        }
        let lease = TurnLease {
            key: request.key,
            revision: NonZeroU64::MIN,
        };
        let epoch = gate.acquired();
        let execution = launch.header().execution_nonce;
        let live =
            LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
                .unwrap();
        let mut observer = Observer { live, plan: None };
        prompt_recorded(launch, request, (gate, epoch), &mut observer)
            .await
            .unwrap();
        let plan = observer.plan.unwrap();
        drop(observer.live);
        let port = Wire::default();
        let effects = Effects::default();
        for _ in 0..2 {
            assert!(
                finish_recorded(root, gate, epoch, &plan, &port, &Delivery, &effects)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            port.messages
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.content == "answer")
                .count(),
            usize::from(answered)
        );
    }
}
