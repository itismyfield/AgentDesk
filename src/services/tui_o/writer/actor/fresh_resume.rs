//! Rescope only at a new proven root, with no work or reader obligation left in flight.

use super::*;
use crate::services::provider::ProviderRuntimeExt;
use crate::services::tui_prompt_dedupe::clear_relaunch;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Rescope {
    Unchanged,
    Changed,
    Busy,
}

#[cfg(any(test, feature = "test-support"))]
static WORK: (AtomicUsize, std::sync::atomic::AtomicBool) = (
    AtomicUsize::new(0),
    std::sync::atomic::AtomicBool::new(false),
);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BEFORE_SCOPE_ATTEMPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn note_work(owed: usize, unsealed: bool) {
    WORK.0.store(owed, Ordering::SeqCst);
    WORK.1.store(unsealed, Ordering::SeqCst);
}

#[cfg(any(test, feature = "test-support"))]
pub fn work_for_tests() -> (usize, bool) {
    (WORK.0.load(Ordering::SeqCst), WORK.1.load(Ordering::SeqCst))
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) fn rescope(&mut self) -> Rescope {
        if self.verified.is_none() {
            self.deriver.track_owed_coords();
        }
        if self.sources.transition_provider()
            != crate::services::tui_o::shadow::ShadowProvider::Codex
        {
            return Rescope::Unchanged;
        }
        let selection = self.writer.suspension.clone();
        let nonce = selection.nonce();
        let channel = self.writer.channel();
        if !clear_relaunch::fresh_scope_pending(channel, nonce.as_deref()) {
            return Rescope::Unchanged;
        }
        let quiescent = self.owed.is_empty()
            && !self.deriver.has_unsealed()
            && !self.deriver.has_pending_projection_probe()
            && !self.writer.has_local_retry()
            && self.writer.resume_pieces().is_empty()
            && self.writer.store().ledger().unresolved().is_none()
            && !self.transitions.has_apply_job()
            && self.sources.quiescent_for_rescope();
        let sources: Vec<_> = self
            .writer
            .store()
            .cursors()
            .map(|cursor| cursor.source.clone())
            .collect();
        let mut persisted = Ok(());
        #[cfg(any(test, feature = "test-support"))]
        if let Some(enter) = BEFORE_SCOPE_ATTEMPT.with_borrow_mut(Option::take) {
            enter();
        }
        let result = clear_relaunch::with_fresh_scope(
            channel,
            nonce.as_deref(),
            &sources,
            quiescent,
            |nonce, denied| {
                let changed = !denied.is_empty();
                persisted = selection.install(self.writer.store(), nonce, denied);
                if changed && persisted.is_ok() {
                    self.sources.reset_for_rescope();
                }
            },
        );
        if let Err(error) = persisted {
            self.writer.stop(WriterAlarm::Halted {
                detail: format!("fresh selection write: {error:?}"),
            });
            return Rescope::Unchanged;
        }
        match result {
            Ok(changed) => {
                self.scope_hold = None;
                if changed {
                    let boot_cross_nonce =
                        self.boot_previous_nonce.take().is_some_and(|previous| {
                            selection.nonce().is_some_and(|current| current != previous)
                        });
                    if boot_cross_nonce {
                        tracing::warn!(
                            channel,
                            reason = "cross_nonce_boot_rescope",
                            "[tui_o] previous incarnation remains suspended"
                        );
                        let incident = format!("cross_nonce_boot_rescope:{}", uuid::Uuid::new_v4());
                        let remember = true;
                        if remember {
                            self.waiting.incident = Some(incident.clone());
                        }
                        self.writer.alarm(WriterAlarm::WaitingTooLong {
                            incident,
                            ready: self.owed.len(),
                            prepared: None,
                        });
                    }
                    self.deriver = configured_writer_deriver(
                        &mut self.writer,
                        crate::services::tui_o::shadow::ShadowProvider::Codex,
                    );
                    if self.verified.is_none() {
                        self.deriver.track_owed_coords();
                    }
                }
                if changed {
                    Rescope::Changed
                } else {
                    Rescope::Unchanged
                }
            }
            Err(clear_relaunch::FRESH_SCOPE_BUSY) => Rescope::Busy,
            Err(reason) => {
                if self.scope_hold != Some(reason) {
                    tracing::info!(channel, reason, "[tui_o] source resume held");
                    self.scope_hold = Some(reason);
                    if reason == "new_root_waiting" {
                        let prepared = self
                            .writer
                            .store()
                            .ledger()
                            .unresolved()
                            .map(|(serial, _)| serial);
                        let incident = format!("new_root_waiting:{}", uuid::Uuid::new_v4());
                        let remember = true;
                        if remember {
                            self.waiting.incident = Some(incident.clone());
                        }
                        self.writer.alarm(WriterAlarm::WaitingTooLong {
                            incident,
                            ready: self.owed.len(),
                            prepared,
                        });
                    }
                }
                Rescope::Unchanged
            }
        }
    }
}

pub(super) fn configured_writer_deriver<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
    writer: &mut ChannelWriter<P, L, A>,
    provider: ShadowProvider,
) -> UnitDeriver {
    let profile = writer.codex_profile_for_sessions();
    let check = writer.codex_subscription_check();
    configured_deriver(writer.channel(), provider, writer.store().ledger())
        .with_codex_quota_profile(profile, check)
}

/// Startup and incarnation rebuilds retain the same durable projection dispositions.
pub(in crate::services::tui_o::writer) fn configured_deriver(
    channel: u64,
    provider: ShadowProvider,
    ledger: &crate::services::tui_o::store::ledger::LedgerState,
) -> UnitDeriver {
    let inputs = super::super::pieces::ToolCardInputs {
        known: ledger.non_card_tool_keys(),
        recorded_cards: ledger.card_tool_keys(),
        switch: crate::services::tui_o::store::tool_card_switch::ToolCardSwitch::for_channel(
            channel,
        ),
    };
    let summary = super::super::pieces::SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.disposed_unit_hashes(),
        context_window: (provider == ShadowProvider::Claude)
            .then(|| crate::services::provider::ProviderKind::Claude.resolve_context_window(None)),
    };
    UnitDeriver::new(channel, provider)
        .with_input_notices(super::super::input_notices::Projection::for_provider(
            channel, provider,
        ))
        .with_tool_cards(inputs)
        .restore_tool_cards(ledger)
        .with_turn_summary(summary)
        .with_tool_images(ledger.tool_result_keys())
}
