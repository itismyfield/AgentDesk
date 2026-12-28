use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::PgPool;
use uuid::Uuid;

#[cfg(unix)]
use super::input_owner::drive::Front;
#[cfg(unix)]
use super::input_owner::refusal::{Attempt, Cause, Failure, NoKey};
#[cfg(not(unix))]
type Attempt = Result<(), String>;
use super::input_owner::origin::InputOrigin;
use crate::db::decisions::{self, AttemptState, SOURCE, Unsettled};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, DecisionHeld as Held,
};

mod approved;
pub use approved::{approved_origin, carrying, is_approved, preserved_frame, turn_input};

pub fn self_declared(source: Option<&str>, metadata: Option<&serde_json::Value>) -> bool {
    let named = |value: &str| value.trim().eq_ignore_ascii_case(SOURCE);
    let field = |key| {
        metadata
            .and_then(|metadata| metadata.pointer(key))
            .and_then(serde_json::Value::as_str)
    };
    source.is_some_and(named)
        || field("/human_input/source").is_some_and(named)
        || field("/human_input/origin_id")
            .is_some_and(|origin| origin.trim_start().starts_with("decision:"))
}

pub const SOURCE_REFUSED: &str = "decision_source_not_allowed";

pub fn reject_handoff_source(
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> Result<(), &'static str> {
    if self_declared(source, metadata) {
        return Err(SOURCE_REFUSED);
    }
    Ok(())
}

static OPEN: AtomicBool = AtomicBool::new(false);
static RUN: OnceLock<decisions::Run> = OnceLock::new();

pub async fn run(pool: &PgPool) -> Result<&'static decisions::Run, sqlx::Error> {
    if let Some(run) = RUN.get() {
        return Ok(run);
    }
    let boot = decisions::clock(pool).await?;
    Ok(RUN.get_or_init(|| decisions::Run::of(&node(), boot)))
}

fn node() -> String {
    crate::services::cluster::node_registry::resolve_self_instance_id_without_config()
}

pub fn note_open() {
    OPEN.store(true, Ordering::Relaxed);
}

pub const INTERRUPTED: &str = "interrupted_before_delivery";

#[cfg(unix)]
enum Claim<'a> {
    Other,
    Unfounded,
    ResultNotice(Uuid, &'a str),
    Event(Uuid, &'a str),
}

#[cfg(unix)]
fn claim_of(context: Option<&serde_json::Value>) -> Claim<'_> {
    let Some(context) = context else {
        return Claim::Other;
    };
    let origin = context
        .pointer("/metadata/human_input/origin_id")
        .and_then(serde_json::Value::as_str);
    if context["source"] == "routine-runtime"
        && !self_declared(context["source"].as_str(), context.get("metadata"))
        && let Some(origin) = origin
        && let Some(id) = origin.strip_prefix(decisions::discussion::RESULT_ORIGIN)
        && let Ok(id) = Uuid::try_parse(id)
    {
        return Claim::ResultNotice(id, origin);
    }
    let origin = origin.filter(|_| ChannelMailboxHandle::decision_input(context));
    match origin.and_then(|origin| Some((decisions::event_of_origin(origin)?, origin))) {
        Some((event, origin)) => Claim::Event(event, origin),
        None if self_declared(context["source"].as_str(), context.get("metadata")) => {
            Claim::Unfounded
        }
        None => Claim::Other,
    }
}

#[cfg(unix)]
async fn refuse_unapproved(mailbox: &ChannelMailboxHandle, front: &Front) -> Attempt {
    let message = front.1.message_id;
    let removed = mailbox.v2_request(move |slot| match slot.as_mut() {
        Some(owner) => owner.discard_decision(message, "decision:"),
        None => Ok(()),
    });
    if let Err(error) = removed.await {
        tracing::warn!(message_id = message, %error, "unapproved decision front left queued");
    }
    Err(Failure::veto(NoKey::new(
        Cause::DecisionNotApproved,
        "decision_not_approved",
    )))
}

pub fn message_of(channel: u64, origin: &str) -> u64 {
    let metadata = serde_json::json!({"human_input": {"origin_id": origin}});
    InputOrigin::decision_identity(channel, Some(SOURCE), Some(&metadata)).map_or(0, |id| id.0)
}

