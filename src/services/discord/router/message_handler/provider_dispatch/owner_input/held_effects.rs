//! A person's refused front owes its queue-hold notice and handback marker once per hold: a
//! re-judgement of the hold the drive already ended in repeats neither.
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::queue_io::input_ingress as ingress;
use crate::services::discord::queue_io::input_owner::drive::Front;
use crate::services::discord::queue_io::input_owner::hold_once;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

pub(super) async fn settle(
    (shared, provider): (&Arc<SharedData>, &ProviderKind),
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    original: &Front,
    result: &Result<(), String>,
) {
    let Err(error) = result else {
        return;
    };
    let episode = hold_once::Episode::of(mailbox, channel, original, error);
    if hold_once::repeats(channel, &episode) {
        return;
    }
    let id = ChannelId::new(channel);
    if error != "NotSent(\"owner_start_failed\")"
        && let Some(hold) = ingress::Hold::from_refusal(error)
    {
        ingress::handoff_held(shared, provider, id, original, hold).await;
    }
    if error.starts_with("NotSent(") {
        let handback = super::super::super::super::intake_gate::busy_inject::handback_originals;
        let originals = handback(shared, id, original).await;
        let note = super::super::super::busy_retry::note_unsent_front;
        note(shared, provider, id, &originals, result).await;
    }
}
