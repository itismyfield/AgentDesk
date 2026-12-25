#![cfg(unix)]
use super::admission::{Admission, AdmissionTicket, admit_reserved};
use super::drive::FrontClaim;
use crate::services::claude_tui::owner_input::Successor;
pub use crate::services::turn_orchestrator::SeedStatus;
use crate::services::turn_orchestrator::restart_operation::Operation;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem, RESTART_SEED_SOURCE,
};

pub const PROMPT: &str = "안녕하세요. 세션 재시작 완료.";

pub struct Seed {
    ticket: AdmissionTicket,
    original: PendingQueueItem,
    context: serde_json::Value,
}

pub enum Admitted {
    Created,
    Joined,
    Unconfirmed,
    Conflict,
    Refused(String),
}

pub struct Target<'a> {
    pub nonce: Option<&'a str>,
    pub dispatch: Option<&'a str>,
}

impl Seed {
    pub async fn of(mailbox: &ChannelMailboxHandle, operation: &Operation) -> Result<Self, String> {
        let (message, raw) = operation.seed_identity();
        let channel = operation.channel();
        let generation = crate::services::discord::runtime_store::process_generation();
        let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "author_id":1,"author_is_bot":true,"message_id":message,
            "source_message_ids":[message],"channel_id":channel,
            "queued_generation":generation,"text":PROMPT}))
        .map_err(|error| error.to_string())?;
        let stored = raw.clone();
        let original = mailbox
            .v2_request(move |slot| {
                slot.as_ref()
                    .ok_or("V2 not adopted")?
                    .retry_original(&stored, &original)
            })
            .await?;
        Ok(Self {
            ticket: AdmissionTicket::stored(&raw),
            original,
            context: serde_json::Value::Null,
        })
    }

    pub async fn status(&self, mailbox: &ChannelMailboxHandle) -> Result<SeedStatus, String> {
        mailbox.v2_seed_status(self.ticket.as_str().into()).await
    }

    pub async fn prior(
        mailbox: &ChannelMailboxHandle,
        operation: &Operation,
    ) -> Result<SeedStatus, String> {
        mailbox.v2_seed_status(operation.seed_identity().1).await
    }

    pub async fn admit(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        (command, requester): (&str, &str),
        target: Target<'_>,
    ) -> Admitted {
        if self.context.is_null() {
            let turn = format!(
                "discord:{}:{}",
                self.original.channel_id.unwrap_or_default(),
                self.original.message_id
            );
            self.context = serde_json::json!({"origin":"headless","turn_id":turn,
                "request_owner":1,"request_owner_name":requester,"source":RESTART_SEED_SOURCE,
                "metadata":{"command":command,"human_input":{"origin_id":self.ticket.as_str()},"restart_seed":{"operation":self.ticket.as_str(),
                    "target_nonce":target.nonce,"dispatch":target.dispatch}},
                "channel_name_hint":null,"is_dm":null});
        }
        let before = self.status(mailbox).await;
        let admitted = admit_reserved(
            mailbox,
            &self.original,
            self.ticket.clone(),
            self.context.clone(),
        );
        match admitted.await {
            Admission::Accepted(_) if before == Ok(SeedStatus::Absent) => {
                match mailbox
                    .v2_admission_context(self.original.clone(), self.ticket.as_str().into())
                    .await
                {
                    Ok(Some(context)) if context == self.context => Admitted::Created,
                    _ => Admitted::Joined,
                }
            }
            Admission::Accepted(_) => Admitted::Joined,
            Admission::Pending(_) => Admitted::Unconfirmed,
            Admission::Rejected(reason) if reason.starts_with("Conflict(") => Admitted::Conflict,
            Admission::Rejected(reason) => Admitted::Refused(reason),
        }
    }

    pub async fn withdraw(&self, mailbox: &ChannelMailboxHandle) {
        if let Err(error) = mailbox.v2_withdraw_seed(self.ticket.as_str().into()).await {
            tracing::warn!(%error, "restart greeting stays queued for its permit to refuse");
        }
    }

    pub async fn withdraw_confirmed(&self, mailbox: &ChannelMailboxHandle) -> Result<(), String> {
        if mailbox
            .v2_withdraw_seed(self.ticket.as_str().into())
            .await?
        {
            return Ok(());
        }
        match self.status(mailbox).await? {
            SeedStatus::Gone | SeedStatus::Absent => Ok(()),
            status => Err(format!(
                "restart greeting withdrawal unconfirmed: {status:?}"
            )),
        }
    }
}

pub fn target(context: &serde_json::Value) -> Target<'_> {
    let read = |key: &str| context["metadata"]["restart_seed"][key].as_str();
    Target {
        nonce: read("target_nonce"),
        dispatch: read("dispatch"),
    }
}

pub fn successor_nonce(context: &serde_json::Value) -> Option<&str> {
    context["metadata"]["restart_seed"]["successor_nonce"].as_str()
}

pub fn successor(mailbox: &ChannelMailboxHandle, claim: &FrontClaim) -> Successor {
    let (mailbox, front, number) = (mailbox.clone(), claim.front().clone(), claim.number());
    Box::new(move |nonce: &str| {
        let (front, nonce) = (front.clone(), nonce.to_owned());
        let record = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.record_seed_successor((&front, number), &nonce)
        });
        let handle = tokio::runtime::Handle::current();
        std::thread::scope(|s| s.spawn(|| handle.block_on(record)).join())
            .map_err(|_| "seed successor record panicked".to_string())?
    })
}

#[cfg(test)]
#[path = "restart_seed_tests.rs"]
mod tests;
