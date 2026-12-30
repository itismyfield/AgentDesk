use super::*;
use crate::services::codex_tui::execution_end::identity;
use crate::services::tui_o::shadow::capture::VerifiedPrefix;
use crate::services::tui_o::store::codex_end::{CodexEnd, ContextSnapshot, EndBasis};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, execution_context, stable_host_identity,
};
use crate::services::{session_host, tui_o::store::ChannelStore};

pub(super) struct DurableEnds {
    stamp: Fingerprint,
    records: Vec<CodexEnd>,
    checked: CheckedSources,
}

type CheckedSources = HashMap<SourceId, (VerifiedPrefix, Option<String>)>;

struct Edge {
    old_key: String,
    old: SourceId,
    successor: SourceId,
    hop_seq: u64,
    seal_seq: u64,
}

impl BindingEvent {
    pub(super) fn hosted_codex_relaunch_from(&self, old: &Self) -> bool {
        if self.provider != ShadowProvider::Codex
            || self.provider != old.provider
            || old.channel_id != self.channel_id
            || old.tmux_session != self.tmux_session
            || old.execution_nonce == self.execution_nonce
        {
            return false;
        }
        let (Ok(prior), Ok(fresh)) = (
            execution_context("codex", &old.execution_nonce),
            execution_context("codex", &self.execution_nonce),
        ) else {
            return false;
        };
        let owner = session_host::current_tmux_owner_marker();
        fresh.launch_mode == "fresh"
            && fresh.resume_start.is_none()
            && fresh.expected_native_session_id.is_none()
            && matches!(prior.launch_mode.as_str(), "fresh" | "resume")
            && prior.source_policy == fresh.source_policy
            && prior.host.is_some()
            && prior.host == stable_host_identity()
            && [&prior, &fresh].into_iter().all(|ctx| {
                ctx.codex_hosted_source()
                    && ctx.channel_id == Some(old.channel_id)
                    && ctx.tmux_session == old.tmux_session
                    && ctx.host == prior.host
                    && ctx.owner_runtime_root == owner
            })
    }
}

