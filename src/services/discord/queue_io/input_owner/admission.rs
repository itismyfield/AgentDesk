//! Admission by a stable ticket: the caller fixes the ticket before recording its own intent, asks
//! again with it after Pending or a restart, and looks it up without admitting.
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmissionTicket(String);

impl AdmissionTicket {
    /// A fresh ticket, stored with the caller's intent before the owner is asked.
    pub fn new() -> Self {
        Self::default()
    }

    /// The ticket a caller stored earlier; the owner refuses one it cannot use.
    pub fn stored(raw: &str) -> Self {
        Self(raw.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for AdmissionTicket {
    fn default() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// The original is in the owner's durable custody under this ticket.
    Accepted(AdmissionTicket),
    /// Publication is unconfirmed. Not accepted, not consumed and not a refusal: the caller keeps
    /// its original and asks again with the same ticket.
    Pending(AdmissionTicket),
    /// Refused; the caller still holds its original.
    Rejected(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionState {
    Committed,
    Pending,
    Absent,
}

/// Where a committed ticket's original stands in the owner: the owner's own single definition.
pub use crate::services::turn_orchestrator::TurnBind;

#[cfg(any(test, feature = "test-support"))]
pub async fn admit(
    handle: &ChannelMailboxHandle,
    original: &PendingQueueItem,
    ticket: AdmissionTicket,
) -> Admission {
    match handle
        .v2_admit_ticket(original.clone(), ticket.0.clone())
        .await
    {
        Ok(_) => Admission::Accepted(ticket),
        Err(error) if error.is_pending() => Admission::Pending(ticket),
        Err(error) => Admission::Rejected(error.into()),
    }
}

/// Reads where the ticket stands; it never recovers, commits or admits.
pub async fn status(
    handle: &ChannelMailboxHandle,
    ticket: &AdmissionTicket,
) -> Result<AdmissionState, String> {
    let status = handle.v2_admission_status(ticket.0.clone()).await?;
    Ok(match (status.committed(), status.pending()) {
        (true, _) => AdmissionState::Committed,
        (false, true) => AdmissionState::Pending,
        (false, false) => AdmissionState::Absent,
    })
}

/// A ticket that names another original is an error, never one of the states.
pub async fn exact_turn(
    handle: &ChannelMailboxHandle,
    ticket: &AdmissionTicket,
    original: &PendingQueueItem,
) -> Result<TurnBind, String> {
    handle
        .v2_exact_turn(original.clone(), ticket.0.clone())
        .await
}

pub async fn admit_with_context(
    handle: &ChannelMailboxHandle,
    original: &PendingQueueItem,
    ticket: AdmissionTicket,
    context: serde_json::Value,
) -> Admission {
    // Only the restart command admits its greeting; no other ingress may borrow that source.
    if ChannelMailboxHandle::restart_seed_input(Some(&context)) {
        return Admission::Rejected("restart_seed_source_reserved".into());
    }
    admit_reserved(handle, original, ticket, context).await
}

/// The admission itself, for the one caller allowed a reserved source.
pub(super) async fn admit_reserved(
    handle: &ChannelMailboxHandle,
    original: &PendingQueueItem,
    ticket: AdmissionTicket,
    context: serde_json::Value,
) -> Admission {
    match handle
        .v2_admit_ticket_with_context(original.clone(), ticket.0.clone(), context)
        .await
    {
        Ok(_) => Admission::Accepted(ticket),
        Err(error) if error.is_pending() => Admission::Pending(ticket),
        Err(error) => Admission::Rejected(error.into()),
    }
}

#[cfg(test)]
mod tests {
    // Windows has no directory fsync, so the queued V2 owner these tests adopt refuses every commit.
    #![cfg(unix)]

    use super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::discord::runtime_store::{discord_pending_queue_root, durable_probe};
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::ChannelId;
    use std::path::PathBuf;

    fn input(id: u64, text: &str) -> PendingQueueItem {
        serde_json::from_value(
            serde_json::json!({"author_id":7,"message_id":id,"channel_id":7272,
            "source_message_ids":[id],"queued_generation":5,"text":text}),
        )
        .unwrap()
    }

    /// An actor whose V2 owner adopted the channel's queue file.
    async fn owner(
        registry: &ChannelMailboxRegistry,
        channel: u64,
    ) -> (ChannelMailboxHandle, PathBuf) {
        let dir = discord_pending_queue_root()
            .unwrap()
            .join("claude")
            .join("input-owner");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{channel}.json"));
        let handle = registry.handle(ChannelId::new(channel));
        handle
            .v2_adopt(path.clone(), "input-owner".into())
            .await
            .unwrap();
        (handle, path)
    }

    #[tokio::test]
    async fn pending_is_not_accepted_or_consumed() {
        let _root = TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let (handle, path) = owner(&registry, 727_391).await;
        let original = input(8_000_000_000_000_001_910, "routine prompt");
        let ticket = AdmissionTicket::new();
        let watch = durable_probe::Watch::new(
            &path,
            durable_probe::Plan {
                fail: vec![durable_probe::Step::ParentSync],
                ..Default::default()
            },
        );
        assert_eq!(
            admit(&handle, &original, ticket.clone()).await,
            Admission::Pending(ticket.clone()),
            "an unconfirmed publish is neither accepted nor refused"
        );
        assert_eq!(status(&handle, &ticket).await, Ok(AdmissionState::Pending));
        drop(watch);
        let stored = AdmissionTicket::stored(ticket.as_str());
        assert_eq!(
            admit(&handle, &original, stored).await,
            Admission::Accepted(ticket.clone())
        );
        assert_eq!(
            status(&handle, &ticket).await,
            Ok(AdmissionState::Committed)
        );
    }

    #[tokio::test]
    async fn a_ticket_never_names_a_second_original() {
        let _root = TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let (handle, _) = owner(&registry, 727_392).await;
        let ticket = AdmissionTicket::new();
        let first = input(8_000_000_000_000_001_920, "first body");
        assert_eq!(
            admit(&handle, &first, ticket.clone()).await,
            Admission::Accepted(ticket.clone())
        );
        // The same ticket with another body, and with another source, is refused without a write.
        for other in [
            input(8_000_000_000_000_001_920, "edited body"),
            input(8_000_000_000_000_001_921, "another input"),
        ] {
            let Admission::Rejected(reason) = admit(&handle, &other, ticket.clone()).await else {
                panic!("a reused ticket is refused");
            };
            assert!(reason.contains("another original"), "{reason}");
        }
        let queued = handle
            .v2_request(|slot| {
                let owner = slot.as_ref().ok_or("no owner")?;
                Ok((
                    owner.snapshot.items.len(),
                    owner.snapshot.admission_receipts.len(),
                ))
            })
            .await
            .unwrap();
        assert_eq!(queued, (1, 1));
        // Another channel's owner keeps its own receipts: the same ticket there is a separate admission.
        let (elsewhere, _) = owner(&registry, 727_393).await;
        assert_eq!(
            admit(&elsewhere, &first, ticket.clone()).await,
            Admission::Accepted(ticket)
        );
    }

    /// Only an armed attempt is the ticket's turn: before admission it is absent, and queued or
    /// reserved it is held but not armed.
    #[tokio::test]
    async fn the_exact_turn_is_the_attempt_armed_for_the_ticket_original() {
        let _root = TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let (handle, _) = owner(&registry, 727_394).await;
        let ticket = AdmissionTicket::new();
        let original = input(8_000_000_000_000_001_940, "routine prompt");
        let state = || exact_turn(&handle, &ticket, &original);
        assert_eq!(state().await, Ok(TurnBind::Absent));
        assert_eq!(
            admit(&handle, &original, ticket.clone()).await,
            Admission::Accepted(ticket.clone())
        );
        assert_eq!(state().await, Ok(TurnBind::NotArmed));
        handle
            .v2_reserve_head_for_tests("attempt-1", false)
            .await
            .unwrap();
        assert_eq!(
            state().await,
            Ok(TurnBind::NotArmed),
            "reserved is not armed"
        );
        handle.v2_arm_head_for_tests("attempt-1").await.unwrap();
        let Ok(TurnBind::Armed(turn)) = state().await else {
            panic!("the armed attempt is the ticket's turn");
        };
        assert!(turn.is("attempt-1", None) && !turn.is("attempt-2", None));
        let other = AdmissionTicket::new();
        assert_eq!(
            exact_turn(&handle, &other, &original).await,
            Ok(TurnBind::Absent)
        );
        let edited = input(8_000_000_000_000_001_940, "edited prompt");
        assert!(exact_turn(&handle, &ticket, &edited).await.is_err());
    }
}
