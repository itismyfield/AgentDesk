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
    if hold_once::effects_repeated(channel, episode) {
        return;
    }
    let id = ChannelId::new(channel);
    if error != "NotSent(\"owner_start_failed\")"
        && let Some(hold) = ingress::Hold::from_refusal(error)
    {
        #[cfg(test)]
        spy::note(channel, 0);
        ingress::handoff_held(shared, provider, id, original, hold).await;
    }
    if error.starts_with("NotSent(") {
        let handback = super::super::super::super::intake_gate::busy_inject::handback_originals;
        let originals = handback(shared, id, original).await;
        #[cfg(test)]
        spy::note(channel, 1);
        let note = super::super::super::busy_retry::note_unsent_front;
        note(shared, provider, id, &originals, result).await;
    }
}

/// Counts, per channel, the hold-notice candidates and handback markers a refusal reached.
#[cfg(test)]
pub(in crate::services::discord) mod spy {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    type AfterEffects = Box<dyn FnMut()>;

    thread_local! {
        static AFTER_EFFECTS: std::cell::RefCell<Option<(u64, AfterEffects)>> = const {
            std::cell::RefCell::new(None)
        };
    }

    pub fn on_settle(channel: u64, callback: impl FnMut() + 'static) -> impl Drop {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                AFTER_EFFECTS.with(|slot| slot.borrow_mut().take());
            }
        }
        AFTER_EFFECTS.with(|slot| {
            assert!(slot.replace(Some((channel, Box::new(callback)))).is_none());
        });
        Reset
    }

    pub(in super::super) fn after_settle(channel: u64) {
        AFTER_EFFECTS.with(|slot| {
            if let Some((_, callback)) = slot.borrow_mut().as_mut().filter(|(id, _)| *id == channel)
            {
                callback();
            }
        });
    }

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