impl<B: BindingEvents> Sources<B> {
    pub(super) async fn settle_codex_ends<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        if self.provider != ShadowProvider::Codex {
            return Ok(());
        }
        self.codex_end_due = self
            .rotation
            .successors
            .values()
            .any(|next| next.proof.is_none());
        if !self.codex_end_due {
            self.codex_ends = None;
            return Ok(());
        }
        let Some(path) = writer.store().codex_end_path() else {
            return Ok(());
        };
        let Some(stamp) = Fingerprint::path_stamp(&path) else {
            self.codex_ends = None;
            return Ok(());
        };
        let Some(stamp) = stamp else {
            self.codex_ends = None;
            self.codex_end_due = false;
            return Ok(());
        };
        let binding = *self.notice.borrow();
        let mut ends = match self.codex_ends.take().filter(|ends| ends.stamp == stamp) {
            Some(ends) => ends,
            None => {
                let records = match writer.store().durable_codex_ends().await {
                    Ok(records) => records,
                    Err(reason) => {
                        tracing::debug!(
                            channel = self.channel,
                            reason,
                            "[tui_o] Codex end evidence pending"
                        );
                        return Ok(());
                    }
                };
                if writer.stopping()
                    || binding != *self.notice.borrow()
                    || Fingerprint::path_stamp(&path).flatten().as_ref() != Some(&stamp)
                {
                    return Ok(());
                }
                DurableEnds {
                    stamp: stamp.clone(),
                    records,
                    checked: HashMap::new(),
                }
            }
        };
        if !ends
            .records
            .iter()
            .any(|record| self.codex_edge(writer.store(), record).is_some())
        {
            self.codex_ends = Some(ends);
            self.codex_end_due = false;
            return Ok(());
        }
        let Some((_, events)) = self.read_log(writer, 0)? else {
            return Ok(());
        };
        super::super::historical_hops::validate(
            &events,
            self.checkpoint.unwrap_or(0),
            self.channel,
        )?;
        let mut proved = Vec::new();
        for record in &ends.records {
            let Some((edge, old, new)) = self.match_codex_end(writer.store(), record, &events)
            else {
                continue;
            };
            if native_source(
                &mut ends.checked,
                writer.store().cursor(&edge.old),
                old,
                record,
            )
            .await
                && native_source(
                    &mut ends.checked,
                    writer.store().cursor(&edge.successor),
                    new,
                    record,
                )
                .await
            {
                proved.push(edge);
            }
        }
        if writer.stopping()
            || binding != *self.notice.borrow()
            || Fingerprint::path_stamp(&path).flatten().as_ref() != Some(&stamp)
            || proved
                .iter()
                .any(|edge| !ends.current(&edge.old) || !ends.current(&edge.successor))
        {
            return Ok(());
        }
        self.codex_ends = Some(ends);
        self.codex_end_due = false;
        if proved.is_empty() {
            return Ok(());
        }
        let mut rotation = self.rotation.clone();
        for edge in &proved {
            if let Some(next) = rotation.successors.get_mut(&edge.old_key) {
                next.proof = Some(edge.seal_seq);
            }
        }
        writer
            .store()
            .write_rotation(&rotation)
            .map_err(halted("Codex end rotation"))?;
        self.rotation = rotation;
        for edge in &proved {
            tracing::info!(
                channel = self.channel,
                hop_seq = edge.hop_seq,
                seal_seq = edge.seal_seq,
                "[tui_o] hop proved by a sealed Codex end"
            );
        }
        self.wake_proven(
            writer,
            proved.into_iter().map(|edge| edge.old_key).collect(),
        )
    }

    fn codex_edge(&self, store: &ChannelStore, record: &CodexEnd) -> Option<Edge> {
        let seal = record.successor.as_ref()?;
        if record.channel != self.channel
            || record.provider != "codex"
            || stable_host_identity().as_deref() != Some(record.host.as_str())
            || record.owner_runtime_root != session_host::current_tmux_owner_marker()
        {
            return None;
        }
        let old = self.names.stored_name(store, &record.source)?;
        let successor = self.names.stored_name(store, &seal.source)?;
        if store.cursor(&old)?.retired
            || store.cursor(&successor).is_none_or(|cursor| cursor.retired)
            || !self.resume_selected(&old)
            || !self.resume_selected(&successor)
        {
            return None;
        }
        let old_key = source_key(&old);
        let next = self.rotation.successors.get(&old_key)?;
        let hop_seq = next.seq?;
        (next.proof.is_none()
            && next.source == successor
            && next.tmux_session.as_deref() == Some(record.tmux_session.as_str())
            && hop_seq > record.binding_seq
            && hop_seq <= seal.binding_seq
            && self
                .checkpoint
                .is_some_and(|checkpoint| seal.binding_seq <= checkpoint))
        .then_some(Edge {
            old_key,
            old,
            successor,
            hop_seq,
            seal_seq: seal.binding_seq,
        })
    }

    fn match_codex_end(
        &self,
        store: &ChannelStore,
        record: &CodexEnd,
        events: &[BindingEvent],
    ) -> Option<(Edge, BindingContext, BindingContext)> {
        let seal = record.successor.as_ref()?;
        let edge = self.codex_edge(store, record)?;
        let old_context = execution_context("codex", &record.execution_nonce).ok()?;
        let new_context = execution_context("codex", &seal.execution_nonce).ok()?;
        if ContextSnapshot::from(&old_context) != record.context
            || ContextSnapshot::from(&new_context) != seal.context
        {
            return None;
        }
        let rows: Vec<_> = events
            .iter()
            .filter(|event| {
                event.seq > record.binding_seq
                    && event.seq <= edge.seal_seq
                    && event.tmux_session == record.tmux_session
            })
            .collect();
        let first = *rows.first()?;
        if first.seq != edge.hop_seq
            || rows.iter().any(|event| {
                event.channel_id != self.channel
                    || event.provider != ShadowProvider::Codex
                    || event.execution_nonce != seal.execution_nonce
            })
        {
            return None;
        }
        let BindingRecord::Bound {
            old: Some(old),
            new,
            ..
        } = &first.record
        else {
            return None;
        };
        if *old != edge.old {
            return None;
        }
        let bound = match new {
            BindingTarget::Source(source) => {
                rows.len() == 1 && edge.hop_seq == edge.seal_seq && *source == edge.successor
            }
            BindingTarget::Pending {
                payload_session_id,
                payload_transcript_path,
            } => {
                rows.len() == 2
                    && rows[1].seq == edge.seal_seq
                    && *payload_session_id == seal.source.session_id
                    && *payload_transcript_path == seal.source.path
                    && matches!(&rows[1].record, BindingRecord::Resolved { resolves_seq, source }
                        if *resolves_seq == edge.hop_seq && *source == edge.successor)
            }
        };
        bound.then_some((edge, old_context, new_context))
    }
}

impl DurableEnds {
    fn current(&self, source: &SourceId) -> bool {
        self.checked.get(source).is_some_and(|(prefix, _)| {
            Fingerprint::path(source).ok().as_ref() == Some(prefix.stamp())
        })
    }
}

async fn native_source(
    checked: &mut CheckedSources,
    cursor: Option<&Cursor>,
    context: BindingContext,
    record: &CodexEnd,
) -> bool {
    let Some(cursor) = cursor else {
        return false;
    };
    let stored = &cursor.source;
    let through = cursor.captured_through;
    let hash = cursor.prefix_hash.clone();
    if let Some((prefix, Some(end))) = checked.get(stored)
        && *end == record.end_id
        && let Ok(stamp) = Fingerprint::path(stored)
        && prefix.matches(&stamp, through, &hash)
    {
        return context
            .provider_root
            .as_ref()
            .and_then(|path| path.canonicalize().ok())
            .as_ref()
            == Some(&record.provider_root)
            && stored.path.canonicalize().ok().as_ref() == Some(&stored.path);
    }
    let cached = checked.remove(stored).map(|(prefix, _)| (prefix, ()));
    let mut source = stored.clone();
    let root = record.provider_root.clone();
    let policy = (record.basis != EndBasis::HostedClear).then_some("shadow");
    let scan = tokio::task::spawn_blocking(move || {
        let (prefix, ()) = VerifiedPrefix::read(&source, through, &hash, cached, || ())?;
        (source.dev, source.ino) = (prefix.stamp().dev, prefix.stamp().ino);
        let valid = identity::verify_source_for(&context, &source, policy)
            .is_ok_and(|observed| observed == root);
        Some((prefix, valid))
    })
    .await;
    let Ok(Some((prefix, valid))) = scan else {
        return false;
    };
    checked.insert(
        stored.clone(),
        (prefix, valid.then(|| record.end_id.clone())),
    );
    valid
}
