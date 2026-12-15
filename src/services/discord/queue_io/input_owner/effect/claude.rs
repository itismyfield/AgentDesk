//! One owned Claude busy effect; the prepared host operation preserves its key-time guards.
use std::path::PathBuf;

use super::{Cause, Completion, DraftNotice, Leaf, NoKey, refused};
use crate::services::claude_tui::busy_inject;
use crate::services::claude_tui::host_input::busy::{BusyProbe, BusyWait, TARGET_CHANGED};
use crate::services::claude_tui::host_input::{BusyOperation, BusyOutcome, InputRefusal};
use crate::services::claude_tui::owner_input;
use crate::services::claude_tui::readiness::WaitCause;

pub type ProbeGuard = Box<
    dyn FnOnce(
            crate::services::claude_tui::host_input::busy::BusyProbe,
        ) -> crate::services::claude_tui::host_input::busy::BusyProbe
        + Send,
>;

pub struct BusyClaude {
    pub probe_guard: Option<ProbeGuard>,
    pub operation: BusyOperation,
    pub session: String,
    pub transcript: PathBuf,
    pub channel: u64,
    pub source: String,
    pub author: String,
    pub name: String,
    pub nonce: String,
    pub text: String,
    pub draft_notice: Option<DraftNotice>,
}

impl BusyClaude {
    pub fn leaf(self) -> Leaf {
        Box::new(move |frame| {
            let Self {
                operation,
                probe_guard,
                session,
                transcript,
                channel,
                source,
                author,
                name,
                nonce,
                text,
                draft_notice,
            } = self;
            let pre_key_hold = owner_input::pre_key_hold_enabled(channel);
            if busy_inject::frame(&source, &author, &name, &nonce, &text) != frame {
                owner_input::vetoed("frame_mismatch");
                return Ok(Completion::NotSent(NoKey::new(
                    Cause::Other,
                    "frame_mismatch",
                )));
            }
            let request = busy_inject::Request {
                session: &session,
                transcript: &transcript,
                source: &source,
                author: &author,
                name: &name,
                nonce: &nonce,
                text: &text,
            };
            let host = operation.host_tag();
            #[cfg(any(test, feature = "test-support"))]
            capture_gate(channel);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                operation.submit(&request)
            }));
            let alert = |detail: &str| {
                let mut payload = serde_json::json!({
                    "detail": detail, "nonce": nonce, "source": source,
                    "tmux_session": session, "owner": true,
                });
                if let Some(host) = host {
                    payload["host"] = host.into();
                }
                tracing::warn!(channel_id = channel, %payload, "owner busy input unconfirmed");
                crate::services::observability::events::record_simple(
                    "busy_inject_unconfirmed",
                    Some(channel),
                    Some("claude"),
                    payload,
                );
                detail.to_string()
            };
            let report = match outcome {
                Ok(report) => report,
                Err(_) => return Ok(Completion::WriteUncertain(alert("executor_failed"))),
            };
            if report.draft_unproven
                && let Some(notice) = draft_notice
            {
                tracing::info!(channel_id = channel, %nonce, "owned paste met an unparked draft");
                notice();
            }
            let no_key = |cause, detail: String, wait, probe: Option<BusyProbe>| {
                if let Some(probe) = probe {
                    let probe = match probe_guard {
                        Some(guard) => guard(probe),
                        None => probe,
                    };
                    super::super::held_watch::arm(channel, probe);
                }
                refused(NoKey::new(cause, detail), wait, pre_key_hold)
            };
            Ok(match report.outcome {
                BusyOutcome::NotSent { veto, wait, probe } => {
                    use busy_inject::Veto;
                    let cause = match veto {
                        Veto::InvalidInput => Cause::Other,
                        Veto::LockContended => Cause::WriterBusy,
                        Veto::PaneUnavailable => Cause::PaneUnavailable,
                        Veto::Modal => Cause::Modal,
                        Veto::NotBusy => Cause::NotBusy,
                        Veto::TranscriptUnavailable => Cause::TranscriptUnavailable,
                        Veto::LoadFailed => Cause::BufferUnavailable,
                        Veto::CopyMode => Cause::CopyMode,
                    };
                    no_key(cause, format!("{veto:?}"), wait, probe)
                }
                BusyOutcome::TargetRefused(refusal) => {
                    let cause = match refusal {
                        InputRefusal::Waits(WaitCause::Modal) => Cause::Dialog,
                        _ => Cause::Other,
                    };
                    no_key(
                        cause,
                        format!("input_target_refused: {refusal:?}"),
                        BusyWait::Never,
                        None,
                    )
                }
                BusyOutcome::OwnerRefused => no_key(
                    Cause::OwnerRefused,
                    "owner_refused".into(),
                    BusyWait::Never,
                    None,
                ),
                BusyOutcome::Refused(detail) => no_key(Cause::Other, detail, BusyWait::Never, None),
                BusyOutcome::TargetChanged(probe) => no_key(
                    Cause::TargetChanged,
                    TARGET_CHANGED.into(),
                    BusyWait::Unproven,
                    Some(probe),
                ),
                BusyOutcome::Submitted => Completion::Submitted,
                BusyOutcome::Failed(detail) => Completion::Failed(alert(detail)),
                BusyOutcome::Uncertain(detail) => Completion::WriteUncertain(alert(detail)),
                BusyOutcome::Stopped => {
                    owner_input::stop_took_gate();
                    Completion::WriteUncertain("stopped_before_key".into())
                }
            })
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
type CaptureGate = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);
#[cfg(any(test, feature = "test-support"))]
static CAPTURE_GATES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, CaptureGate>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
pub fn pause_capture(
    channel: u64,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered, observed) = tokio::sync::oneshot::channel();
    let (release, resumed) = std::sync::mpsc::channel();
    assert!(
        CAPTURE_GATES
            .lock()
            .unwrap()
            .insert(channel, (entered, resumed))
            .is_none()
    );
    (observed, release)
}

#[cfg(any(test, feature = "test-support"))]
fn capture_gate(channel: u64) {
    let gate = CAPTURE_GATES.lock().unwrap().remove(&channel);
    if let Some((entered, resumed)) = gate {
        let _ = entered.send(());
        adk_test_support::test_support::wait::recv_within(
            &resumed,
            std::time::Duration::from_secs(30),
        );
    }
}
