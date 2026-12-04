use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    db::transcript_rotation_requests as requests,
    services::turn_orchestrator::queued_head::{
        v2::Owner,
        v2_types::rotation::{Execution, RequestAttempt, RequestAuthority, RotationIntent},
    },
};

/// Report the live selection and control revision only while Old is eligible to receive input.
type Observation = Option<(RequestAuthority, DateTime<Utc>)>;

#[must_use]
pub(crate) struct SendPermit<'owner, Observe> {
    owner: &'owner mut Owner,
    observe: Observe,
}

pub(crate) async fn prepare<'owner, 'db, Observe>(
    owner: &'owner mut Owner,
    soft_bytes: Option<u64>,
    eligible: impl FnOnce(u64) -> bool,
    mut intent: RotationIntent,
    pending_schedule: impl FnOnce() -> bool,
    latch: impl FnOnce() -> Option<(&'db PgPool, &'db str, String)>,
    mut observe: Observe,
) -> Result<Option<SendPermit<'owner, Observe>>, String>
where
    Observe: FnMut() -> Observation,
{
    let Some(soft_bytes) = soft_bytes else {
        return Ok(None);
    };
    if owner.snapshot.rotation.is_some()
        || !owner.rotation_request_idle()
        || intent.op_id.is_nil()
        || intent.request_attempt.is_some()
        || intent.submission.is_some()
        || intent.barrier.is_some()
        || !eligible(soft_bytes)
        || pending_schedule()
    {
        return Ok(None);
    }
    let Some((authority, now)) = observe() else {
        return Ok(None);
    };
    if authority.old.session_id != intent.native_session_id
        || authority.old.nonce.is_empty()
        || authority.session_row_id != intent.session_row_id
        || intent.closed(now)
    {
        return Ok(None);
    }
    let Some((pool, provider, channel_id)) = latch() else {
        return Ok(None);
    };
    let inserted = requests::insert(
        pool,
        provider,
        intent.native_session_id,
        &requests::Request {
            op_id: intent.op_id,
            channel_id,
            requested_at: intent.requested_at,
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    if !inserted || !current(&intent, &authority, observe()) {
        return Ok(None);
    }

    intent.request_attempt = Some(RequestAttempt::MayHaveSent { authority });
    owner.commit_rotation_request(intent)?;
    Ok(Some(SendPermit { owner, observe }))
}

impl<Observe: FnMut() -> Observation> SendPermit<'_, Observe> {
    /// The caller serializes live authority changes with the synchronous send boundary.
    /// Taking self spends the permit even when the port loses the acknowledgement.
    pub(crate) fn send<E>(
        self,
        send: impl FnOnce(Uuid, &Execution) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        let Self { owner, mut observe } = self;
        let intent = owner.snapshot.rotation.as_ref()?;
        let RequestAttempt::MayHaveSent { authority } = intent.request_attempt.as_ref()?;
        if !owner.rotation_request_idle() || !current(intent, authority, observe()) {
            return None;
        }
        Some(send(intent.op_id, &authority.old))
    }
}

fn current(intent: &RotationIntent, expected: &RequestAuthority, observed: Observation) -> bool {
    observed.is_some_and(|(actual, now)| actual == *expected && !intent.closed(now))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    Unspent,
    Spent,
    AwaitingHandoff { deadline: DateTime<Utc> },
}

/// Read the persisted request state at boot. A pending handoff can still arrive by its deadline.
pub(crate) async fn recover(
    owner: &Owner,
    pool: &PgPool,
    provider: &str,
    native: Uuid,
    now: DateTime<Utc>,
) -> Result<Recovery, sqlx::Error> {
    let latch = requests::get(pool, provider, native).await?;
    let intent = owner
        .snapshot
        .rotation
        .as_ref()
        .filter(|intent| intent.native_session_id == native);
    Ok(match (latch, intent) {
        (None, None) => Recovery::Unspent,
        (Some(latch), Some(intent))
            if latch.op_id == intent.op_id
                && intent.request_attempt.is_some()
                && intent.submission.is_none()
                && !intent.closed(now) =>
        {
            Recovery::AwaitingHandoff {
                deadline: intent.ticket.expires_at,
            }
        }
        _ => Recovery::Spent,
    })
}
