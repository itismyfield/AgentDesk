use sha2::{Digest, Sha256};

use super::Wake;
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{InitOrigin, InitSource, OStore};
use crate::services::tui_o::writer::activation;
use crate::services::tui_o::writer::adoption;
use crate::services::tui_o::writer::binding::{BindingEvent, BindingEvents, bound_source};
use crate::services::tui_o::writer::host::{Custody, FencedFacts, HostIo, release, until_owned};
use crate::services::tui_o::writer::renumbered;

mod eof;
pub(super) mod prefix;
use prefix::{Prefix, Verdict};

struct Checked {
    prefix: Prefix,
    protected: Option<Vec<InitSource>>,
}

/// Why a takeover attempt did not commit.
#[derive(Debug)]
pub(super) enum Taken {
    /// The same rollout is judged again on the next wake.
    Retry(String),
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
    pub(super) predecessor: Option<super::claude::Predecessor<'a>>,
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
        predecessor: None,
    };
    let mut changes = candidate.first_changes();
    let (mut baseline, mut logged) = (None, None);
    loop {
        if candidate.peek() != Adoption::Deferred {
            return false;
        }
        if io.late_adopt_enabled() {
            until_owned(gate).await;
            let sampled = baseline.map_or_else(|| takeover.baseline(), Ok);
            let parts = ((store, log), candidate, gate);
            if let Some(done) = super::unbound(io, (channel, takeover.provider), parts).await {
                return done;
            }
            let outcome = match sampled {
                Ok(after) => {
                    baseline = Some(after);
                    match eof::take(&takeover, after).await {
                        Ok(false) => takeover.attempt(after).await,
                        Ok(true) => {
                            tracing::info!(channel, "[tui_o] Codex takeover committed at EOF");
                            return true;
                        }
                        Err(refused) => Err(refused),
                    }
                }
                Err(taken) => Err(taken),
            };
            match outcome {
                Ok(()) => {
                    tracing::info!(channel, baseline, "[tui_o] Codex takeover committed");
                    return true;
                }
                Err(Taken::Final(detail)) => {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                Err(Taken::Again(_)) => continue,
                Err(Taken::Skip(detail)) => {
                    tracing::info!(
                        channel,
                        detail,
                        baseline,
                        "[tui_o] Codex takeover skips this rollout"
                    );
                    baseline = None;
                    #[cfg(test)]
                    tokio::task::yield_now().await;
                    continue;
                }
                Err(Taken::Retry(detail)) => {
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(channel, detail, "[tui_o] Codex takeover waits");
                        logged = Some(detail);
                    }
                }
            }
        }
        tokio::select! {
            () = wake.wait() => {},
            changed = changes.changed() => { if changed.is_err() { return false; } }
        }
    }
}

impl<I: HostIo> Takeover<'_, I> {
    pub(super) fn events(&self) -> Result<Vec<BindingEvent>, Taken> {
        let events = self.log.binding_events_since(self.channel, 0);
        events.map(renumbered::first_named).map_err(Taken::Final)
    }

    fn baseline(&self) -> Result<u64, Taken> {
        Ok(self.events()?.last().map_or(0, |event| event.seq))
    }

    fn clear_excludes(&self) -> Result<(), Taken> {
        if self.provider == ShadowProvider::Codex && !self.candidate.first_ready() {
            return Err(Taken::Skip("a clear excludes this takeover".into()));
        }
        Ok(())
    }

    async fn attempt(&self, after: u64) -> Result<(), Taken> {
        if !self.candidate.first_ready() {
            return Err(Taken::Retry("a clear is in progress".into()));
        }
        let events = self.events()?;
        let Some(bound) = bound_after(&events, after) else {
            return Err(Taken::Retry("no rollout bound since the baseline".into()));
        };
        match (self.judge)(&bound.0) {
            // Turn mode is confirmed after the taken turn, so a rollout with no prompt is not taken yet.
            Verdict::Eligible(prefix) if prefix.prompt_end.is_none() => Err(Taken::Retry(
                "the takeover rollout has no first user prompt yet".into(),
            )),
            Verdict::Eligible(prefix) => self.commit(after, &bound, &prefix).await,
            Verdict::Wait(detail) => Err(Taken::Retry(detail)),
            Verdict::Refuse(detail) => Err(Taken::Skip(detail)),
        }
    }

    /// The intake fence is held from before the final checks until the init is published.
    pub(super) async fn commit(
        &self,
        after: u64,
        bound: &(SourceId, u64),
        prefix: &Prefix,
    ) -> Result<(), Taken> {
        self.clear_excludes()?;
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
                self.recheck(after, bound, &checked).map_err(|taken| {
                    let detail = taken.detail().to_owned();
                    why = Some(taken);
                    detail
                })
            };
            let local = || {
                let custody = io.local_custody(channel, self.provider)?;
                if let Some(sources) = checked.protected.as_deref()
                    && matches!(&custody, Custody::PendingStart(_))
                {
                    return Ok(!custody.owns_pending(sources));
                }
                Ok(false)
            };
            let result = self.gate.admit(|epoch| {
                (epoch == expected).then(|| {
                    activation::activate_takeover(
                        self.store,
                        channel,
                        (facts, queued_bodies),
                        local,
                        self.candidate,
                        sources,
                        self.origin,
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

    fn recheck(
        &self,
        after: u64,
        (source, seq): &(SourceId, u64),
        checked: &Checked,
    ) -> Result<Vec<InitSource>, Taken> {
        let prefix = &checked.prefix;
        self.clear_excludes()?;
        let events = self.events()?;
        match self.predecessor.as_ref() {
            Some(super::claude::Predecessor::Closed(snapshot)) => snapshot
                .verify(super::claude::predecessor_log(&events, after))
                .map_err(|detail| Taken::Retry(detail.to_string()))?,
            Some(super::claude::Predecessor::First(proof))
                if !proof.still_holds(self.store, self.candidate, self.channel, &events) =>
            {
                return Err(Taken::Skip(
                    "the first Claude successor no longer has a proven output-free predecessor"
                        .into(),
                ));
            }
            _ => {}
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
            super::claude::takeover_binding(&events, after)
        } else {
            bound_after(&events, after)
        };
        if now.as_ref().is_none_or(|(s, q)| s != source || q != seq) {
            return Err(Taken::Retry(
                "the binding moved while O fenced the takeover".into(),
            ));
        }
        match (self.judge)(source) {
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
    let seq = events
        .iter()
        .rfind(|event| bound_source(event) == Some(&source))?
        .seq;
    (seq > after).then_some((source, seq))
}
