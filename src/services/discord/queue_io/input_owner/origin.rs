#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    Discord,
    Imessage,
    /// A selection or opinion the Decision service approved; its origin names the PG event.
    Decision,
    HttpStart,
    EffortContinue,
    /// The greeting an authorized restart command queued; only its durable bind names it.
    RestartSeed,
    Routine,
    #[cfg(any(test, feature = "test-support"))]
    DirectHeadless,
}

/// The verified execution of the target, never read from an origin name or a source string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution {
    LocalTui,
    /// A TUI on another node: placement hands it to that node's owner.
    RemoteTui,
    Acp,
    Process,
    NonTuiProvider,
}

impl InputOrigin {
    pub fn is_person(self) -> bool {
        matches!(self, Self::Discord | Self::Imessage | Self::Decision)
    }

    pub fn requires_restart_boundary(self) -> bool {
        matches!(self, Self::EffortContinue | Self::RestartSeed)
    }

    /// Old headless iMessage contexts and new ones follow the same person policy as the queue.
    pub fn from_context(context: Option<&serde_json::Value>) -> Self {
        if super::effort_continue::is_continuation(context) {
            return Self::EffortContinue;
        }
        if crate::services::turn_orchestrator::ChannelMailboxHandle::restart_seed_input(context) {
            return Self::RestartSeed;
        }
        if crate::services::turn_orchestrator::ChannelMailboxHandle::person_input(context) {
            return match context {
                None => Self::Discord,
                Some(context)
                    if crate::services::turn_orchestrator::ChannelMailboxHandle::decision_input(
                        context,
                    ) =>
                {
                    Self::Decision
                }
                Some(_) => Self::Imessage,
            };
        }
        match context.map(|context| context["origin"].as_str()) {
            Some(Some("headless")) => Self::HttpStart,
            _ => Self::Routine,
        }
    }

    /// A channel and the original GUID fix both the reservation and admission across retries.
    pub fn imessage_identity(
        channel: u64,
        source: Option<&str>,
        metadata: Option<&serde_json::Value>,
    ) -> Option<(u64, String)> {
        if source != Some("imessage") {
            return None;
        }
        let metadata = metadata?;
        if metadata.get("routine_id").is_some() {
            return None;
        }
        let guid = metadata.pointer("/human_input/origin_id")?.as_str()?;
        if guid.is_empty() {
            return None;
        }
        Some(Self::hashed_identity(
            b"imessage-input:",
            channel,
            guid,
            "imsg",
        ))
    }

    /// One domain's message id and ticket for a channel and an origin key.
    fn hashed_identity(domain: &[u8], channel: u64, key: &str, tag: &str) -> (u64, String) {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(channel.to_be_bytes());
        hash.update(key.as_bytes());
        let digest = hash.finalize();
        let message = u64::from_be_bytes(digest[..8].try_into().expect("eight bytes")) | (1 << 63);
        (message, format!("{tag}-{}", hex::encode(&digest[..28])))
    }

    /// The Decision counterpart under its own domain: the channel and the event origin fix the
    /// message and the ticket, never the session that was current when the request was made.
    pub fn decision_identity(
        channel: u64,
        source: Option<&str>,
        metadata: Option<&serde_json::Value>,
    ) -> Option<(u64, String)> {
        if source != Some(crate::db::decisions::SOURCE) {
            return None;
        }
        let origin = metadata?.pointer("/human_input/origin_id")?.as_str()?;
        crate::db::decisions::event_of_origin(origin)?;
        Some(Self::hashed_identity(
            b"decision-input:",
            channel,
            origin,
            crate::db::decisions::TICKET_TAG,
        ))
    }

    /// The identity an input's own origin fixes, whichever domain names it.
    pub fn stable_identity(
        channel: u64,
        source: Option<&str>,
        metadata: Option<&serde_json::Value>,
    ) -> Option<(u64, String)> {
        Self::imessage_identity(channel, source, metadata)
            .or_else(|| Self::decision_identity(channel, source, metadata))
            .or_else(|| {
                let metadata = metadata?;
                let key = metadata.pointer("/human_input/origin_id")?.as_str()?.trim();
                (!key.is_empty() && !key.starts_with("dlg:"))
                    .then(|| Self::hashed_identity(b"http-start-origin:", channel, key, "start"))
            })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 8] = [
        Self::Discord,
        Self::Imessage,
        Self::Decision,
        Self::HttpStart,
        Self::EffortContinue,
        Self::RestartSeed,
        Self::Routine,
        Self::DirectHeadless,
    ];
}

impl Execution {
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 5] = [
        Self::LocalTui,
        Self::RemoteTui,
        Self::Acp,
        Self::Process,
        Self::NonTuiProvider,
    ];

    pub fn owner_takes(self, _origin: InputOrigin) -> bool {
        matches!(self, Self::LocalTui | Self::RemoteTui | Self::Acp)
    }
}

#[cfg(unix)]
pub fn channel_input(origin: InputOrigin, context: Option<&serde_json::Value>) -> bool {
    !origin.requires_restart_boundary()
        && origin != InputOrigin::Routine
        && !context.is_some_and(|c| c["metadata"]["routine_id"].is_string())
}

#[cfg(unix)]
pub fn joins_acp_turn(
    item: &crate::services::turn_orchestrator::PendingQueueItem,
    kept: Option<&serde_json::Value>,
) -> bool {
    use crate::domain::agent_handoff::InterruptPolicy;
    use crate::services::agy_acp::plan::independent_task;
    let metadata = kept.and_then(|context| context.get("metadata"));
    let source = kept.and_then(|context| context["source"].as_str());
    let owes_reply =
        crate::services::imsg_reply::with_started_contract(None, source, metadata).is_some();
    !owes_reply
        && !independent_task(
            &crate::services::provider::ProviderKind::Antigravity,
            &item.text,
        )
        && channel_input(InputOrigin::from_context(kept), kept)
        && !InterruptPolicy::waits_for_turn(metadata)
        && !metadata.is_some_and(|fields| {
            fields["silent"] == true
                || !fields["delivery_bot"].is_null()
                || !fields["routine_run_id"].is_null()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headless(source: &str, metadata: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"origin": "headless", "source": source, "metadata": metadata})
    }

    #[test]
    fn decision_origin_is_a_person_input_only_under_an_event_origin() {
        let event = "decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e";
        let input = |origin: &str| serde_json::json!({"human_input": {"origin_id": origin}});
        for origin in [event.to_string(), format!("{event}:opinion:42")] {
            let context = headless("decision", input(&origin));
            let read = InputOrigin::from_context(Some(&context));
            assert_eq!(read, InputOrigin::Decision, "{origin}");
            assert!(read.is_person());
        }
        // The source name alone, a malformed event, or a routine's metadata is not a Decision.
        let mut routine = input(event);
        routine["routine_id"] = "r1".into();
        let others = [
            headless("decision", serde_json::json!({})),
            headless("decision", input("decision:not-a-uuid")),
            headless("decision", input(&format!("{event}:opinion:"))),
            headless("decision", input(&format!("{event}:extra"))),
            headless("decision", routine),
            headless("external", input(event)),
        ];
        for context in others {
            let read = InputOrigin::from_context(Some(&context));
            assert!(!read.is_person(), "{context}");
            assert_ne!(read, InputOrigin::Decision, "{context}");
        }
        let imessage = headless("imessage", input("guid-1"));
        assert_eq!(
            InputOrigin::from_context(Some(&imessage)),
            InputOrigin::Imessage
        );
    }
}
