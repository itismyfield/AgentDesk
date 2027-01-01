use std::path::PathBuf;

use super::{Cause, Completion, Leaf, NoKey, refused};
use crate::services::claude_tui::busy_inject;
use crate::services::claude_tui::host_input::busy::BusyRefusal;
use crate::services::claude_tui::host_input::{BusyOperation, BusyOutcome};
use crate::services::claude_tui::owner_input;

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
            } = self;
            let pre_key_hold = owner_input::pre_key_hold_enabled(channel);
            if busy_inject::frame(&source, &author, &name, &nonce, &text) != frame {
                return Ok(Completion::frame_mismatch());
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
            Ok(match report.outcome {
                BusyOutcome::NotSent {
                    refusal,
                    wait,
                    probe,
                } => {
                    if let Some(probe) = probe {
                        let probe = match probe_guard {
                            Some(guard) => guard(probe),
                            None => probe,
                        };
                        super::super::held_watch::arm(channel, probe);
                    }
                    use busy_inject::Veto;
                    let cause = match &refusal {
                        BusyRefusal::Veto(veto) => match veto {
                            Veto::InvalidInput => Cause::Other,
                            Veto::LockContended => Cause::WriterBusy,
                            Veto::PaneUnavailable => Cause::PaneUnavailable,
                            Veto::NotBusy => Cause::NotBusy,
                            Veto::TranscriptUnavailable => Cause::TranscriptUnavailable,
                            Veto::LoadFailed => Cause::BufferUnavailable,
                        },
                        BusyRefusal::Owner => Cause::OwnerRefused,
                        BusyRefusal::TargetChanged => Cause::TargetChanged,
                        BusyRefusal::Target(_) | BusyRefusal::Other(_) => Cause::Other,
                    };
                    refused(NoKey::new(cause, refusal.detail()), wait, pre_key_hold)
                }
                BusyOutcome::Submitted => Completion::Submitted,
                BusyOutcome::Uncertain(detail) => Completion::WriteUncertain(alert(detail)),
                BusyOutcome::Stopped => {
                    owner_input::stop_took_gate();
                    Completion::WriteUncertain("stopped_before_key".into())
                }
            })
        })
    }
}