async fn held(mailbox: Option<&ChannelMailboxHandle>, row: &Unsettled) -> Option<Held> {
    let (message, origin) = (message_of(row.channel_id, &row.origin), row.origin.clone());
    let read = mailbox?.v2_request(move |slot| {
        Ok((slot.as_ref()).map(|owner| owner.decision_held(message, &origin)))
    });
    read.await.ok().flatten()
}

async fn discard(mailbox: Option<&ChannelMailboxHandle>, row: &Unsettled) -> Result<(), String> {
    let Some(mailbox) = mailbox else {
        return Ok(());
    };
    let (message, origin) = (message_of(row.channel_id, &row.origin), row.origin.clone());
    let removed = mailbox.v2_request(move |slot| match slot.as_mut() {
        Some(owner) => owner.discard_decision(message, &origin),
        None => Ok(()),
    });
    removed.await
}

async fn receipt(pool: &PgPool, row: &Unsettled) -> Option<bool> {
    let channels = [row.channel_id.to_string()];
    let found = crate::db::turns::find_origin_receipt(pool, &row.origin, &row.agent_id, &channels);
    let receipt = found.await.ok().flatten()?;
    Some(receipt.terminal_outcome == "completed")
}

async fn step(
    pool: &PgPool,
    row: &Unsettled,
    states: (AttemptState, AttemptState),
    detail: Option<&str>,
) -> Result<bool, String> {
    decisions::advance(pool, row.event_id, states, None, detail)
        .await
        .map_err(|error| error.to_string())
}

async fn end_abandoned(
    pool: &PgPool,
    row: &Unsettled,
    states: (AttemptState, AttemptState),
    detail: Option<&str>,
    run: Option<&decisions::Run>,
) -> Result<bool, String> {
    let Some(run) = run.or(RUN.get()) else {
        return Ok(false);
    };
    decisions::end_abandoned(pool, row.event_id, states, detail, run)
        .await
        .map_err(|error| error.to_string())
}

pub(in crate::services::discord) async fn fail(
    pool: &PgPool,
    mailbox: Option<&ChannelMailboxHandle>,
    row: &Unsettled,
    reason: &str,
) -> Result<(), String> {
    use AttemptState::{Closing, Failed, MayHaveSent};
    let fenced = match row.state {
        Closing => true,
        MayHaveSent => step(pool, row, (MayHaveSent, Closing), Some(reason)).await?,
        _ => (decisions::close(pool, row.event_id, reason).await).map_err(|e| e.to_string())?,
    };
    if fenced {
        discard(mailbox, row).await?;
        step(pool, row, (Closing, Failed), None).await?;
    }
    Ok(())
}

pub async fn close_admitted(
    pool: &PgPool,
    (event_id, origin, channel_id): (Uuid, &str, u64),
    reason: &str,
) -> Result<(), String> {
    note_open();
    let row = Unsettled {
        event_id,
        origin: origin.to_string(),
        agent_id: String::new(),
        channel_id,
        state: AttemptState::Resolving,
        stale: false,
    };
    fail(pool, global_mailbox(channel_id).as_ref(), &row, reason).await
}

pub(in crate::services::discord) async fn settle(
    pool: &PgPool,
    mailbox: Option<&ChannelMailboxHandle>,
    row: &Unsettled,
    written: Option<&Attempt>,
) -> Result<(), String> {
    settle_as(pool, mailbox, row, written, None).await
}

