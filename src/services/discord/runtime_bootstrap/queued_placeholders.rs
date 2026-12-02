use super::super::*;

/// codex review round-6 P2 (#1332): outcome of filtering loaded
/// queued-placeholder mappings against the live mailbox queue.
///
/// `live` is the surviving set ready to be inserted into
/// `SharedData::queued_placeholders`. `channels_with_stale` is the unique
/// channel ids that had at least one mapping pruned — the bootstrap path
/// rewrites their on-disk snapshot so the next restart does not resurrect
/// the stale rows. `stale_count` is purely informational for the FLUSH
/// log line.
///
/// codex review round-7 P2 (#1332): `stale_cards` carries the
/// `(channel_id, user_msg_id, placeholder_msg_id)` tuples for every
/// mapping the filter pruned. The bootstrap caller, after rewriting the
/// disk snapshot, walks these tuples and best-effort calls
/// `delete_message` on Discord — without this, the visible
/// `📬 메시지 대기 중` cards would stay forever (the mapping that owned
/// them was just pruned, so no future dispatch / queue-exit event can
/// reach them). Per-message failures are logged and otherwise tolerated:
/// the bot may not have a fully-initialised gateway at the exact
/// startup moment, in which case the unreachable cards remain visible
/// until the user dismisses them — strictly less severe than the bug
/// report (`📬` cards stuck forever even when the bot has been online
/// for hours).
pub(in crate::services::discord) struct FilteredQueuedPlaceholders {
    pub(in crate::services::discord) live: Vec<((ChannelId, MessageId), MessageId)>,
    pub(in crate::services::discord) channels_with_stale: std::collections::HashSet<ChannelId>,
    pub(in crate::services::discord) stale_count: usize,
    pub(in crate::services::discord) stale_cards: Vec<(ChannelId, MessageId, MessageId)>,
}

/// codex review round-6 P2 (#1332): drop any restored queued-placeholder
/// mapping whose `(channel_id, user_msg_id)` is no longer present in the
/// live mailbox queue snapshot. This runs AFTER the restart pending-queue
/// restore (which rebuilds `intervention_queue` from disk) and BEFORE
/// `kickoff_idle_queues`, so the live set captures both pending-queue
/// restored items and any catch-up message that landed earlier in the
/// startup pipeline.
///
/// A mapping is "stale" when startup skipped or superseded its source
/// message before placeholder restoration ran — for instance, the channel
/// is no longer owned, the sender is no longer allowed, the item was
/// pruned as a duplicate, or it overflowed the queue cap. Without this
/// filter, the `📬 메시지 대기 중` card and its sidecar row would never
/// reach a dispatch or queue-exit event, leaving them stale forever.
pub(in crate::services::discord) fn filter_restored_queued_placeholders(
    loaded: std::collections::HashMap<(ChannelId, MessageId), MessageId>,
    live_queue_ids: &std::collections::HashMap<ChannelId, std::collections::HashSet<u64>>,
) -> FilteredQueuedPlaceholders {
    let mut live: Vec<((ChannelId, MessageId), MessageId)> = Vec::new();
    let mut channels_with_stale: std::collections::HashSet<ChannelId> =
        std::collections::HashSet::new();
    let mut stale_count = 0usize;
    let mut stale_cards: Vec<(ChannelId, MessageId, MessageId)> = Vec::new();
    for ((channel_id, user_msg_id), placeholder_msg_id) in loaded {
        let in_live_queue = live_queue_ids
            .get(&channel_id)
            .map(|ids| ids.contains(&user_msg_id.get()))
            .unwrap_or((match rb_mutation_id(&[381]) {
381 => { /* MUT_CASE 381 */ true },
_ => { false }
}));
        if (match rb_mutation_id(&[382]) {
382 => { /* MUT_CASE 382 */ !(in_live_queue) },
_ => { in_live_queue }
}) {
            live.push(((channel_id, user_msg_id), placeholder_msg_id));
        } else {
            stale_count += (match rb_mutation_id(&[383]) {
383 => { /* MUT_CASE 383 */ 2 },
_ => { 1 }
});
            match rb_mutation_id(&[384]) {
384 => { /* MUT_CASE 384 */ if false { channels_with_stale.insert(channel_id); } },
_ => { channels_with_stale.insert(channel_id); }
};
            // codex review round-7 P2 (#1332): retain the tuple so the
            // bootstrap caller can issue a best-effort
            // `delete_message` after the disk rewrite. Round-6 dropped
            // the placeholder id at this point, which left every
            // pruned `📬` card visible forever.
            stale_cards.push((channel_id, user_msg_id, placeholder_msg_id));
            tracing::debug!(
                channel_id = channel_id.get(),
                user_msg_id = user_msg_id.get(),
                placeholder_msg_id = placeholder_msg_id.get(),
                "queued_placeholder restore: pruning stale mapping with no live queue entry"
            );
        }
    }
    FilteredQueuedPlaceholders {
        live,
        channels_with_stale,
        stale_count,
        stale_cards,
    }
}

