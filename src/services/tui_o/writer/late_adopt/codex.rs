//! Codex late takeover of a fresh rollout before Legacy posted any of its output.
//! Legacy's sends are counted before the next bind, so a body sent from any rollout skips it.

use sha2::{Digest, Sha256};

use super::Wake;
use crate::services::tui_o::channel_policy::{Adoption, Candidate, FirstProof};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{InitOrigin, InitSource, OStore};
use crate::services::tui_o::writer::activation;
use crate::services::tui_o::writer::adoption;
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::host::{FencedFacts, HostIo, release, until_owned};
use crate::services::tui_o::writer::renumbered;

mod eof;
pub(super) mod prefix;
use prefix::{Prefix, Verdict};

struct Checked {
    prefix: Prefix,
    admission: Option<FirstProof>,
    protected: Option<Vec<InitSource>>,
}

/// Legacy's sends, then the last binding seq: only a rollout bound after it, with no Legacy send
/// started since, may be taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Baseline {
    pub(super) sends: (u64, u64),
    pub(super) seq: u64,
    pub(super) order: u64,
    pub(super) turn_mark: bool,
}

impl Baseline {
    pub(super) fn detail(self) -> String {
        format!(
            "baseline={} order={} sends={:?} seq={}",
            if self.turn_mark { "turn" } else { "host" },
            self.order,
            self.sends,
            self.seq
        )
    }
}

/// Why a takeover attempt did not commit.
#[derive(Debug)]
pub(super) enum Taken {
    /// The same rollout is judged again on the next wake.
    Retry(String),
    /// An eligible marked prefix hit a transient commit blocker.
    Soon(String),
    /// The rollout grew while still eligible; it is judged again at once.
    Again(String),
    /// Legacy may hold this rollout's output; only a later bind is taken.
    Skip(String),
    /// The channel stays Legacy's for this process.
    Final(String),
}

impl Taken {
    pub(super) fn detail(&self) -> &str {
        match self {
            Self::Retry(detail)
            | Self::Soon(detail)
            | Self::Again(detail)
            | Self::Skip(detail)
            | Self::Final(detail) => detail,
        }
    }
}

/// One provider's takeover: its prefix judge and the origin its init records.
pub(super) struct Takeover<'a, I: HostIo> {
    pub(super) io: &'a I,
    pub(super) channel: u64,
    pub(super) store: &'a OStore,
    pub(super) log: &'a I::Bindings,
    pub(super) candidate: &'a Candidate,
    pub(super) gate: &'a OwnershipGate,
    pub(super) provider: ShadowProvider,
    pub(super) judge: fn(&SourceId) -> Verdict,
    pub(super) origin: InitOrigin,
    pub(super) protected_parent: Option<u64>,
    pub(super) first_successor: Option<&'a super::claude::first_successor::Proof>,
}

