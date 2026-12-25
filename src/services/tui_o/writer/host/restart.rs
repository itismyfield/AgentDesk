//! A joined writer can restart once per halt reason under its original claim.

use super::super::actor::native_input::hold_after_policy;
use super::recover::recover;
use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::resume;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HaltReason {
    TransientIo(std::io::ErrorKind),
    MissingSource,
}

impl HaltReason {
    fn of(cause: &StopCause) -> Option<Self> {
        match (&cause.alarm, cause.io) {
            (WriterAlarm::HaltedMissingSource { .. }, None) => Some(Self::MissingSource),
            (_, Some(kind)) if resume::resumable(cause) => Some(Self::TransientIo(kind)),
            _ => None,
        }
    }
}

impl Readiness {
    pub async fn clear_blocked(&self, channel: u64) -> Result<(), String> {
        let sender = locked(&self.live)
            .get(&channel)
            .and_then(|live| live.clear_blocked.clone());
        let Some(sender) = sender else { return Ok(()) };
        let (reply, result) = oneshot::channel();
        sender
            .try_send(reply)
            .map_err(|_| "blocked writer unavailable")?;
        result
            .await
            .map_err(|_| "writer stopped before readiness")?
    }
}

fn attempts(retried: &[HaltReason]) -> u32 {
    u32::try_from(retried.len()).unwrap_or(u32::MAX)
}

