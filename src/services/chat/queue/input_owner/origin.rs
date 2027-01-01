use crate::domain::agent_handoff::InterruptPolicy;
use crate::services::turn_orchestrator::PendingQueueItem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    Discord,
    Imessage,
    Decision,
    HttpStart,
    EffortContinue,
    RestartSeed,
    Routine,
    #[cfg(any(test, feature = "test-support"))]
    DirectHeadless,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution {
    LocalTui,
    RemoteTui,
    Acp,
    Process,
    NonTuiProvider,
}

pub(in crate::services::chat) fn joins_text(text: &str) -> bool {
    !crate::services::chat::actions::is_text_command(text)
        && !crate::services::agy_acp::plan::independent_task(text)
}

pub(in crate::services::chat) fn steerable(item: &PendingQueueItem) -> bool {
    item.queued_execution().is_none_or(|context| {
        InputOrigin::from_context(Some(context)) == InputOrigin::Imessage
            && !InterruptPolicy::waits_for_turn(context.get("metadata"))
    }) && !item.author_is_bot
        && item.pending_uploads.is_empty()
        && !item.text.trim().is_empty()
        && joins_text(&item.text)
}

impl InputOrigin {
    pub fn is_person(self) -> bool {
        matches!(self, Self::Discord | Self::Imessage | Self::Decision)
    }

    pub fn requires_restart_boundary(self) -> bool {
        matches!(self, Self::EffortContinue | Self::RestartSeed)
    }

    pub fn from_context(context: Option<&serde_json::Value>) -> Self {
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        if ChannelMailboxHandle::effort_input(context) {
            return Self::EffortContinue;
        }
        if ChannelMailboxHandle::restart_seed_input(context) {
            return Self::RestartSeed;
        }
        if ChannelMailboxHandle::person_input(context) {
            return match context {
                None => Self::Discord,
                Some(context) if ChannelMailboxHandle::decision_input(context) => Self::Decision,
                Some(_) => Self::Imessage,
            };
        }
        match context.map(|context| context["origin"].as_str()) {
            Some(Some("headless")) => Self::HttpStart,
            _ => Self::Routine,
        }
    }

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

    pub fn person_identity(
        channel: u64,
        source: Option<&str>,
        metadata: Option<&serde_json::Value>,
    ) -> Option<(u64, String)> {
        crate::domain::agent_handoff::is_person_input(source, metadata)
            .then(|| Self::stable_identity(channel, source, metadata))
            .flatten()
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    fn headless(source: &str, metadata: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"origin": "headless", "source": source, "metadata": metadata})
    }

    #[test]
    fn decision_origin_is_a_person_input_only_under_an_event_origin() {
        let event = "decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e";
        let marked = |source: &str, origin: &str| serde_json::json!({"human_input": {"source": source, "origin_id": origin}});
        let input = |origin: &str| marked("decision", origin);
        for origin in [event.to_string(), format!("{event}:opinion:42")] {
            let context = headless("decision", input(&origin));
            let read = InputOrigin::from_context(Some(&context));
            assert_eq!(read, InputOrigin::Decision, "{origin}");
            assert!(read.is_person());
        }
        let mut routine = input(event);
        routine["routine_id"] = "r1".into();
        let others = [
            headless("decision", serde_json::json!({})),
            headless("decision", routine),
            headless("external", input(event)),
        ];
        for context in others {
            let read = InputOrigin::from_context(Some(&context));
            assert!(!read.is_person(), "{context}");
            assert_ne!(read, InputOrigin::Decision, "{context}");
        }
        for origin in [":opinion:", ":extra"].map(|tail| format!("{event}{tail}")) {
            let read = InputOrigin::from_context(Some(&headless("decision", input(&origin))));
            assert_ne!(read, InputOrigin::Decision, "{origin}");
        }
        let imessage = headless("imessage", marked("imessage", "guid-1"));
        assert_eq!(
            InputOrigin::from_context(Some(&imessage)),
            InputOrigin::Imessage
        );
    }

    #[test]
    fn only_new_apps_must_name_themselves_and_number_their_input() {
        let human = |fields: serde_json::Value| serde_json::json!({"human_input": fields});
        let routine = serde_json::json!({"routine_id": "r1"});
        let rows = [
            ("imessage", serde_json::json!({}), true),
            (
                "imessage",
                human(serde_json::json!({"origin_id": "guid-1"})),
                true,
            ),
            ("imessage", routine, false),
            (
                "a2ui_card",
                human(serde_json::json!({"source": "a2ui_card"})),
                true,
            ),
            (
                "phone",
                human(serde_json::json!({"source": "phone", "origin_id": "p-1"})),
                true,
            ),
            (
                "phone",
                human(serde_json::json!({"source": "phone"})),
                false,
            ),
            (
                "phone",
                human(serde_json::json!({"origin_id": "p-1"})),
                false,
            ),
        ];
        for (source, metadata, person) in rows {
            let context = headless(source, metadata);
            let read = InputOrigin::from_context(Some(&context));
            assert_eq!(read.is_person(), person, "{context}");
        }
    }
}
