use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmissionTicket(String);

impl AdmissionTicket {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stored(raw: &str) -> Self {
        Self(raw.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[cfg(unix)]
    pub(super) async fn retry_original(
        self,
        mailbox: &ChannelMailboxHandle,
        original: PendingQueueItem,
    ) -> Result<(PendingQueueItem, Self), String> {
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_ref().ok_or("V2 not adopted")?;
                Ok((owner.retry_original(self.as_str(), &original)?, self))
            })
            .await
    }
}

impl Default for AdmissionTicket {
    fn default() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Accepted(AdmissionTicket),
    Pending(AdmissionTicket),
    Rejected(String),
}

pub use crate::services::turn_orchestrator::TurnBind;
pub use crate::services::turn_orchestrator::queued_head::v2::source_admission::TicketStatus as AdmissionState;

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

pub async fn status(
    handle: &ChannelMailboxHandle,
    ticket: &AdmissionTicket,
) -> Result<AdmissionState, String> {
    handle.v2_admission_status(ticket.0.clone()).await
}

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
    if ChannelMailboxHandle::restart_seed_input(Some(&context)) {
        return Admission::Rejected("restart_seed_source_reserved".into());
    }
    admit_reserved(handle, original, ticket, context).await
}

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
        let (elsewhere, _) = owner(&registry, 727_393).await;
        assert_eq!(
            admit(&elsewhere, &first, ticket.clone()).await,
            Admission::Accepted(ticket)
        );
    }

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
