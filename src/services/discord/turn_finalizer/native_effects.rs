use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

use poise::serenity_prelude::MessageId;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use super::terminal_handler::native_supply::native_completion::{CompletionPayload, capture_stamp};
use super::terminal_handler::withdrawal_notice_expired;
use super::{Arc, ChannelId, SharedData};
use crate::db::turns::TerminalOutcome;
use crate::services::discord::shared_state::PortFuture;
use crate::services::discord::{
    inflight::InflightTurnState, receipt_settle, turn_view_reconciler::TurnViewTarget,
};
use crate::services::provider::ProviderKind;
use crate::services::tui_input::human_frame::history::v2::native::{
    Disposition as LegacyDisposition, proof::Evidence,
};
use crate::services::tui_o::{
    shadow::{CapturedRecord, ShadowProvider, UnitKind, capture::MAX_PARTIAL_BYTES},
    writer::pieces::{Derived, UnitDeriver},
};
use crate::services::turn_orchestrator::native_settlement::{
    Attempt, AttemptId, ChannelStore, ClearHostResult, Command, Disposition, EffectCapture,
    EffectClaim, EffectConfirmation, EffectReason, EffectStep, Outcome, ReceiptKind, SourceBinding,
    SourceGrant, SourceId, SourceRelease, SourceSeal,
};

pub(super) mod projection;

type Channel = Arc<ChannelOwner>;

pub struct ChannelOwner {
    store: tokio::sync::Mutex<ChannelStore>,
    drive: tokio::sync::Mutex<()>,
}

impl ChannelOwner {
    pub async fn lock(&self) -> tokio::sync::MutexGuard<'_, ChannelStore> {
        self.store.lock().await
    }

    pub fn try_lock(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, ChannelStore>, tokio::sync::TryLockError> {
        self.store.try_lock()
    }
}
type OriginalGroup = (
    crate::services::turn_orchestrator::queued_head::v2_types::AttemptRef,
    Vec<crate::services::turn_orchestrator::queued_head::QueueIdentity>,
);

type CommitClearHost = for<'a> fn(
    &'a Arc<SharedData>,
    ChannelId,
    &'a ChannelOwner,
    uuid::Uuid,
    ClearHostResult,
) -> PortFuture<'a, Result<(), String>>;

pub struct NativeClearPorts {
    pub resume: for<'a> fn(&'a Arc<SharedData>, ChannelId) -> PortFuture<'a, ()>,
    pub commit_host: CommitClearHost,
}

pub struct ChannelOwners {
    root: crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot,
    channels: dashmap::DashMap<u64, Arc<tokio::sync::OnceCell<Channel>>>,
    recovered: std::collections::BTreeSet<u64>,
    clear_ports: Option<NativeClearPorts>,
}

impl ChannelOwners {
    pub fn new(
        root: crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot,
    ) -> Result<Self, crate::services::turn_orchestrator::native_settlement::StoreError> {
        let recovered = root.channels()?.into_iter().collect();
        Ok(Self {
            root,
            channels: Default::default(),
            recovered,
            clear_ports: None,
        })
    }

    pub fn with_clear_ports(mut self, ports: NativeClearPorts) -> Self {
        self.clear_ports = Some(ports);
        self
    }

    pub(in crate::services::discord) fn clear_ports(&self) -> Option<&NativeClearPorts> {
        self.clear_ports.as_ref()
    }

    pub async fn existing(&self, channel: u64) -> Result<Option<Channel>, String> {
        if !self.knows(channel) {
            return Ok(None);
        }
        self.channel(channel).await.map(Some)
    }

    pub fn knows(&self, channel: u64) -> bool {
        self.recovered.contains(&channel) || self.channels.contains_key(&channel)
    }