/// codex review round-7 P2 (#1332): best-effort cleanup of the visible
/// `📬 메시지 대기 중` Discord cards whose persisted mapping the round-6
/// filter pruned. Runs AFTER `kickoff_idle_queues` so the gateway-driven
/// HTTP path has had a chance to settle. Per-message failures are logged
/// (including 404 / 403, e.g. the channel has been deleted or the bot
/// can no longer see it) and otherwise tolerated — leaving a card
/// undismissed is strictly better than crashing bootstrap.
///
/// The deletion is dispatched through the small
/// `StalePlaceholderDeleter` indirection so unit tests can substitute a
/// recorder without spinning up a real serenity HTTP client.
/// #5035 (A8): a stale *owner* does not imply the *card* is unowned — the same
/// card can be the only card of a live, cardless entry on that channel. Each
/// card is therefore re-decided by `queued_card_gate` here, at delete time, so
/// the snapshot it reads is the freshest one available.
pub(in crate::services::discord) async fn delete_stale_queued_placeholder_cards(
    http: &Arc<serenity::Http>,
    shared: &SharedData,
    stale_cards: &[(ChannelId, MessageId, MessageId)],
) {
    let deleter = SerenityStalePlaceholderDeleter { http: http.clone() };
    match rb_mutation_id(&[385]) {
385 => { /* MUT_CASE 385 */ if false { delete_stale_queued_placeholder_cards_with(&deleter, shared, stale_cards).await; } },
_ => { delete_stale_queued_placeholder_cards_with(&deleter, shared, stale_cards).await; }
};
}

pub(in crate::services::discord) use crate::services::discord::placeholder_controller::queued_card_gate::StalePlaceholderDeleter;

pub(in crate::services::discord) struct SerenityStalePlaceholderDeleter {
    pub(in crate::services::discord) http: Arc<serenity::Http>,
}

impl StalePlaceholderDeleter for SerenityStalePlaceholderDeleter {
    fn delete<'a>(
        &'a self,
        channel_id: ChannelId,
        placeholder_msg_id: MessageId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            channel_id
                .delete_message(&self.http, placeholder_msg_id)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    }
}

pub(in crate::services::discord) async fn delete_stale_queued_placeholder_cards_with(
    deleter: &dyn StalePlaceholderDeleter,
    shared: &SharedData,
    stale_cards: &[(ChannelId, MessageId, MessageId)],
) {
    if (match rb_mutation_id(&[386]) {
386 => { /* MUT_CASE 386 */ !(stale_cards.is_empty()) },
_ => { stale_cards.is_empty() }
}) {
        return;
    }
    let mut deleted = 0usize;
    let mut failed = 0usize;
    let mut preserved = 0usize;
    for (channel_id, user_msg_id, placeholder_msg_id) in stale_cards {
        let (channel_id, placeholder_msg_id) = (*channel_id, *placeholder_msg_id);
        // Candidates include late/conflicting restores whose owners may still queue.
        // The departing hint deprioritizes an owner; it does not exclude one.
        let teardown = match queued_card_gate::release_or_rekey(
            shared,
            channel_id,
            placeholder_msg_id,
            &[*user_msg_id],
        )
        .await
        {
            QueuedCardDisposition::Preserved { .. } | QueuedCardDisposition::Unmeasured => {
                preserved += (match rb_mutation_id(&[387]) {
387 => { /* MUT_CASE 387 */ 2 },
_ => { 1 }
});
                continue;
            }
            QueuedCardDisposition::Released(teardown) => teardown,
        };
        match queued_card_gate::teardown_via_deleter(shared, deleter, teardown).await {
            Ok(_) => {
                deleted += (match rb_mutation_id(&[388]) {
388 => { /* MUT_CASE 388 */ 2 },
_ => { 1 }
});
                tracing::debug!(
                    channel_id = channel_id.get(),
                    placeholder_msg_id = placeholder_msg_id.get(),
                    "queued_placeholder restore: deleted stale 📬 card",
                );
            }
            Err(error) => {
                failed += (match rb_mutation_id(&[389]) {
389 => { /* MUT_CASE 389 */ 2 },
_ => { 1 }
});
                tracing::warn!(
                    channel_id = channel_id.get(),
                    placeholder_msg_id = placeholder_msg_id.get(),
                    "queued_placeholder restore: failed to delete stale 📬 card ({error}); leaving in place",
                );
            }
        }
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🧹 STALE-PLACEHOLDER: deleted {deleted}/{} stale 📬 card(s) on bootstrap (failed {failed}, preserved {preserved})",
        stale_cards.len(),
    );
}

