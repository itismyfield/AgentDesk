use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, PoisonError};

use sqlx::PgPool;
use uuid::Uuid;

use super::{OPEN, RUN, fail, note_open, run, settle};
use crate::db::decisions::{self, AttemptState, DecisionProvenance, Unsettled};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, Intervention};

pub(crate) fn origin(entry: &Intervention) -> Option<&str> {
    (entry.source_message_queued_generations.iter())
        .filter_map(|source| source.origin_id.as_deref())
        .find(|origin| origin.starts_with("decision:"))
}

#[derive(Debug)]
pub enum Dequeued {
    Other,
    Journaled(DecisionProvenance),
    Closed,
    Unread,
}

pub async fn begin(pool: Option<&PgPool>, channel: u64, entry: &Intervention) -> Dequeued {
    use AttemptState::{MayHaveSent, UnknownClosed};
    let Some(origin) = origin(entry) else {
        return Dequeued::Other;
    };
    note_open();
    let (Some(pool), Some(event_id)) = (pool, decisions::event_of_origin(origin)) else {
        return Dequeued::Closed;
    };
    let event = match (run(pool).await, decisions::load_event(pool, event_id).await) {
        (Ok(_), Ok(event)) => event,
        _ => return Dequeued::Unread,
    };
    let approved = event.filter(|event| {
        event.origin() == origin
            && event.channel_id() == channel
            && event.actor_id() == entry.author_id.get()
            && entry.source_message_queued_generations.len() == 1
            && event.approves(&entry.text)
    });
    let Some(approved) = approved else {
        return Dequeued::Closed;
    };
    match decisions::begin_write(pool, event_id).await {
        Ok(true) => Dequeued::Journaled(approved),
        Ok(false) => {
            let gone = (MayHaveSent, UnknownClosed);
            if let Err(error) = decisions::advance(pool, event_id, gone, None, None).await {
                tracing::warn!(%event_id, %error, "decision journal left for boot recovery");
            }
            Dequeued::Closed
        }
        Err(_) => Dequeued::Unread,
    }
}

pub enum Ended {
    Started,
    WaitsAgain,
    Cleared,
    Unknown,
}

pub async fn end(pool: Option<&PgPool>, event_id: Option<Uuid>, ended: Ended) {
    use AttemptState::{Closing, Failed, MayHaveSent, NormalWait, UnknownClosed};
    let (Some(pool), Some(event_id)) = (pool, event_id) else {
        return;
    };
    let (states, detail) = match ended {
        Ended::Started => return,
        Ended::WaitsAgain => ((MayHaveSent, NormalWait), None),
        Ended::Unknown => ((MayHaveSent, UnknownClosed), Some("queue_start_failed")),
        Ended::Cleared => ((MayHaveSent, Closing), Some("cleared")),
    };
    let mut moved = decisions::advance(pool, event_id, states, None, detail).await;
    if matches!(moved, Ok(true)) && states.1 == Closing {
        moved = decisions::advance(pool, event_id, (Closing, Failed), None, None).await;
    }
    if let Err(error) = moved {
        tracing::warn!(%event_id, %error, "decision queue start left for its next settlement");
    }
}

pub(crate) async fn settle_started(pool: Option<&PgPool>, channel: u64) {
    let Some(pool) = pool.filter(|_| OPEN.load(Ordering::Relaxed)) else {
        return;
    };
    let rows = decisions::unsettled(pool, Some(channel), RUN.get()).await;
    for row in rows.unwrap_or_default() {
        if let Err(error) = settle(pool, None, &row, None).await {
            tracing::warn!(event_id = %row.event_id, %error, "decision input left unsettled");
        }
    }
}

static MISSING: Mutex<BTreeSet<Uuid>> = Mutex::new(BTreeSet::new());

pub async fn end_removed(pool: &PgPool, mailbox: &ChannelMailboxHandle, open: &[Unsettled]) {
    let owned = mailbox.v2_request(|slot| Ok(slot.is_some())).await;
    let (Ok(false), Ok(snapshot)) = (owned, mailbox.try_snapshot().await) else {
        return;
    };
    let kept: Vec<_> = (snapshot.intervention_queue.iter())
        .filter_map(origin)
        .collect();
    for row in open {
        let gone = row.state == AttemptState::NormalWait && !kept.contains(&row.origin.as_str());
        let twice = {
            let mut missing = MISSING.lock().unwrap_or_else(PoisonError::into_inner);
            missing.remove(&row.event_id) || (gone && !missing.insert(row.event_id))
        };
        if gone
            && twice
            && let Err(error) = fail(pool, None, row, "original_removed").await
        {
            tracing::warn!(event_id = %row.event_id, %error, "decision input left unsettled");
        }
    }
}

#[cfg(test)]
#[path = "queued_tests.rs"]
mod tests;