impl<I: HostIo> Hosted<'_, I> {
    pub(super) async fn serve(self, mut store: ChannelStore) {
        let channel = self.channel;
        let mut retried: Vec<HaltReason> = Vec::new();
        let mut cleared = None;
        let mut observed = missing::Observation::default();
        loop {
            let known: Vec<_> = store
                .cursors()
                .map(|cursor| {
                    let present = std::fs::metadata(&cursor.source.path).is_ok();
                    (cursor.source.clone(), present)
                })
                .collect();
            #[cfg(unix)]
            let epoch = self.gate.current().epoch();
            let start = resume::with_proof_budget(Box::pin(observed.starting(&self)), |alarm| {
                hold_after_policy(
                    &self.alarms,
                    channel,
                    "missing-source restart metadata wait cap reached",
                    alarm,
                );
            });
            let Some(observation) = unless_stopped(&self.stopping, start).await else {
                break;
            };
            let Some(absent) = observation else {
                self.quarantine().await;
                break;
            };
            #[cfg(unix)]
            let absent = absent
                && match missing::prepare_absence(&self, &mut store, epoch) {
                    Ok(park) => park,
                    Err(error) => {
                        hold(
                            &self.alarms,
                            channel,
                            &format!("missing source retirement: {error:?}"),
                        );
                        self.quarantine().await;
                        break;
                    }
                };
            let run = self.run(store, attempts(&retried), absent, cleared.take());
            let Some((cause, ready)) = Box::pin(run).await else {
                break;
            };
            let alarm = &cause.alarm;
            tracing::error!(channel, ?alarm, "[tui_o] writer actor stopped");
            if !retried.is_empty() {
                self.alarms.resume_pending(channel, false);
            }

            if matches!(alarm, WriterAlarm::Blocked { .. }) {
                let Some((recovered, reply)) = self.await_clear(&cause).await else {
                    break;
                };
                store = recovered;
                cleared = Some(reply);
                retried.clear();
                observed = missing::Observation::default();
                continue;
            }

            let missing = match alarm {
                WriterAlarm::HaltedMissingSource { source, .. } if cause.io.is_none() => {
                    Some(source)
                }
                _ => None,
            };
            let reason = HaltReason::of(&cause);
            let repeated = reason.is_some_and(|reason| retried.contains(&reason));
            let transient = resume::resumable(&cause);
            let recovered = if transient && !repeated {
                self.alarms.resume_pending(channel, true);
                observed = missing::Observation::default();
                self.retry_io(&cause, attempts(&retried) + 1).await
            } else if let Some(source) = missing {
                let replayed = self.replay(&cause);
                let claude = replayed
                    .as_ref()
                    .and_then(|store| missing::ClaudeMissing::identify(&self, store, source))
                    .map(Arc::new);
                if !repeated
                    && replayed.is_some()
                    && claude.is_none()
                    && observed.sessionless_runtime_loss(source, &known, ready)
                {
                    // Existing release for a source lost after a sessionless start.
                    self.io.writer_unavailable(channel);
                    break;
                }
                if replayed.is_some() && !repeated {
                    if claude.is_none() {
                        self.allow_fresh(replayed.as_ref(), None);
                    }
                    self.retry_missing(&cause, source, &known, &mut observed, claude.as_ref())
                        .await
                } else {
                    None
                }
            } else {
                if transient {
                    let _ = self.replay(&cause);
                }
                None
            };

            let Some(recovered) = recovered else {
                if transient && !repeated {
                    self.alarms.resume_pending(channel, false);
                }
                if !*self.stopping.borrow()
                    && matches!(alarm, WriterAlarm::HaltedMissingSource { .. })
                    && (cause.io.is_some() || repeated)
                {
                    hold(&self.alarms, self.channel, "writer recovery exhausted");
                }
                self.quarantine().await;
                break;
            };
            self.allow_fresh(Some(&recovered), None);
            if unless_stopped(&self.stopping, until_owned(self.gate))
                .await
                .is_none()
            {
                if transient {
                    self.alarms.resume_pending(channel, false);
                }
                break;
            }
            retried.extend(reason);
            store = recovered;
            super::super::deliver::seed_last_posted(channel, store.ledger());
        }
        if !retried.is_empty() {
            self.alarms.resume_pending(channel, false);
        }
    }

    pub(super) fn allow_fresh(
        &self,
        codex_store: Option<&ChannelStore>,
        claude: Option<&Arc<missing::ClaudeMissing>>,
    ) {
        if let Some(live) = locked(&self.claim.readiness.live).get_mut(&self.channel) {
            live.halted_fresh = self.provider == ShadowProvider::Codex && codex_store.is_some();
            live.claude_missing = claude.cloned();
        }
    }

    async fn retry_missing(
        &self,
        cause: &StopCause,
        source: &SourceId,
        known: &[(SourceId, bool)],
        observed: &mut missing::Observation,
        claude: Option<&Arc<missing::ClaudeMissing>>,
    ) -> Option<ChannelStore> {
        let mut budget = resume::ProofBudget::default();
        let mut retry = false;
        loop {
            let proof = async {
                if retry {
                    tokio::time::sleep(actor::POLL_INTERVAL).await;
                }
                observed
                    .wait_for_evidence(self, source, known, claude)
                    .await
            };
            let evidence = unless_stopped(
                &self.stopping,
                budget.wait(Box::pin(proof), |alarm| {
                    hold_after_policy(
                        &self.alarms,
                        self.channel,
                        "missing-source evidence wait cap reached",
                        alarm,
                    );
                }),
            )
            .await??;
            let mut store = self.replay(cause)?;
            let Some((claude, evidence)) = claude.zip(evidence) else {
                return Some(store);
            };
            unless_stopped(&self.stopping, until_owned(self.gate)).await?;
            match claude.retire(self, &mut store, &evidence) {
                Ok(true) => return Some(store),
                Ok(false) => retry = true,
                Err(error) => {
                    hold(
                        &self.alarms,
                        self.channel,
                        &format!("missing source retirement: {error:?}"),
                    );
                    return None;
                }
            }
        }
    }

    async fn await_clear(&self, cause: &StopCause) -> Option<(ChannelStore, ClearReply)> {
        let (sender, mut requests) = mpsc::channel(1);
        locked(&self.claim.readiness.live)
            .get_mut(&self.channel)?
            .clear_blocked = Some(sender);
        self.mark_unavailable();
        while let Some(Some(reply)) = unless_stopped(&self.stopping, requests.recv()).await {
            let result = self
                .replay(cause)
                .ok_or_else(|| "blocked ledger recovery failed".to_owned())
                .and_then(|mut store| {
                    if !owned_now(self.gate) {
                        return Err("writer ownership lost".into());
                    }
                    store
                        .clear_rejected()
                        .map_err(|error| format!("{error:?}"))?;
                    Ok(store)
                });
            match result {
                Ok(store) => return Some((store, reply)),
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
        }
        None
    }

    fn mark_unavailable(&self) {
        self.allow_fresh(None, None);
        if !*self.stopping.borrow() {
            self.io.writer_unavailable(self.channel);
        }
    }

    async fn quarantine(&self) {
        self.allow_fresh(None, None);
        self.claim
            .quarantine_boot(self.io, &self.stopping, "writer recovery exhausted")
            .await;
    }

    fn replay(&self, cause: &StopCause) -> Option<ChannelStore> {
        match recover(self.runtime_root, self.channel, cause.unsent.as_ref()) {
            Ok(Recovered::Store(store)) => self.safe_replay(*store),
            Ok(Recovered::Fresh(_)) => {
                hold(&self.alarms, self.channel, "init missing on resume");
                None
            }
            Err(error) => {
                hold(&self.alarms, self.channel, &error.detail);
                None
            }
        }
    }

    fn safe_replay(&self, store: ChannelStore) -> Option<ChannelStore> {
        // Recovery may withdraw a Prepared that demonstrably never reached POST. An open
        // Prepared after that withdrawal has an unknown result and cannot authorize a retry.
        if store.ledger().unresolved().is_some() {
            hold(
                &self.alarms,
                self.channel,
                "POST result unknown after replay",
            );
            return None;
        }
        Some(store)
    }

    async fn retry_io(&self, cause: &StopCause, attempt: u32) -> Option<ChannelStore> {
        let mut backoff = resume::Backoff::default();
        loop {
            let wait = backoff.next_wait(|alarm| {
                hold_after_policy(
                    &self.alarms,
                    self.channel,
                    "writer store retry cap reached",
                    alarm,
                );
            })?;
            tracing::warn!(
                channel = self.channel, ?wait,
                io = ?cause.io, "[tui_o] waiting to replay after a transient store halt"
            );
            unless_stopped(&self.stopping, tokio::time::sleep(wait)).await?;
            let phase = self.boot.attempt(attempt).phase("recover");
            let recovered = recover(self.runtime_root, self.channel, cause.unsent.as_ref());
            phase.finish(if recovered.is_ok() { "ok" } else { "held" });
            match recovered {
                Ok(Recovered::Store(store)) => return self.safe_replay(*store),
                Err(error) if error.transient => {
                    tracing::warn!(
                        channel = self.channel,
                        detail = error.detail,
                        "[tui_o] writer store recovery failed transiently; waiting again"
                    );
                }
                Ok(Recovered::Fresh(_)) => {
                    hold(&self.alarms, self.channel, "init missing on resume");
                    return None;
                }
                Err(error) => {
                    hold(&self.alarms, self.channel, &error.detail);
                    return None;
                }
            }
        }
    }
}