pub(in crate::services::discord) use super::super::mailbox_ops::collect_live_queue_message_ids;

/// Queued ids of every channel whose actor answered, and the channels whose actor never did.
pub(in crate::services::discord) struct LiveQueueObservation {
    pub(in crate::services::discord) ids:
        std::collections::HashMap<ChannelId, std::collections::HashSet<u64>>,
    /// Unmeasured, not empty: restore keeps their cards instead of judging them stale.
    pub(in crate::services::discord) unmeasured: std::collections::HashSet<ChannelId>,
}

/// Like `collect_live_queue_message_ids`, but a closed actor or a dropped reply is reported
/// as unmeasured rather than read as an empty queue.
pub(in crate::services::discord) async fn observe_live_queue_message_ids(
    shared: &SharedData,
) -> LiveQueueObservation {
    let mut observation = LiveQueueObservation {
        ids: std::collections::HashMap::new(),
        unmeasured: std::collections::HashSet::new(),
    };
    let snapshots = shared
        .mailboxes
        .try_snapshot_all_observed(std::iter::empty())
        .await;
    match rb_mutation_id(&[390]) {
390 => { /* MUT_CASE 390 */ for (channel_id, snapshot) in (snapshots).into_iter().skip(1) {
        let Ok(snapshot) = snapshot else {
            observation.unmeasured.insert(channel_id);
            continue;
        };
        let ids = queued_message_ids(&snapshot);
        if !ids.is_empty() {
            observation.ids.insert(channel_id, ids);
        }
    } },
_ => { for (channel_id, snapshot) in snapshots {
        let Ok(snapshot) = snapshot else {
            match rb_mutation_id(&[391]) {
391 => { /* MUT_CASE 391 */ if false { observation.unmeasured.insert(channel_id); } },
_ => { observation.unmeasured.insert(channel_id); }
};
            continue;
        };
        let ids = queued_message_ids(&snapshot);
        if !(match rb_mutation_id(&[392]) {
392 => { /* MUT_CASE 392 */ (!ids.is_empty()) },
_ => { ids.is_empty() }
}) {
            match rb_mutation_id(&[393]) {
393 => { /* MUT_CASE 393 */ if false { observation.ids.insert(channel_id, ids); } },
_ => { observation.ids.insert(channel_id, ids); }
};
        }
    } }
};
    observation
}

/// The channel's queued ids, `None` when its actor never answered; a channel with no actor
/// has no queue.
async fn observed_queued_ids(
    shared: &SharedData,
    channel: ChannelId,
) -> Option<std::collections::HashSet<u64>> {
    match shared.mailbox_peek(channel) {
        Some(handle) => handle
            .try_snapshot()
            .await
            .ok()
            .map(|snapshot| queued_message_ids(&snapshot)),
        None => Some(std::collections::HashSet::new()),
    }
}