/// Waits for a rollout bound after the baseline that holds no output yet and commits it; false
/// once the channel left Deferred or stays Legacy's.
pub(super) async fn activate<I: HostIo>(
    io: &I,
    channel: u64,
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    gate: &OwnershipGate,
) -> bool {
    let alarms = io.alarms();
    let mut wake = Wake::new(log, channel);
    let takeover = Takeover {
        io,
        channel,
        store,
        log,
        candidate,
        gate,
        provider: ShadowProvider::Codex,
        judge: prefix::judge,
        origin: InitOrigin::LateCodexTakeover,
        protected_parent: None,
        first_successor: None,
    };
    let mut admission_changes = candidate.first_changes();
    let (mut baseline, mut logged) = (None, None);
    let (mut retry_order, mut short_retries) = (0, 0);
    let mut stall = eof::Stall::default();
    loop {
        if candidate.peek() != Adoption::Deferred {
            return false;
        }
        if io.late_adopt_enabled() {
            while gate.current().epoch().is_none() {
                candidate.invalidate_first(None, None);
                tokio::select! {
                    () = until_owned(gate) => {},
                    changed = admission_changes.changed() => { if changed.is_err() { return false; } }
                }
            }
            let sampled = baseline.map_or_else(|| takeover.baseline(), Ok);
            let parts = ((store, log), candidate, gate);
            if let Ok(events) = takeover.events()
                && let Some(done) =
                    super::unbound(io, (channel, ShadowProvider::Codex), parts, &events).await
            {
                return done;
            }
            if let Some(source) = stall.expired(&takeover) {
                match eof::take(&takeover, source).await {
                    Ok(()) => {
                        tracing::info!(channel, "[tui_o] Codex takeover committed at EOF");
                        return true;
                    }
                    Err(Taken::Final(detail)) => {
                        release(candidate, &alarms, channel, &detail);
                        return false;
                    }
                    Err(taken) => {
                        let detail = taken.detail().to_owned();
                        if logged.replace(detail.clone()) != Some(detail.clone()) {
                            tracing::info!(channel, detail, "[tui_o] Codex takeover waits");
                        }
                    }
                }
            }
            let mut used = None;
            let outcome = match sampled {
                Ok(at) => {
                    baseline = Some(at);
                    let at = takeover.newest(at);
                    used = Some(at);
                    if retry_order != at.order {
                        (retry_order, short_retries) = (at.order, 0);
                    }
                    takeover.attempt(at).await
                }
                Err(taken) => Err(taken),
            };
            match outcome {
                Ok(()) => {
                    let detail = used.expect("successful attempt has a baseline").detail();
                    tracing::info!(channel, detail, "[tui_o] Codex takeover committed");
                    return true;
                }
                Err(Taken::Final(detail)) => {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                Err(Taken::Again(_)) => continue,
                Err(Taken::Skip(detail)) => {
                    candidate.decline_first(used.expect("attempt baseline").order);
                    let detail = format!("{detail}; {}", used.expect("attempt baseline").detail());
                    tracing::info!(channel, detail, "[tui_o] Codex takeover skips this rollout");
                    baseline = None;
                    #[cfg(test)]
                    tokio::task::yield_now().await;
                    continue;
                }
                Err(Taken::Soon(detail)) => {
                    if candidate.first_ended() {
                        if let Some(at) = used {
                            candidate.decline_first(at.order);
                        }
                    }
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(channel, detail, "[tui_o] Codex takeover waits");
                        logged = Some(detail);
                    }
                    if short_retries < 8 {
                        short_retries += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        continue;
                    }
                }
                Err(Taken::Retry(detail)) if logged.as_ref() != Some(&detail) => {
                    if candidate.first_ended() {
                        if let Some(at) = used {
                            candidate.decline_first(at.order);
                        }
                    }
                    tracing::info!(channel, detail, "[tui_o] Codex takeover waits");
                    logged = Some(detail);
                }
                Err(Taken::Retry(_)) => {
                    if candidate.first_ended() {
                        if let Some(at) = used {
                            candidate.decline_first(at.order);
                        }
                    }
                }
            }
        } else {
            candidate.invalidate_first(None, None);
        }
        tokio::select! {
            () = wake.wait() => {},
            changed = admission_changes.changed() => { if changed.is_err() { return false; } }
        }
    }
}

