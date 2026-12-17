//! Shared replay preflight and start preparation for every provider input effect.

use crate::db::replay_disposition::receipt::{self, Disposition, ReceiptSnapshot};
use crate::db::replay_disposition::write::{
    self, BeginFrom, CanonicalInput, EffectProjection, WriteError,
};
use crate::services::discord::replay_policy::live::LiveAttempt;
use crate::services::discord::replay_policy::permit::{
    EffectTarget, PermitRefusal, PreparedRetryStart, RetryPermit, StartPermit,
};
use crate::services::provider::CancelToken;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

/// Hash of the prompt a start actually submits.
pub(crate) fn input_hash(prompt: &str) -> String {
    hex::encode(Sha256::digest(prompt.as_bytes()))
}

/// The canonical identity of a Discord request: its first message keys it, every absorbed source
/// stays with it, and a later re-entry keeps the same key.
pub(crate) fn discord_input(
    provider: &str,
    channel: u64,
    user_msg_id: u64,
    sources: impl IntoIterator<Item = u64>,
    original_text: &str,
) -> CanonicalInput {
    let mut sources: Vec<String> = std::iter::once(user_msg_id)
        .chain(sources)
        .map(|id| id.to_string())
        .collect();
    sources.sort_unstable();
    sources.dedup();
    CanonicalInput {
        request_key: format!(
            "discord:{}:{channel}:{user_msg_id}",
            provider.to_lowercase()
        ),
        provider: provider.to_string(),
        channel: channel.to_string(),
        sources,
        original_text: original_text.to_string(),
        owner_id: String::new(),
        agent_id: String::new(),
        attachments: serde_json::json!([]),
        reply_context: None,
        provenance: "new_input",
    }
}

#[derive(Debug)]
pub(crate) struct ReplayStart(
    Option<StartPermit>,
    Option<crate::services::discord::replay_policy::Abandonment>,
);

impl ReplayStart {
    pub(crate) fn legacy() -> Self {
        Self(None, None)
    }

    pub(crate) fn receipt_id(&self) -> Option<i64> {
        self.0.as_ref().map(|permit| permit.attempt().receipt_id())
    }

    pub(crate) fn in_scope(self, driver: &str, runtime: &str) -> Result<Self, PermitRefusal> {
        if self
            .0
            .as_ref()
            .is_some_and(|permit| !permit.matches_start_scope(driver, runtime))
        {
            if let Some(a) = self.1 {
                a.schedule("start scope changed");
            }
            return Err(PermitRefusal::TargetMismatch);
        }
        Ok(self)
    }

    /// An exact retry's start: the approved local reset runs only now, after its begin committed.
    pub(crate) fn exact_reset(self, reset: impl FnOnce()) -> Result<Self, PermitRefusal> {
        let permit = self.0.ok_or(PermitRefusal::NotARetry)?;
        let prepared = PreparedRetryStart::new((), permit)?;
        Ok(prepared.launch(|_| reset(), |(), permit| Self(Some(permit), self.1)))
    }

    /// Spends the start right before the first input; a permit binds its attempt to the token so
    /// the reader records it, and a mismatch refuses the start.
    pub(crate) fn spend(
        self,
        target: &EffectTarget,
        prompt: &str,
        token: &CancelToken,
    ) -> Result<(), PermitRefusal> {
        let Some(permit) = self.0 else {
            return Ok(());
        };
        let live =
            |attempt| token.attach_replay_attempt(std::sync::Arc::new(LiveAttempt::new(attempt)));
        let consumed = permit.consume(target, &input_hash(prompt), live);
        if !matches!(consumed, Ok(true))
            && let Some(a) = self.1
        {
            a.schedule("unspent start refused");
        }
        match consumed? {
            true => Ok(()),
            false => Err(PermitRefusal::Spent),
        }
    }
}

/// Why a start did not happen; the request keeps its custody either way.
#[derive(Debug)]
pub(crate) enum StartStop {
    /// A held or finished request covers the input; nothing reruns it.
    Consumed,
    /// The start is undecided; the input waits in its existing custody.
    Deferred(String),
}