    pub fn recovery_channels(&self) -> impl Iterator<Item = u64> + '_ {
        self.recovered.iter().copied()
    }

    pub async fn channel(&self, channel: u64) -> Result<Channel, String> {
        let cell = self.channels.entry(channel).or_default().clone();
        let root = self.root.clone();
        cell.get_or_try_init(|| async move {
            let store = tokio::task::spawn_blocking(move || root.open(channel))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("{error:?}"))?;
            Ok(Arc::new(ChannelOwner {
                store: tokio::sync::Mutex::new(store),
                drive: Default::default(),
            }))
        })
        .await
        .cloned()
    }

    pub(super) async fn bind_source(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        use crate::services::tui_o::shadow::capture::SourceCapture;
        let root = self.root.clone();
        let key = SourceId {
            path: source
                .transcript
                .to_str()
                .ok_or("native source path is not UTF-8")?
                .to_owned(),
            ino: source.file[1],
        };
        let logical = source.target["owner"]
            .as_str()
            .ok_or("native source owner missing")?;
        let nonce = source.target["execution_nonce"]
            .as_str()
            .ok_or("native source nonce missing")?;
        if attempt.namespace != root.namespace() {
            return Err("native source namespace changed".into());
        }
        let binding = SourceBinding {
            namespace: attempt.namespace.clone(),
            channel,
            logical: logical.into(),
            nonce: nonce.into(),
            ordinal,
            session: source.session_id.clone(),
            file: source.file,
            start: source.offset,
        };
        let owner = self.channel(channel).await?;
        if owner
            .lock()
            .await
            .source_route(&key)
            .is_some_and(|route| route.release.is_none())
        {
            return owner
                .lock()
                .await
                .bind_exact_source(
                    attempt,
                    source,
                    ordinal,
                    binding.start,
                    Some((binding, None)),
                )
                .await
                .map_err(|error| format!("{error:?}"));
        }
        let attempt = attempt.clone();
        let device = binding.file[0];
        let lock_key = root.source_lock_key(&key);
        let runtime = tokio::runtime::Handle::current();
        let prior = {
            let root = root.clone();
            let key = key.clone();
            let lock_key = lock_key.clone();
            let session = binding.session.clone();
            tokio::task::spawn_blocking(move || {
                crate::services::session_host::with_session_temp_source_authority(&lock_key, || {
                    root.source_route(&key, device, &session)
                })
                .map_err(|error| format!("{error:?}"))
            })
            .await
            .map_err(|error| error.to_string())??
        };
        let predecessor = match &prior {
            Some((_, route)) if route.binding.namespace != attempt.namespace => {
                return Err("native source is owned by another token namespace".into());
            }
            Some((_, route)) if route.binding.channel != channel => {
                Some(self.channel(route.binding.channel).await?)
            }
            _ => None,
        };
        tokio::task::spawn_blocking(move || {
            crate::services::session_host::with_session_temp_source_authority(
                &lock_key,
                move || {
                    let newest = root
                        .source_route(&key, binding.file[0], &binding.session)
                        .map_err(|error| format!("{error:?}"))?;
                    if prior != newest {
                        return Err("native source ownership changed".into());
                    }
                    runtime.block_on(async move {
                        let first = newest.is_none();
                        if let Some((old_key, old)) = newest {
                            if old.binding.channel == channel {
                                if old_key != key || old.release.is_some() {
                                    return Err(
                                        "native source cannot reenter its closed ownership".into(),
                                    );
                                }
                            } else {
                                let predecessor =
                                    predecessor.ok_or("native predecessor unavailable")?;
                                let sealed =
                                    old.seal.ok_or("native source predecessor is still open")?;
                                let release = SourceRelease {
                                    serial: old.serial,
                                    from: old.binding.clone(),
                                    to: binding.clone(),
                                    to_attempt: attempt.clone(),
                                    through: sealed.through,
                                    digest: sealed.digest,
                                };
                                if old.release.as_ref().is_some_and(|saved| saved != &release)
                                    || source.offset < release.through
                                {
                                    return Err("native source handoff coordinate changed".into());
                                }
                                let witness = crate::services::tui_o::shadow::SourceId {
                                    session_id: source.session_id.clone(),
                                    path: source.transcript.clone(),
                                    dev: source.file[0],
                                    ino: source.file[1],
                                };
                                SourceCapture::reopen(witness, release.through, &release.digest)
                                    .map_err(|error| error.to_string())?;
                                predecessor
                                    .lock()
                                    .await
                                    .check_source_release(&old_key, &release)
                                    .map_err(|error| format!("{error:?}"))?;
                                root.pin_source_address(
                                    &key,
                                    binding.file[0],
                                    &old.binding,
                                    old.serial,
                                )
                                .map_err(|error| format!("{error:?}"))?;
                                owner
                                    .lock()
                                    .await
                                    .stage_source_grant(
                                        &attempt,
                                        SourceGrant {
                                            source: source.clone(),
                                            release: release.clone(),
                                        },
                                    )
                                    .await
                                    .map_err(|error| format!("{error:?}"))?;
                                predecessor
                                    .lock()
                                    .await
                                    .release_source(old_key, release.clone())
                                    .await
                                    .map_err(|error| format!("{error:?}"))?;
                                return owner
                                    .lock()
                                    .await
                                    .bind_exact_source(
                                        &attempt,
                                        source,
                                        ordinal,
                                        binding.start,
                                        Some((binding, Some(release))),
                                    )
                                    .await
                                    .map_err(|error| format!("{error:?}"));
                            }
                        }
                        if first {
                            root.pin_source_address(&key, binding.file[0], &binding, 1)
                                .map_err(|error| format!("{error:?}"))?;
                        }
                        owner
                            .lock()
                            .await
                            .bind_exact_source(
                                &attempt,
                                source,
                                ordinal,
                                binding.start,
                                Some((binding, None)),
                            )
                            .await
                            .map_err(|error| format!("{error:?}"))
                    })
                },
            )
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub(in crate::services::discord) async fn recover_source_grants(
        &self,
        channel: u64,
        owner: &ChannelOwner,
    ) -> Result<(), String> {
        let staged = owner.lock().await.staged_source_grants();
        for (attempt, grant) in staged {
            self.bind_source(channel, &attempt, grant.source, grant.release.to.ordinal)
                .await?;
        }
        Ok(())
    }

    pub(in crate::services::discord) async fn seal_execution(
        &self,
        channel: u64,
        logical: &str,
        nonce: &str,
    ) -> Result<(), String> {
        use crate::services::tui_o::shadow::capture::SourceCapture;
        let Some(owner) = self.existing(channel).await? else {
            return Ok(());
        };
        let candidates = owner.lock().await.source_bindings(nonce);
        for (id, binding) in candidates
            .into_iter()
            .filter(|(_, binding)| binding.logical == logical)
        {
            let path = std::path::PathBuf::from(&id.path);
            let source = crate::services::tui_o::shadow::SourceId {
                session_id: binding.session.clone(),
                path,
                dev: binding.file[0],
                ino: id.ino,
            };
            let seal = tokio::task::spawn_blocking(move || {
                let through = std::fs::metadata(&source.path)?.len();
                let capture = SourceCapture::open(source, through)?;
                let digest = capture.prefix_hash();
                capture.verify_eof(through, &digest)?;
                Ok::<_, std::io::Error>(SourceSeal {
                    binding,
                    through,
                    digest,
                })
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
            owner
                .lock()
                .await
                .seal_source(id, seal)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        Ok(())
    }

    pub fn opened(&self, channel: u64) -> Option<Channel> {
        self.channels.get(&channel)?.get().cloned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_source_for_tests(
        &self,
        channel: u64,
        attempt: &AttemptId,
        source: crate::domain::human_input::native_source::Source,
        ordinal: u64,
    ) -> Result<(), String> {
        self.bind_source(channel, attempt, source, ordinal).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn recover_source_grants_for_tests(
        &self,
        channel: u64,
        owner: &ChannelOwner,
    ) -> Result<(), String> {
        self.recover_source_grants(channel, owner).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn seal_execution_for_tests(
        &self,
        channel: u64,
        logical: &str,
        nonce: &str,
    ) -> Result<(), String> {
        self.seal_execution(channel, logical, nonce).await
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn port_for_tests(
    channel: u64,
    shared: Arc<SharedData>,
    bindings: Arc<dyn crate::services::tui_o::writer::binding::BindingEvents>,
) -> crate::services::tui_o::writer::actor::native_input::NativePort {
    super::active_supply::port(channel, shared, bindings)
}

#[derive(Serialize, Deserialize)]
struct CapturedProof {
    evidence: Evidence,
    transcript: Option<CompletionPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    classifier_view: Option<serde_json::Value>,
}

pub fn capture_evidence(
    owner: &Attempt,
    attempt: &AttemptId,
    evidence: &Evidence,
    row: Option<&InflightTurnState>,
    classifier: Option<[u64; 2]>,
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
    active: bool,
) -> Result<(Command, EffectCapture), String> {
    let attribution = owner
        .attribution
        .as_ref()
        .ok_or("native attribution missing")?;
    let source = evidence
        .ticket
        .source
        .as_ref()
        .ok_or("native source missing")?;
    if evidence.namespace != attempt.namespace
        || attribution.key.attempt.nonce != attempt.key
        || evidence.ticket.channel_id == 0
        || serde_json::from_value(evidence.ticket.key.clone())
            .ok()
            .as_ref()
            != Some(&attribution.key)
        || evidence.ticket.owning_episode != attribution.owning_episode
        || source.target["execution_nonce"].as_str()
            != Some(attribution.key.attempt.target.execution_nonce.as_str())
        || source.provider != attribution.key.attempt.provider
    {
        return Err("native effect source or attempt changed".into());
    }

    if matches!(
        evidence.disposition,
        LegacyDisposition::Executed | LegacyDisposition::Cancelled
    ) {
        let bound = owner
            .phase
            .source()
            .ok_or("native completion source not committed")?;
        let member = evidence
            .membership_range
            .ok_or("native completion membership missing")?;
        let closer = evidence
            .closer_range
            .ok_or("native completion closer missing")?;
        let [start, end] = bound.range;
        if bound.owner != evidence.ticket.channel_id
            || source.transcript.to_str() != Some(bound.source.path.as_str())
            || source.file[1] != bound.source.ino
            || evidence.membership_row.as_deref().is_none_or(str::is_empty)
            || !(start <= member.0
                && member.0 < member.1
                && member.1 <= closer.0
                && closer.0 < closer.1
                && closer.1 <= end)
            || evidence.range != (member.1, closer.1)
            || owner.phase.receipts().is_none_or(|rows| {
                !rows.values().any(|receipt| {
                    receipt.source == bound.source
                        && receipt.generation == bound.generation
                        && (receipt.row, receipt.end) == member
                })
            })
        {
            return Err("native completion membership or closer not committed".into());
        }
    }

    let supersedes = match owner.phase.barrier() {
        Some(
            barrier
            @ crate::services::turn_orchestrator::native_settlement::Barrier::ForeignPrompt(
                _,
            ),
        ) if evidence.disposition == LegacyDisposition::Cancelled => Some(
            barrier
                .verified_interrupt(evidence)
                .ok_or("native interrupt proof changed")?,
        ),
        _ => None,
    };
    let detected = if supersedes.is_none() && (classifier.is_some() || active) {
        classifier_refusal(owner, evidence, classifier)?
    } else {
        None
    };
    if classifier.is_some() && detected.is_none() {
        return Err("native classifier does not match the committed member".into());
    }
    let reason = detected.map_or(EffectReason::Outcome, |notice_key| {
        EffectReason::ClassifierRefused { notice_key }
    });
    let disposition = if matches!(&reason, EffectReason::ClassifierRefused { .. }) {
        Disposition::Cancelled
    } else {
        match evidence.disposition {
            LegacyDisposition::Executed => Disposition::Executed,
            LegacyDisposition::Cancelled => Disposition::Cancelled,
            LegacyDisposition::WithdrawnNotExecuted => Disposition::Withdrawn,
            LegacyDisposition::TransferredUnverified => Disposition::Transferred,
            LegacyDisposition::OperatorReleased => {
                return Err("operator control requires a durable intent".into());
            }
        }
    };
    let transcript = (disposition == Disposition::Executed && row.is_some())
        .then(|| CompletionPayload::capture(evidence))
        .transpose()?;
    let proof = CapturedProof {
        evidence: evidence.clone(),
        transcript,
        transcript_version,
        classifier_view: None,
    };
    let confirmed_at = row
        .and_then(|row| row.terminal_receipt.map(|stamp| stamp.confirmed_at))
        .unwrap_or_else(chrono::Utc::now);
    let origins = row
        .and_then(|row| {
            row.provider_kind().map(|provider| {
                receipt_settle::receipt_origins(row, &provider, terminal_outcome(disposition))
            })
        })
        .unwrap_or_default();
    let outcome = Outcome {
        disposition,
        range: Some([evidence.range.0, evidence.range.1]),
    };
    let command = match supersedes {
        Some(proof) => Command::CommitSuperseded {
            proof,
            range: outcome.range,
        },
        None => Command::CommitOutcome(outcome),
    };
    Ok((
        command,
        EffectCapture {
            row: row
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| error.to_string())?,
            origins,
            confirmed_at,
            reason,
            proof: Some(serde_json::to_value(proof).map_err(|error| error.to_string())?),
        },
    ))
}

pub(super) async fn pin_classifier_view(
    shared: &SharedData,
    capture: &mut EffectCapture,
) -> Result<(), String> {
    if !matches!(capture.reason, EffectReason::ClassifierRefused { .. }) {
        return Ok(());
    }
    let proof = capture
        .proof
        .as_mut()
        .ok_or("native classifier source proof missing")?;
    let ticket: crate::services::tui_input::human_frame::history::v2::native::Ticket =
        serde_json::from_value(proof["evidence"]["ticket"].clone())
            .map_err(|error| error.to_string())?;
    let input = ticket.key["identity"]["primary"]
        .as_u64()
        .filter(|input| *input != 0)
        .ok_or("native classifier original missing")?;
    let queued = ticket.key["identity"]["queued_generation"]
        .as_u64()
        .ok_or("native classifier queue generation missing")?;
    let pending = ticket
        .owning_episode
        .as_ref()
        .map_or(queued, |episode| episode.generation);
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(ticket.channel_id),
        MessageId::new(input),
    );
    if let Some(view) = shared
        .turn_view_reconciler
        .capture_classifier_view(shared, target, (pending, queued))
        .await?
    {
        proof["classifier_view"] = view;
    }
    Ok(())
}

fn classifier_refusal(
    owner: &Attempt,
    evidence: &Evidence,
    refusal: Option<[u64; 2]>,
) -> Result<Option<String>, String> {
    let (Some(source), Some(member), Some((start, member_end))) = (
        evidence.ticket.source.as_ref(),
        evidence.membership_row.as_deref(),
        evidence.membership_range,
    ) else {
        return Ok(None);
    };
    let [refusal_start, end] = refusal.unwrap_or([member_end, evidence.range.1]);
    if source.provider != "claude"
        || refusal_start < member_end
        || refusal_start >= end
        || end > evidence.range.1
        || !matches!(
            evidence.disposition,
            LegacyDisposition::Cancelled | LegacyDisposition::Executed
        )
    {
        return Ok(None);
    }
    let Some(row) = owner
        .phase
        .receipts()
        .and_then(|rows| rows.get(&ReceiptKind::User))
    else {
        return Ok(None);
    };
    if row.row != start
        || row.end != member_end
        || row.source.ino != source.file[1]
        || source.transcript.to_str() != Some(row.source.path.as_str())
        || source
            .transcript
            .components()
            .any(|part| part.as_os_str() == "subagents")
    {
        return Ok(None);
    }
    let len = end
        .checked_sub(start)
        .filter(|len| *len <= MAX_PARTIAL_BYTES as u64)
        .ok_or("native classifier proof exceeds capture budget")?;
    let mut file = File::open(&source.transcript).map_err(|error| error.to_string())?;
    let stamp = capture_stamp(source, &file)?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    (&mut file)
        .take(len)
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    if raw.len() as u64 != len || capture_stamp(source, &file)? != stamp {
        return Err("native classifier source changed".into());
    }
    let key = format!("{member}#safety_classifier");
    let mut deriver = UnitDeriver::new(evidence.ticket.channel_id, ShadowProvider::Claude);
    let mut offset = start;
    for bytes in raw.split_inclusive(|byte| *byte == b'\n') {
        let next = offset + bytes.len() as u64;
        let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if (offset == start && line.iter().all(u8::is_ascii_whitespace)) || !bytes.ends_with(b"\n")
        {
            return Ok(None);
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            let value: serde_json::Value =
                serde_json::from_slice(line).map_err(|error| error.to_string())?;
            if value["sessionId"]
                .as_str()
                .is_some_and(|id| id != source.session_id)
                || (offset == start
                    && (next != member_end || value["uuid"].as_str() != Some(member)))
            {
                return Ok(None);
            }
            let record = CapturedRecord {
                start: offset,
                end: next,
                line: line.to_vec(),
            };
            let piece = deriver.derive(&record).into_iter().any(|derived| {
                matches!(derived, Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body && piece.unit_key.native_key == key)
            });
            let known =
                value["type"] == "system" && value["subtype"] == "model_refusal_no_fallback";
            if refusal == Some([offset, next])
                || (refusal.is_none() && offset >= member_end && known && piece)
            {
                return Ok((known && piece).then_some(key));
            }
        }
        offset = next;
    }
    Ok(None)
}

fn terminal_outcome(disposition: Disposition) -> TerminalOutcome {
    match disposition {
        Disposition::Executed => TerminalOutcome::Completed,
        Disposition::Withdrawn | Disposition::Cancelled => TerminalOutcome::Cancelled,
        Disposition::Transferred | Disposition::OperatorReleased => TerminalOutcome::Failed,
        Disposition::Abstained => TerminalOutcome::Empty,
    }
}

pub struct NativeEffectPorts<'a> {
    shared: &'a Arc<SharedData>,
}

impl<'a> NativeEffectPorts<'a> {
    pub fn new(shared: &'a Arc<SharedData>) -> Self {
        Self { shared }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn dispatch(
        &self,
        store: &mut ChannelStore,
        id: &AttemptId,
    ) -> Result<Option<EffectStep>, String> {
        let root = crate::services::discord::runtime_store::agentdesk_root()
            .and_then(|root| root.canonicalize().ok());
        if root.as_deref() != Some(store.runtime_base()) {
            return Err("native effect runtime root changed".into());
        }
        let Some(claim) = store
            .claim_effect(id)
            .await
            .map_err(|error| format!("{error:?}"))?
        else {
            return Ok(None);
        };
        let step = claim.step();
        let confirmation = self.run(store.runtime_base(), &claim, None).await?;
        let wake = (step == EffectStep::QueueEligible).then(|| {
            (
                claim.channel(),
                claim.episode().map(|episode| episode.user_message_id),
            )
        });
        store
            .ack_effect(claim, confirmation)
            .await
            .map_err(|error| format!("{error:?}"))?;
        if let Some((channel, message)) = wake
            && store.settlement().queue_eligible(id)
        {
            self.wake(channel, message).await;
        }
        Ok(Some(step))
    }

    pub async fn drive(&self, channel: &ChannelOwner, id: &AttemptId) -> Result<bool, String> {
        let _driver = channel.drive.lock().await;
        loop {
            let (claim, base, original, channel_id) = {
                let mut owner = channel.lock().await;
                let Some(input) = owner.settlement().attempt(id) else {
                    return Ok(false);
                };
                let attr = input
                    .attribution
                    .as_ref()
                    .ok_or("native effect original missing")?;
                let original = (
                    attr.key.clone(),
                    std::iter::once(attr.key.identity.clone())
                        .chain(attr.followers.iter().cloned())
                        .collect(),
                );
                let channel_id = owner.settlement().channel();
                if !owner
                    .settlement()
                    .pending_effects()
                    .any(|(attempt, _)| attempt == id)
                {
                    use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
                    let retired = matches!(input.phase, AttemptPhase::Retired { .. });
                    let ready = matches!(input.phase, AttemptPhase::CleanupDone { .. });
                    let message = attr
                        .owning_episode
                        .as_ref()
                        .map(|episode| episode.user_message_id);
                    drop(owner);
                    if ready {
                        self.settle_original(channel_id, original, true).await?;
                        let mut owner = channel.lock().await;
                        let wake = owner.settlement().queue_eligible(id);
                        owner
                            .retire_effect(id)
                            .await
                            .map_err(|e| format!("{e:?}"))?;
                        drop(owner);
                        if wake {
                            self.wake(channel_id, message).await;
                        }
                    }
                    return Ok(retired || ready);
                }
                if !owner.settlement().effect_ready(id) {
                    return Ok(false);
                }
                let claim = owner
                    .claim_effect(id)
                    .await
                    .map_err(|error| format!("{error:?}"))?
                    .ok_or("committed native effect claim missing")?;
                (
                    claim,
                    owner.runtime_base().to_path_buf(),
                    original,
                    channel_id,
                )
            };
            let result = self.run(&base, &claim, Some(channel)).await?;
            if matches!(
                claim.step(),
                EffectStep::ObserveAck | EffectStep::ReleaseLease
            ) {
                self.settle_original(channel_id, original, false).await?;
            }
            if claim.step() == EffectStep::ReleaseLease
                && let EffectReason::OperatorReleased {
                    hold_bound_notice: Some(id),
                } = &claim.capture().reason
            {
                let (token, id) = (self.shared.token_hash.clone(), *id);
                tokio::task::spawn_blocking(move || {
                    crate::services::discord::queue_io::retained_notice::confirm_native_hold_bound(
                        &token, id,
                    )
                })
                .await
                .map_err(|error| error.to_string())??;
            }
            channel
                .lock()
                .await
                .ack_effect(claim, result)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
    }

    async fn settle_original(
        &self,
        channel: u64,
        original: OriginalGroup,
        acknowledged: bool,
    ) -> Result<(), String> {
        let channel = ChannelId::new(channel);
        let mailbox = self.shared.mailbox(channel);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            self.shared,
            &ProviderKind::Claude,
            channel,
        );
        mailbox.v2_ensure_channel(&persistence, channel).await?;
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("native original queue not adopted")?;
                let (attempt, followers) = original;
                if acknowledged {
                    owner.ack_native_terminal(&attempt, &followers)
                } else {
                    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    owner.settle_native(&attempt, &followers, now)
                }
            })
            .await
    }

    async fn wake(&self, channel: u64, message: Option<u64>) {
        use crate::services::discord::turn_completion_events::publish_queue_eligible_completion_event;
        let channel = ChannelId::new(channel);
        if let Some(mailbox) = self.shared.mailbox_peek(channel)
            && mailbox.try_snapshot().await.is_ok_and(|current| {
                current.cancel_token.is_none() && current.pending_user_dispatch.is_none()
            })
        {
            publish_queue_eligible_completion_event(self.shared, channel, message);
        }
    }

    async fn run(
        &self,
        base: &std::path::Path,
        claim: &EffectClaim,
        owner: Option<&ChannelOwner>,
    ) -> Result<EffectConfirmation, String> {
        use EffectConfirmation as Confirm;
        use EffectStep as Step;
        match claim.step() {
            Step::QueueEligible | Step::ObserveAck => return Ok(Confirm::Done),
            Step::WithdrawalNotice => {
                self.withdrawal(claim).await?;
                return Ok(Confirm::Done);
            }
            Step::CloseRefusal => {
                self.close_refusal(claim).await?;
                return Ok(Confirm::Done);
            }
            Step::TerminalReceipt | Step::Projection | Step::ReleaseLease => {}
        }
        let row = claim_row(claim)?;
        let projection = || {
            let exact = serde_json::to_vec(&(
                claim.attempt(),
                claim.execution_nonce(),
                &row.updated_at,
                row.save_generation,
            ))
            .map_err(|error| error.to_string())?;
            Ok::<_, String>((base.to_path_buf(), blake3::hash(&exact)))
        };
        match claim.step() {
            Step::TerminalReceipt => {
                let transcript = if claim.outcome().disposition == Disposition::Executed {
                    Some(claim_proof(claim)?)
                } else {
                    None
                };
                let pool = self
                    .shared
                    .pg_pool
                    .as_ref()
                    .ok_or("native receipt storage unavailable")?;
                receipt_settle::commit_native_receipt(
                    pool,
                    &row,
                    &claim.capture().origins,
                    claim.capture().confirmed_at,
                    terminal_outcome(claim.outcome().disposition),
                )
                .instrument(crate::logging::pg_census::path("native_completion.receipt"))
                .await?;
                if let Some(proof) = transcript {
                    let transcript = proof
                        .transcript
                        .ok_or("uncaptured native completion transcript")?;
                    transcript
                        .persist_exact(
                            self.shared,
                            &row,
                            owner.map(|value| (value, claim.attempt())),
                            proof
                                .transcript_version
                                .as_ref()
                                .ok_or("native transcript revision not captured")?,
                            &proof
                                .evidence
                                .ticket
                                .source
                                .as_ref()
                                .ok_or("native transcript source not captured")?
                                .session_id,
                        )
                        .await?;
                }
                Ok(Confirm::Done)
            }
            Step::Projection => {
                let (base, effect) = projection()?;
                tokio::task::spawn_blocking(move || projection::stage(&base, &row, effect))
                    .await
                    .map_err(|error| error.to_string())?
            }
            Step::ReleaseLease => {
                let (base, effect) = projection()?;
                let row = tokio::task::spawn_blocking(move || {
                    projection::discard(&base, &row, effect)?;
                    Ok::<_, String>(row)
                })
                .await
                .map_err(|error| error.to_string())??;
                let confirmation = self.release(claim, &row).await?;
                if claim.outcome().disposition == Disposition::OperatorReleased
                    && let Some(pool) = &self.shared.pg_pool
                    && let Some(session) =
                        row.session_key.as_deref().map(str::to_owned).or_else(|| {
                            row.tmux_session_name.as_deref().map(|session| {
                                crate::services::discord::adk_session::build_namespaced_session_key(
                                    &self.shared.token_hash,
                                    &crate::services::provider::ProviderKind::Claude,
                                    session,
                                )
                            })
                        })
                {
                    let episode = claim.episode().ok_or("native release without a primary")?;
                    crate::db::dispatched_sessions::idle_released_turn_pg(
                        pool,
                        &session,
                        "claude",
                        &episode.turn_nonce,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                }
                Ok(confirmation)
            }
            _ => Err("unsupported native effect".into()),
        }
    }

    async fn withdrawal(&self, claim: &EffectClaim) -> Result<(), String> {
        use crate::services::message_outbox::{
            OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
        };
        let proof = claim_proof(claim)?;
        if withdrawal_notice_expired(claim.ticket().input, chrono::Utc::now().timestamp_millis()) {
            return Ok(());
        }
        let pool = self
            .shared
            .pg_pool
            .as_ref()
            .ok_or("native withdrawal outbox unavailable")?;
        let target = format!("channel:{}", claim.channel());
        let exact = serde_json::to_vec(&(&proof.evidence.namespace, &proof.evidence.ticket))
            .map_err(|error| error.to_string())?;
        let key = format!("native-withdrawal:{}", blake3::hash(&exact));
        enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            pool,
            OutboxMessage {
                target: &target,
                content: "입력이 실행 전에 철회되었습니다.",
                bot: "claude",
                source: "retained_input_notice",
                reason_code: None,
                session_key: Some(&key),
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    async fn close_refusal(&self, claim: &EffectClaim) -> Result<(), String> {
        let EffectReason::ClassifierRefused { notice_key } = &claim.capture().reason else {
            return Err("native classifier result not verified".into());
        };
        let proof = claim_proof(claim)?;
        let member = proof
            .evidence
            .membership_row
            .as_deref()
            .ok_or("native classifier membership missing")?;
        if notice_key.strip_suffix("#safety_classifier") != Some(member)
            || claim.outcome().disposition != Disposition::Cancelled
        {
            return Err("native classifier result changed".into());
        }
        let Some(view) = proof.classifier_view else {
            return Ok(());
        };
        if proof.evidence.ticket.key["identity"]["primary"].as_u64() != Some(claim.ticket().input) {
            return Err("native classifier original changed".into());
        }
        let queued = proof.evidence.ticket.key["identity"]["queued_generation"]
            .as_u64()
            .ok_or("native classifier queue generation missing")?;
        let pending = claim.episode().map_or(queued, |episode| episode.generation);
        let target = TurnViewTarget::intake_user_message(
            ChannelId::new(claim.channel()),
            MessageId::new(claim.ticket().input),
        );
        self.shared
            .turn_view_reconciler
            .close_classifier_view(self.shared, target, (pending, queued), view)
            .await
    }

    async fn release(
        &self,
        claim: &EffectClaim,
        row: &InflightTurnState,
    ) -> Result<EffectConfirmation, String> {
        let episode = claim.episode().ok_or("native release without a primary")?;
        use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
        let channel = ChannelId::new(claim.channel());
        let previous = row.born_generation < self.shared.restart.current_generation;
        let current = match self.shared.mailbox_peek(channel) {
            Some(mailbox) => mailbox
                .try_snapshot()
                .await
                .map_err(|error| format!("native lease mailbox unavailable: {error:?}"))?,
            None => Default::default(),
        };
        let idle = current.active_turn_nonce.is_none() && current.active_user_message_id.is_none();
        let active = match current.cancel_token {
            None if idle && claim.superseded() => return Ok(LeaseSuperseded),
            None if idle
                && (previous
                    || self.shared.mailboxes.confirms_release(
                        channel,
                        MessageId::new(episode.user_message_id),
                        &episode.turn_nonce,
                    )) =>
            {
                return Ok(LeaseReleased);
            }
            Some(active)
                if current.active_user_message_id.is_some()
                    && current.active_turn_nonce.is_some()
                    && current.active_turn_nonce.as_deref() == active.turn_nonce() =>
            {
                active
            }
            _ => return Err("native lease release unconfirmed".into()),
        };
        if active.turn_nonce() != Some(episode.turn_nonce.as_str()) {
            return Ok(LeaseSuperseded);
        }
        if current.active_user_message_id.map(|id| id.get()) != Some(episode.user_message_id) {
            return Err("native lease authority changed".into());
        }
        let provider = row.provider_kind().ok_or("native lease provider missing")?;
        let mailbox = self.shared.mailbox(channel);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            self.shared,
            &provider,
            channel,
        );
        let result = mailbox
            .finish_native_primary(
                claim.clone(),
                active,
                std::time::Instant::now(),
                persistence,
            )
            .await
            .ok_or("native lease release claim missing episode")?;
        crate::services::discord::queue_exit::apply_queue_exit_feedback(
            self.shared,
            channel,
            &result.queue_exit_events,
        )
        .await;
        if result.removed_token.is_some() {
            mailbox.recovery_done().mark_done();
        }
        let removed = result
            .removed_token
            .ok_or("native lease release rejected")?;
        if claim.outcome().disposition != Disposition::OperatorReleased {
            removed.mark_completion_cleanup();
        }
        crate::services::discord::saturating_decrement_global_active(self.shared);
        if result.persistence_error.is_some() {
            return Err("native lease release persistence unconfirmed".into());
        }
        Ok(LeaseReleased)
    }
}

fn claim_proof(claim: &EffectClaim) -> Result<CapturedProof, String> {
    let proof = claim
        .capture()
        .proof
        .as_ref()
        .ok_or("native effect source proof missing")?;
    let proof: CapturedProof =
        serde_json::from_value(proof.clone()).map_err(|error| error.to_string())?;
    let ticket = &proof.evidence.ticket;
    if proof.evidence.namespace != claim.attempt().namespace
        || ticket.channel_id != claim.channel()
        || ticket.owning_episode.as_ref() != claim.episode()
        || ticket.key["attempt"]["nonce"].as_str() != Some(claim.attempt().key.as_str())
        || ticket
            .source
            .as_ref()
            .and_then(|source| source.target["execution_nonce"].as_str())
            != Some(claim.execution_nonce())
        || claim.outcome().range != Some([proof.evidence.range.0, proof.evidence.range.1])
    {
        return Err("native effect source proof changed".into());
    }
    Ok(proof)
}

fn claim_row(claim: &EffectClaim) -> Result<InflightTurnState, String> {
    let row = claim
        .capture()
        .row
        .as_ref()
        .ok_or("native primary row missing")?;
    let row: InflightTurnState =
        serde_json::from_value(row.clone()).map_err(|error| error.to_string())?;
    let episode = claim.episode().ok_or("native primary episode missing")?;
    if claim.channel() != row.channel_id
        || episode.user_message_id != row.user_msg_id
        || episode.generation != row.born_generation
        || row.turn_nonce.as_deref() != Some(episode.turn_nonce.as_str())
        || row.hosted_execution_nonce.as_deref() != Some(claim.execution_nonce())
    {
        return Err("native primary row changed".into());
    }
    Ok(row)
}
