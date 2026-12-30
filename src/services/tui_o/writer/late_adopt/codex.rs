use sha2::{Digest, Sha256};

use super::{Hold, Observed, Wake};
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{InitOrigin, InitSource, OStore};
use crate::services::tui_o::writer::activation::{self, ActivationFacts};
use crate::services::tui_o::writer::adoption;
use crate::services::tui_o::writer::binding::{BindingEvent, BindingEvents, bound_source};
use crate::services::tui_o::writer::host::{FencedFacts, HostIo, Waiting, release, until_owned};
use crate::services::tui_o::writer::renumbered;

mod eof;
pub(super) mod prefix;
use prefix::{Prefix, Verdict};

struct Checked {
    prefix: Prefix,
    protected: Option<Vec<InitSource>>,
}

#[derive(Debug)]
pub(super) enum Taken {
    Retry(String),
    Wait(String, Hold),
    Again(String),
    Skip(String),
    Final(String),
}

impl Taken {
    pub(super) fn detail(&self) -> &str {
        match self {
            Self::Wait(detail, _)
            | Self::Retry(detail)
            | Self::Again(detail)
            | Self::Skip(detail)
            | Self::Final(detail) => detail,
        }
    }
}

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
            let events = takeover.events();
            let observed = Observed::new(events.as_deref().unwrap_or_default());
            let parts = ((store, log), candidate, gate);
            let refusal = match super::unbound(io, (channel, takeover.provider), parts).await {
                Ok(done) => return done,
                Err(reason) => reason,
            };
            let outcome = match events {
                Ok(_) => {
                    let after = baseline.unwrap_or(observed.seq);
                    baseline = Some(after);
                    match eof::take(&takeover, after).await {
                        Ok(false) => takeover.attempt(after, &refusal).await,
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
                    let reason = super::claude::safe_reason(&detail, "Codex takeover blocked");
                    candidate.observe_late_adoption_reason(reason);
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
                Err(taken @ (Taken::Retry(_) | Taken::Wait(_, _))) => {
                    let detail = taken.detail().to_owned();
                    let reason = super::claude::safe_reason(&detail, "Codex takeover waits");
                    candidate.observe_late_adoption_reason(reason);
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(channel, detail, "[tui_o] Codex takeover waits");
                        logged = Some(detail);
                    }
                    if let Taken::Wait(_, hold) = taken {
                        let at = Waiting {
                            io,
                            channel,
                            provider: takeover.provider,
                            candidate,
                            gate,
                            store,
                            log,
                        };
                        observed.wait(&mut wake, &at, hold).await;
                        continue;
                    }
                }
            }
        }
        tokio::select! {
            _ = wake.wait() => {},
            changed = changes.changed() => { if changed.is_err() { return false; } }
        }
    }
}

impl<I: HostIo> Takeover<'_, I> {
    pub(super) fn events(&self) -> Result<Vec<BindingEvent>, Taken> {
        let events = self.log.binding_events_since(self.channel, 0);
        events.map(renumbered::first_named).map_err(Taken::Final)
    }

    fn clear_excludes(&self) -> Result<(), Taken> {
        if self.provider == ShadowProvider::Codex && !self.candidate.first_ready() {
            return Err(Taken::Skip("a clear excludes this takeover".into()));
        }
        Ok(())
    }

    async fn attempt(&self, after: u64, refusal: &str) -> Result<(), Taken> {
        if !self.candidate.first_ready() {
            return Err(Taken::Retry("a clear is in progress".into()));
        }
        let events = self.events()?;
        let Some(bound) = bound_after(&events, after) else {
            let reason = super::claude::safe_reason(refusal, "no rollout bound since the baseline");
            return Err(if events.is_empty() {
                Taken::Retry(reason.into())
            } else {
                Taken::Wait(reason.into(), Hold::Binding)
            });
        };
        match (self.judge)(&bound.0) {
            Verdict::Eligible(prefix) if prefix.prompt_end.is_none() => Err(Taken::Wait(
                "the takeover rollout has no first user prompt yet".into(),
                Hold::OpenTurn,
            )),
            Verdict::Eligible(prefix) => self.commit(after, &bound, &prefix).await,
            Verdict::Wait(detail) => Err(Taken::Wait(detail, Hold::OpenTurn)),
            Verdict::Refuse(detail) => Err(Taken::Skip(detail)),
        }
    }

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
        let channel = self.channel;
        let before = || {
            #[cfg(any(test, feature = "test-support"))]
            activation::test_hook::run(channel, activation::test_hook::Step::BeforeFence)
                .map_err(Taken::Retry)?;
            Ok(())
        };
        let write = |expected, facts: ActivationFacts| {
            #[cfg(any(test, feature = "test-support"))]
            activation::test_hook::run(channel, activation::test_hook::Step::AfterFence)
                .map_err(Taken::Retry)?;
            if let Some(detail) = facts.final_blocker(self.candidate) {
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
            let result = self.gate.admit(|epoch| {
                (epoch == expected).then(|| {
                    activation::activate_takeover(
                        self.store,
                        channel,
                        facts,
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
        };
        self.under_fence(before, write).await
    }

    async fn under_fence(
        &self,
        before: impl FnOnce() -> Result<(), Taken>,
        write: impl FnOnce(u64, ActivationFacts) -> Result<(), Taken>,
    ) -> Result<(), Taken> {
        let channel = self.channel;
        let expected =
            self.gate.current().epoch().ok_or_else(|| {
                Taken::Retry("gateway ownership changed before O activation".into())
            })?;
        before()?;
        let FencedFacts { hold, facts } = self
            .io
            .intake_fence(channel, self.provider)
            .await
            .map_err(Taken::Retry)?;
        let taken = write(expected, facts);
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