impl<I: HostIo> Takeover<'_, I> {
    pub(super) fn events(&self) -> Result<Vec<BindingEvent>, Taken> {
        let events = self.log.binding_events_since(self.channel, 0);
        events.map(renumbered::first_named).map_err(Taken::Final)
    }

    /// Sends are read before the log, so a rollout bound in between counts as already there.
    fn baseline(&self) -> Result<Baseline, Taken> {
        let (sends, order) = {
            let _adoption = self.candidate.lock();
            self.candidate.baseline_sends()
        };
        let seq = self.events()?.last().map_or(0, |event| event.seq);
        Ok(Baseline {
            sends,
            seq,
            order,
            turn_mark: false,
        })
    }

    fn newest(&self, at: Baseline) -> Baseline {
        let first = self.candidate.first_mark();
        match first.or_else(|| self.candidate.turn_mark()) {
            Some(mark) if first.is_some() || mark.order > at.order => Baseline {
                sends: mark.sends,
                seq: mark.seq,
                order: mark.order,
                turn_mark: true,
            },
            _ => at,
        }
    }

    async fn attempt(&self, at: Baseline) -> Result<(), Taken> {
        if !self.candidate.first_ready() {
            return Err(Taken::Retry(
                "first admission is reading its binding boundary".into(),
            ));
        }
        let events = self.events()?;
        let Some(bound) = bound_after(&events, at.seq) else {
            return Err(Taken::Retry("no rollout bound since the baseline".into()));
        };
        let verdict = if self.candidate.first_mark().is_some() {
            prefix::buffered(&bound.0)
        } else {
            prefix::judge(&bound.0)
        };
        match verdict {
            // Turn mode is confirmed after the taken turn, so a rollout with no prompt is not taken yet.
            Verdict::Eligible(prefix) if prefix.prompt_end.is_none() => Err(Taken::Retry(
                "the takeover rollout has no first user prompt yet".into(),
            )),
            Verdict::Eligible(prefix) => {
                self.commit(at, &bound, &prefix)
                    .await
                    .map_err(|taken| match taken {
                        Taken::Retry(detail)
                            if at.turn_mark
                                && self
                                    .candidate
                                    .turn_mark()
                                    .is_some_and(|mark| mark.order == at.order) =>
                        {
                            Taken::Soon(detail)
                        }
                        other => other,
                    })
            }
            Verdict::Wait(detail) => Err(Taken::Retry(detail)),
            Verdict::Refuse(detail) => Err(Taken::Skip(detail)),
        }
    }

    /// The intake fence is held from before the final checks until the init is published.
    pub(super) async fn commit(
        &self,
        mut at: Baseline,
        bound: &(SourceId, u64),
        prefix: &Prefix,
    ) -> Result<(), Taken> {
        let debts = if self.protected_parent.is_none() {
            Some(
                adoption::ChildDebt::pin(
                    self.candidate,
                    self.io.legacy(),
                    self.io.bindings(self.channel, self.provider),
                    self.channel,
                )
                .await
                .map_err(Taken::Retry)?,
            )
        } else {
            None
        };
        if matches!(prefix.class, prefix::PrefixClass::OutputFree)
            && let Some(sends) = debts.as_ref().and_then(adoption::ChildDebt::sends)
        {
            at.sends = sends;
        }
        let admission = if self.provider == ShadowProvider::Codex {
            let guard = self.candidate.lock();
            let proof = self.candidate.first_proof(&bound.0).map_err(Taken::Skip)?;
            drop(guard);
            proof
        } else {
            None
        };
        if let Some(proof) = &admission {
            if proof.mark.order != at.order || prefix.prompt_digest.as_ref() != Some(&proof.digest)
            {
                return Err(Taken::Skip(
                    "prefix does not name the first admitted prompt".into(),
                ));
            }
            if !self
                .events()?
                .iter()
                .any(|event| event.seq == bound.1 && proof.names_binding(event))
            {
                return Err(Taken::Skip(
                    "binding event does not name the admitted execution".into(),
                ));
            }
            proof.with_current(|| Ok(())).map_err(Taken::Skip)?;
        }
        if matches!(prefix.class, prefix::PrefixClass::Buffered { .. }) && admission.is_none() {
            return Err(Taken::Skip(
                "buffered output has no admitted execution proof".into(),
            ));
        }
        let protected = if let Some(parent) = self.protected_parent {
            let events = self.events()?;
            let (again, sources) =
                super::claude::thread::plan(&events, parent).ok_or_else(|| {
                    Taken::Retry("protected Claude binding has no durable frontier".into())
                })?;
            if &again != bound {
                return Err(Taken::Retry("protected Claude binding changed".into()));
            }
            Some(sources)
        } else {
            None
        };
        let checked = Checked {
            prefix: prefix.clone(),
            admission,
            protected,
        };
        let (io, channel) = (self.io, self.channel);
        let Some(expected) = self.gate.current().epoch() else {
            return Err(Taken::Retry(
                "gateway ownership changed before O activation".into(),
            ));
        };
        #[cfg(any(test, feature = "test-support"))]
        activation::test_hook::run(channel, activation::test_hook::Step::BeforeFence)
            .map_err(Taken::Retry)?;
        let fence_sends = {
            let _adoption = self.candidate.lock();
            self.candidate.sends()
        };
        if fence_sends.0 != at.sends.0 {
            return Err(Taken::Skip(
                "a Legacy body send started since the baseline".into(),
            ));
        }
        let FencedFacts {
            hold,
            facts,
            queued_bodies,
        } = (io.intake_fence(channel, self.provider).await).map_err(Taken::Retry)?;
        let taken = (|| {
            #[cfg(any(test, feature = "test-support"))]
            activation::test_hook::run(channel, activation::test_hook::Step::AfterFence)
                .map_err(Taken::Retry)?;
            if let Some(detail) = facts.final_blocker() {
                return Err(Taken::Final(detail));
            }
            let mut why = None;
            let sources = || {
                self.recheck(at, fence_sends, bound, &checked, debts.as_ref())
                    .map_err(|taken| {
                        let detail = taken.detail().to_owned();
                        why = Some(taken);
                        detail
                    })
            };
            // Custody reads are not atomic; the fence, the sends and the relay are judged too.
            let local = || {
                let custody = io.local_custody(channel, self.provider)?;
                if custody.blocks_takeover() || io.relaying(channel) {
                    return Ok(true);
                }
                if let Some(sources) = checked.protected.as_deref()
                    && custody == super::super::host::Custody::PendingStart
                {
                    return io
                        .legacy()
                        .late_epoch(channel)
                        .map(|epoch| !super::claude::thread::owns_row(epoch, sources));
                }
                Ok(false)
            };
            let result = self.gate.admit(|epoch| {
                (epoch == expected).then(|| {
                    activation::activate_takeover_proved(
                        self.store,
                        channel,
                        (facts, queued_bodies),
                        local,
                        self.candidate,
                        sources,
                        (self.origin, checked.admission.as_ref()),
                    )
                })
            });
            match result.flatten() {
                Some(Ok(())) => Ok(()),
                Some(Err(detail)) => Err(why.unwrap_or(Taken::Retry(detail))),
                None => Err(Taken::Retry(
                    "gateway ownership changed before O activation".into(),
                )),
            }
        })();
        if let Err(error) = hold.release().await {
            tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
        }
        taken
    }

    /// Under the adoption lock: no Legacy send since the baseline or the fence, the same bind,
    /// and the same eligible bytes. The init reads the rollout from its first byte.
    fn recheck(
        &self,
        at: Baseline,
        fence_sends: (u64, u64),
        (source, seq): &(SourceId, u64),
        checked: &Checked,
        debts: Option<&adoption::ChildDebt>,
    ) -> Result<Vec<InitSource>, Taken> {
        let prefix = &checked.prefix;
        if self.provider == ShadowProvider::Codex
            && self.candidate.first_proof(source).map_err(Taken::Skip)? != checked.admission
        {
            return Err(Taken::Skip(
                "first admission changed during the intake fence".into(),
            ));
        }
        // A send started since the baseline may be this rollout's; one only finished is older.
        let sends = self.candidate.sends();
        if sends.0 != at.sends.0 || sends.0 != fence_sends.0 {
            return Err(Taken::Skip(
                "a Legacy body send started while O fenced the takeover".into(),
            ));
        }
        if sends != fence_sends {
            return Err(Taken::Retry(
                "a Legacy body send finished while O fenced the takeover".into(),
            ));
        }
        // The admitted path already holds this source authority and revalidates its policy.
        // Reading unjudged history here avoids reacquiring that same authority in the log port.
        let events = if checked.admission.is_some() {
            self.log
                .binding_history(self.channel)
                .map(renumbered::first_named)
                .map_err(Taken::Final)?
        } else {
            self.events()?
        };
        if let Some(debts) = debts {
            debts
                .recheck(&events, self.candidate)
                .map_err(Taken::Retry)?;
        }
        if let Some(proof) = self.first_successor
            && !proof.still_holds(self.store, self.candidate, self.channel, &events, sends)
        {
            return Err(Taken::Skip(
                "the first Claude successor no longer has a proven output-free predecessor".into(),
            ));
        }
        if checked.admission.as_ref().is_some_and(|proof| {
            !events
                .iter()
                .any(|event| event.seq == *seq && proof.names_binding(event))
        }) {
            return Err(Taken::Skip(
                "binding execution changed during the intake fence".into(),
            ));
        }
        if let Some((parent, checked)) = self.protected_parent.zip(checked.protected.as_ref()) {
            let (again, sources) = super::claude::thread::plan(&events, parent)
                .ok_or_else(|| Taken::Retry("protected Claude binding disappeared".into()))?;
            if again.0 != *source || again.1 != *seq || sources != *checked {
                return Err(Taken::Retry(
                    "protected Claude source frontier changed".into(),
                ));
            }
            super::claude::thread::verify(&sources).map_err(Taken::Retry)?;
            return Ok(sources);
        }
        let now = if self.provider == ShadowProvider::Claude {
            super::claude::takeover_binding(&events, at.seq)
        } else {
            bound_after(&events, at.seq)
        };
        if now.as_ref().is_none_or(|(s, q)| s != source || q != seq) {
            return Err(Taken::Retry(
                "the binding moved while O fenced the takeover".into(),
            ));
        }
        if checked.admission.is_some() {
            prefix
                .preserved_in(source)
                .map_err(|verdict| match verdict {
                    Verdict::Wait(detail) => Taken::Retry(detail),
                    Verdict::Refuse(detail) => Taken::Skip(detail),
                    Verdict::Eligible(_) => unreachable!(),
                })?;
        }
        let verdict = if checked.admission.is_some() {
            prefix::buffered(source)
        } else {
            (self.judge)(source)
        };
        match verdict {
            Verdict::Eligible(now) if now == *prefix => {}
            Verdict::Eligible(_) => {
                return Err(Taken::Again(
                    "the rollout grew while O fenced the takeover".into(),
                ));
            }
            Verdict::Wait(detail) => return Err(Taken::Retry(detail)),
            Verdict::Refuse(detail) => return Err(Taken::Skip(detail)),
        }
        Ok(vec![InitSource {
            source_id: source.clone(),
            delivery_start: 0,
            prefix_hash: hex::encode(Sha256::digest(b"")),
        }])
    }
}

/// The source the log binds now with the seq that bound it, when that seq is above `after`.
pub(in crate::services::tui_o::writer) fn bound_after(
    events: &[BindingEvent],
    after: u64,
) -> Option<(SourceId, u64)> {
    let (source, _) = adoption::current(events)?;
    let seq = events.iter().rev().find_map(|event| match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(bound),
            ..
        }
        | BindingRecord::Resolved { source: bound, .. }
            if *bound == source =>
        {
            Some(event.seq)
        }
        _ => None,
    })?;
    (seq > after).then_some((source, seq))
}