pub(crate) async fn legacy_start(
    pool: &PgPool,
    input: &CanonicalInput,
) -> Result<ReplayStart, StartStop> {
    match preflight_source(pool, input).await {
        ReplayPreflight::LegacyUnprotected => Ok(ReplayStart::legacy()),
        ReplayPreflight::ConsumeProtected(_) => Err(StartStop::Consumed),
        other => Err(StartStop::Deferred(format!(
            "{other:?}; retry this request"
        ))),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayDefer {
    IdentityUnknown,
    LookupFailed,
    Transient(super::TransientIntake),
    UnknownDisposition,
    MixedSources,
    UnstartedReceipt,
}

/// Every blocking receipt that covers the input's sources.
#[derive(Debug)]
pub(crate) struct BlockingReceiptSet {
    pub(crate) receipts: Vec<ReceiptSnapshot>,
}

#[derive(Debug)]
pub(crate) enum ReplayPreflight {
    LegacyUnprotected,
    ConsumeProtected(BlockingReceiptSet),
    Defer(ReplayDefer),
}

/// Classifies the input against every receipt that names its key or any of its sources.
pub(crate) async fn preflight_source(pool: &PgPool, input: &CanonicalInput) -> ReplayPreflight {
    let named = [&input.request_key, &input.provider, &input.channel];
    if named
        .into_iter()
        .chain(&input.sources)
        .any(|value| value.trim().is_empty())
        || input.sources.is_empty()
    {
        return ReplayPreflight::Defer(ReplayDefer::IdentityUnknown);
    }
    let key = Some(input.request_key.as_str());
    let receipts = match receipt::receipts_for_request(
        pool,
        &input.provider,
        &input.channel,
        &input.sources,
        key,
    )
    .await
    {
        Ok(receipts) => receipts,
        Err(error) => {
            return ReplayPreflight::Defer(if crate::db::retryable_pg_read(&error) {
                ReplayDefer::Transient(super::TransientIntake::Postgres("replay receipt lookup"))
            } else {
                ReplayDefer::LookupFailed
            });
        }
    };
    if receipts
        .iter()
        .any(|r| matches!(r.disposition, Disposition::Unknown(_)))
    {
        return ReplayPreflight::Defer(ReplayDefer::UnknownDisposition);
    }
    let registered = receipts
        .iter()
        .any(|r| r.disposition == Disposition::RegisteredNotStarted);
    let blocking: Vec<_> = receipts
        .into_iter()
        .filter(|r| {
            r.disposition.blocks_rerun()
                || (r.request_key.as_deref() == Some(input.request_key.as_str())
                    && r.disposition == Disposition::ClassifiedNormal)
        })
        .collect();
    if !blocking.is_empty() {
        let covered = input
            .sources
            .iter()
            .all(|s| blocking.iter().any(|r| r.sources.contains(s)));
        return match covered {
            true => ReplayPreflight::ConsumeProtected(BlockingReceiptSet { receipts: blocking }),
            false => ReplayPreflight::Defer(ReplayDefer::MixedSources),
        };
    }
    if registered {
        ReplayPreflight::Defer(ReplayDefer::UnstartedReceipt)
    } else {
        ReplayPreflight::LegacyUnprotected
    }
}

/// The effect a start prepares: its target, the prepared input hash and the owner binding to store.
pub(crate) struct PreparedEffectProjection {
    pub(crate) target: EffectTarget,
    pub(crate) input_hash: String,
    pub(crate) binding: serde_json::Value,
    pub(crate) session_key: Option<String>,
}

pub(crate) async fn admit_retry(
    pool: &PgPool,
    input: &CanonicalInput,
    projection: PreparedEffectProjection,
    retry: RetryPermit,
) -> Result<ReplayStart, StartStop> {
    let defer = |error: WriteError| StartStop::Deferred(error.to_string());
    let receipt_id = retry.receipt_id();
    match preflight_source(pool, input).await {
        ReplayPreflight::ConsumeProtected(held) => {
            let [receipt] = held.receipts.as_slice() else {
                return Err(StartStop::Consumed);
            };
            if receipt.id != receipt_id
                || receipt.disposition != Disposition::StartupFailedNoEffect
                || receipt.episode_nonce.as_deref() != Some(retry.previous_nonce())
            {
                return Err(StartStop::Consumed);
            }
            if receipt.request_key.as_deref() != Some(input.request_key.as_str()) {
                return Err(StartStop::Deferred("CandidateMismatch".into()));
            }
        }
        other => {
            return Err(StartStop::Deferred(format!(
                "{other:?}; retry this request"
            )));
        }
    }
    let target_key = projection.target.key();
    let effect = EffectProjection {
        effect_target: &target_key,
        input_hash: &projection.input_hash,
        binding: &projection.binding,
    };
    if effect.requires_prior_ack() && projection.session_key.is_some() {
        return Err(StartStop::Deferred("BusySessionRebind".into()));
    }
    write::ensure_same_request(pool, receipt_id, input)
        .await
        .map_err(defer)?;
    let from = BeginFrom::NoEffect {
        previous: retry.previous_nonce(),
        next: retry.next_nonce(),
        session_key: projection
            .session_key
            .as_deref()
            .ok_or_else(|| StartStop::Deferred("SessionUnbound".into()))?,
    };
    let ack = write::begin(
        pool,
        receipt_id,
        from,
        &effect,
        crate::domain::process_incarnation::incarnation(),
    )
    .await;
    #[cfg(all(test, unix))]
    let ack = lost_ack_test_support::lose_ack(&input.channel, ack);
    let start = StartPermit::seal(ack.map_err(defer)?, &projection.target)
        .map_err(|_| StartStop::Deferred("PermitMismatch".into()))?;
    let custody =
        crate::services::discord::replay_policy::Abandonment::new(pool, start.hold_proof());
    Ok(ReplayStart(Some(start), Some(custody)))
}

#[cfg(all(test, unix))]
pub(crate) mod lost_ack_test_support {
    static ACK_LOST: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// The channel's next committed begin loses its acknowledgement.
    pub(crate) fn lose_next_ack(channel: u64) {
        ACK_LOST.lock().unwrap().push(channel.to_string());
    }

    pub(super) fn lose_ack<T>(
        channel: &str,
        ack: Result<T, super::WriteError>,
    ) -> Result<T, super::WriteError> {
        let mut lost = ACK_LOST.lock().unwrap();
        match lost.iter().position(|lost| lost == channel) {
            Some(index) if ack.is_ok() => {
                lost.remove(index);
                Err(super::WriteError::AckUnknown(sqlx::Error::PoolTimedOut))
            }
            _ => ack,
        }
    }
}