async fn settle_as(
    pool: &PgPool,
    mailbox: Option<&ChannelMailboxHandle>,
    row: &Unsettled,
    written: Option<&Attempt>,
    run: Option<&decisions::Run>,
) -> Result<(), String> {
    use AttemptState::{
        Closing, Delivered, MayHaveSent, NormalWait, Normalizing, Resolving, UnknownClosed,
    };
    let held = held(mailbox, row).await;
    let journaled = matches!(row.state, NormalWait | MayHaveSent);
    let receipt = match journaled {
        true => receipt(pool, row).await,
        false => None,
    };
    let sent =
        matches!(written, Some(Ok(()))) || held == Some(Held::Delivered) || receipt == Some(true);
    let proven_unsent: Option<&str> = match written {
        #[cfg(unix)]
        Some(Err(error)) if error.proof().surely_unsent() => Some(error.as_str()),
        _ => None,
    };
    match (row.state, held) {
        (Closing, _) => fail(pool, mailbox, row, "").await,
        (Resolving | Normalizing, _) if row.stale => {
            let fence = (row.state, Closing);
            if end_abandoned(pool, row, fence, Some(INTERRUPTED), run).await? {
                discard(mailbox, row).await?;
                step(pool, row, (Closing, AttemptState::Failed), None).await?;
            }
            Ok(())
        }
        (NormalWait | MayHaveSent, _) if sent => step(pool, row, (row.state, Delivered), None)
            .await
            .map(drop),
        (NormalWait | MayHaveSent, Some(Held::NotSent(reason))) => {
            fail(pool, mailbox, row, &reason).await
        }
        (NormalWait, Some(Held::Gone)) => fail(pool, mailbox, row, "original_removed").await,
        (MayHaveSent, Some(Held::InFlight)) => Ok(()),
        (MayHaveSent, Some(Held::Waiting)) if proven_unsent.is_some() => {
            step(pool, row, (MayHaveSent, NormalWait), None)
                .await
                .map(drop)
        }
        (MayHaveSent, Some(Held::Gone)) if proven_unsent.is_some() => {
            fail(pool, mailbox, row, proven_unsent.unwrap_or("")).await
        }
        (MayHaveSent, held)
            if row.stale || held == Some(Held::Unconfirmed) || receipt == Some(false) =>
        {
            let end = (MayHaveSent, UnknownClosed);
            let closed = match held == Some(Held::Unconfirmed) || receipt == Some(false) {
                true => step(pool, row, end, None).await?,
                false => end_abandoned(pool, row, end, None, run).await?,
            };
            if closed {
                discard(mailbox, row).await?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(unix)]
pub async fn hand_front<F: std::future::Future<Output = Attempt>>(
    pool: Option<&PgPool>,
    mailbox: &ChannelMailboxHandle,
    context: Option<&serde_json::Value>,
    front: Front,
    hand: impl FnOnce(Front) -> F,
) -> Attempt {
    use AttemptState::{Closing, Delivered, Failed, MayHaveSent, UnknownClosed};
    let unavailable = || {
        Failure::veto(NoKey::new(
            Cause::DecisionStoreUnavailable,
            "decision_store_unavailable",
        ))
    };
    let (event_id, origin) = match claim_of(context) {
        Claim::Other => return hand(front).await,
        Claim::ResultNotice(id, origin) => {
            let pool = pool.ok_or_else(unavailable)?;
            if decisions::discussion::result_due(pool, id)
                .await
                .map_err(|_| unavailable())?
            {
                return hand(front).await;
            }
            let (message, origin) = (front.1.message_id, origin.to_owned());
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("queue unavailable")?
                        .discard_decision(message, &origin)
                })
                .await?;
            return Err(Failure::veto(NoKey::new(
                Cause::DecisionClosed,
                "decision_closed",
            )));
        }
        Claim::Unfounded => return refuse_unapproved(mailbox, &front).await,
        Claim::Event(event_id, origin) => (event_id, origin),
    };
    note_open();
    let Some(pool) = pool else {
        return Err(unavailable());
    };
    if run(pool).await.is_err() {
        return Err(unavailable());
    }
    let approved = match decisions::load_event(pool, event_id).await {
        Ok(event) => event.filter(|event| {
            event.origin() == origin
                && front.1.channel_id == Some(event.channel_id())
                && front.1.author_id == event.actor_id()
                && event.approves(&front.1.text)
        }),
        Err(_) => return Err(unavailable()),
    };
    let Some(approved) = approved else {
        return refuse_unapproved(mailbox, &front).await;
    };
    let mut row = Unsettled {
        event_id,
        origin: origin.to_string(),
        agent_id: String::new(),
        channel_id: approved.channel_id(),
        state: MayHaveSent,
        stale: false,
    };
    match decisions::begin_write(pool, event_id).await {
        Ok(true) => {}
        Ok(false) => {
            match decisions::state_of(pool, event_id).await {
                Ok(Some(Closing)) => {
                    row.state = Closing;
                    settle(pool, Some(mailbox), &row, None).await?;
                }
                Ok(Some(MayHaveSent)) => {
                    let to = match receipt(pool, &row).await {
                        Some(true) => Delivered,
                        _ => UnknownClosed,
                    };
                    step(pool, &row, (MayHaveSent, to), None).await?;
                    discard(Some(mailbox), &row).await?;
                }
                Ok(Some(Delivered | Failed | UnknownClosed)) => {
                    discard(Some(mailbox), &row).await?;
                }
                _ => {}
            }
            return Err(Failure::veto(NoKey::new(
                Cause::DecisionClosed,
                "decision_closed",
            )));
        }
        Err(_) => return Err(unavailable()),
    }
    let result = carrying(Some(approved), hand(front)).await;
    if let Err(error) = settle(pool, Some(mailbox), &row, Some(&result)).await {
        tracing::warn!(%event_id, %error, "decision input left for its next settlement");
    }
    result
}

pub async fn settle_channel(
    pool: &PgPool,
    mailbox: &ChannelMailboxHandle,
    channel: u64,
) -> Vec<u64> {
    let tickets = mailbox.v2_request(|slot| {
        Ok((slot.as_ref()).map_or_else(Vec::new, |owner| owner.decision_tickets()))
    });
    let tickets = tickets.await.unwrap_or_default();
    if !OPEN.load(Ordering::Relaxed) && tickets.is_empty() {
        return Vec::new();
    }
    let rows = decisions::unsettled(pool, Some(channel), RUN.get()).await;
    for row in rows.unwrap_or_default() {
        if let Err(error) = settle(pool, Some(mailbox), &row, None).await {
            tracing::warn!(event_id = %row.event_id, %error, "decision input left unsettled");
        }
    }
    if tickets.is_empty() {
        return Vec::new();
    }
    let closed = decisions::closed_under(pool, &tickets).await;
    let mut owed = Vec::new();
    for (origin, channel_id) in closed.unwrap_or_default() {
        let row = Unsettled {
            event_id: Uuid::nil(),
            origin,
            agent_id: String::new(),
            channel_id,
            state: AttemptState::Failed,
            stale: false,
        };
        if let Err(error) = discard(Some(mailbox), &row).await {
            tracing::warn!(origin = %row.origin, %error, "closed decision original still held");
            owed.push(message_of(row.channel_id, &row.origin));
        }
    }
    owed
}

pub async fn recover_before(
    pool: &PgPool,
    boot: chrono::DateTime<chrono::Utc>,
    mailbox_of: impl Fn(u64) -> Option<ChannelMailboxHandle>,
) -> Result<usize, sqlx::Error> {
    let run = decisions::Run::of(&node(), boot);
    let rows = decisions::unsettled(pool, None, Some(&run)).await?;
    if !rows.is_empty() {
        note_open();
    }
    for row in &rows {
        let mailbox = mailbox_of(row.channel_id);
        if let Err(error) = settle_as(pool, mailbox.as_ref(), row, None, Some(&run)).await {
            tracing::warn!(event_id = %row.event_id, %error, "decision input left unsettled");
        }
    }
    Ok(rows.len())
}

pub async fn recover_boot(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let boot = run(pool).await?.boot();
    recover_before(pool, boot, global_mailbox).await
}

pub fn spawn_boot_recovery(pool: Option<PgPool>) {
    let Some(pool) = pool else { return };
    tokio::spawn(async move {
        if let Err(error) = recover_boot(&pool).await {
            tracing::warn!(%error, "decision boot recovery did not run");
        }
    });
}

fn global_mailbox(channel: u64) -> Option<ChannelMailboxHandle> {
    let channel = crate::domain::ids::ChannelId::new(channel.max(1));
    ChannelMailboxRegistry::global_handle(channel)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn fail_for_test(
    pool: &PgPool,
    mailbox: Option<&ChannelMailboxHandle>,
    row: &Unsettled,
    reason: &str,
) -> Result<(), String> {
    fail(pool, mailbox, row, reason).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn settle_for_test(
    pool: &PgPool,
    mailbox: Option<&ChannelMailboxHandle>,
    row: &Unsettled,
    written: Option<&Attempt>,
) -> Result<(), String> {
    settle(pool, mailbox, row, written).await
}