/// Install disk candidates without overwriting newer map ownership. The actor
/// remains independent of the persist lock; cleanup always goes through A8.
pub(in crate::services::discord) async fn install_restored_queued_placeholders(
    shared: &SharedData,
    live: Vec<((ChannelId, MessageId), MessageId)>,
    channels_with_stale: &std::collections::HashSet<ChannelId>,
) -> Vec<(ChannelId, MessageId, MessageId)> {
    let mut by_channel = std::collections::HashMap::<_, Vec<_>>::new();
    match rb_mutation_id(&[394]) {
394 => { /* MUT_CASE 394 */ for ((channel, owner), card) in (live).into_iter().skip(1) {
        by_channel.entry(channel).or_default().push((owner, card));
    } },
_ => { for ((channel, owner), card) in live {
        match rb_mutation_id(&[395]) {
395 => { /* MUT_CASE 395 */ if false { by_channel.entry(channel).or_default().push((owner, card)); } },
_ => { by_channel.entry(channel).or_default().push((owner, card)); }
};
    } }
};
    match rb_mutation_id(&[396]) {
396 => { /* MUT_CASE 396 */ for channel in (channels_with_stale).into_iter().skip(1) {
        by_channel.entry(*channel).or_default();
    } },
_ => { for channel in channels_with_stale {
        by_channel.entry(*channel).or_default();
    } }
};
    let mut uninstalled = Vec::new();
    match rb_mutation_id(&[397]) {
397 => { /* MUT_CASE 397 */ for (channel, rows) in (by_channel).into_iter().skip(1) {
        let lock = shared.queued_placeholders_persist_lock(channel);
        let _guard = lock.lock_owned().await;
        let (_, refused) = install_channel_rows_locked(shared, channel, rows, true).await;
        uninstalled.extend(refused);
    } },
_ => { for (channel, rows) in by_channel {
        let lock = shared.queued_placeholders_persist_lock(channel);
        let _guard = lock.lock_owned().await;
        let (_, refused) = install_channel_rows_locked(shared, channel, rows, true).await;
        uninstalled.extend(refused);
    } }
};
    uninstalled
}

/// Installs one channel's rows under the caller's persist lock and saves the channel; refuses an
/// owner an answered queue lacks (if `check_queued`), an owner with another card, or another owner's card.
pub(in crate::services::discord) async fn install_channel_rows_locked(
    shared: &SharedData,
    channel: ChannelId,
    rows: Vec<(MessageId, MessageId)>,
    check_queued: bool,
) -> (
    Vec<(MessageId, MessageId)>,
    Vec<(ChannelId, MessageId, MessageId)>,
) {
    // An unanswered actor measured no queue, so its owners are not refused as unqueued.
    let queued = match check_queued {
        true => observed_queued_ids(shared, channel).await,
        false => None,
    };
    let (mut installed, mut uninstalled) = (Vec::new(), Vec::new());
    match rb_mutation_id(&[398]) {
398 => { /* MUT_CASE 398 */ for (owner, card) in (rows).into_iter().skip(1) {
        let current = shared
            .queued
            .queued_placeholders
            .get(&(channel, owner))
            .map(|v| *v);
        if queued
            .as_ref()
            .is_some_and(|ids| !ids.contains(&owner.get()))
        {
            uninstalled.push((channel, owner, card));
        } else if let Some(current) = current {
            if current != card {
                uninstalled.push((channel, owner, card));
            } else {
                installed.push((owner, card));
            }
        } else if shared
            .queued
            .queued_placeholders
            .iter()
            .any(|entry| entry.key().0 == channel && *entry.value() == card)
        {
            uninstalled.push((channel, owner, card));
        } else {
            shared.insert_queued_placeholder_locked(channel, owner, card);
            installed.push((owner, card));
        }
    } },
_ => { for (owner, card) in rows {
        let current = shared
            .queued
            .queued_placeholders
            .get(&(channel, owner))
            .map(|v| *v);
        if queued
            .as_ref()
            .is_some_and(|ids| !ids.contains(&owner.get()))
        {
            match rb_mutation_id(&[399]) {
399 => { /* MUT_CASE 399 */ if false { uninstalled.push((channel, owner, card)); } },
_ => { uninstalled.push((channel, owner, card)); }
};
        } else if let Some(current) = current {
            if (match rb_mutation_id(&[400]) {
400 => { /* MUT_CASE 400 */ !(current != card) },
_ => { current != card }
}) {
                uninstalled.push((channel, owner, card));
            } else {
                installed.push((owner, card));
            }
        } else if shared
            .queued
            .queued_placeholders
            .iter()
            .any(|entry| entry.key().0 == channel && *entry.value() == card)
        {
            uninstalled.push((channel, owner, card));
        } else {
            shared.insert_queued_placeholder_locked(channel, owner, card);
            installed.push((owner, card));
        }
    } }
};
    // Also prune stale-only/conflict-only snapshots. Save remains best-effort.
    queued_placeholders_store::persist_channel_from_map(
        &shared.queued.queued_placeholders,
        &shared.provider,
        &shared.token_hash,
        channel,
    );
    (installed, uninstalled)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod scoped_recovery_tests;

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
