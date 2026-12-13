//! A person's refused front owes its queue-hold notice and handback marker once per hold: a
//! re-judgement of the hold the drive already ended in repeats neither.
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::queue_io::input_ingress as ingress;
use crate::services::discord::queue_io::input_owner::drive::Front;
use crate::services::discord::queue_io::input_owner::hold_once;
use crate::services::discord::queue_io::input_owner::refusal::{InputRefusal, Kind};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

pub(super) async fn settle(
    (shared, provider): (&Arc<SharedData>, &ProviderKind),
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    original: &Front,
    result: &Result<(), InputRefusal>,
) {
    let Err(error) = result else {
        return;
    };
    let episode = hold_once::Episode::of(mailbox, channel, original, error);
    if hold_once::effects_repeated(channel, episode) {
        return;
    }
    let id = ChannelId::new(channel);
    if let Some(hold) = error.hold() {
        #[cfg(any(test, feature = "test-support"))]
        spy::note(channel, 0);
        ingress::handoff_held(shared, provider, id, original, hold).await;
    }
    if error.kind() == Kind::Unsent {
        let handback = super::super::super::super::intake_gate::busy_inject::handback_originals;
        let originals = handback(shared, id, original).await;
        #[cfg(any(test, feature = "test-support"))]
        spy::note(channel, 1);
        let note = super::super::super::busy_retry::note_unsent_front;
        note(shared, provider, id, &originals, result).await;
    }
}

/// Counts, per channel, the hold-notice candidates and handback markers a refusal reached.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) mod spy {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static SEEN: LazyLock<Mutex<HashMap<u64, [usize; 2]>>> = LazyLock::new(Mutex::default);

    pub(super) fn note(channel: u64, effect: usize) {
        SEEN.lock().unwrap().entry(channel).or_default()[effect] += 1;
    }

    /// The (notice candidates, markers) `channel` reached so far.
    pub fn seen(channel: u64) -> (usize, usize) {
        let [notices, markers] = SEEN
            .lock()
            .unwrap()
            .get(&channel)
            .copied()
            .unwrap_or_default();
        (notices, markers)
    }
}
