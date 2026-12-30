use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};

use crate::services::session_host::{self, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, CapturedContext, HookBindingEnvelope, SpawnNonceMarker,
    observe_spawn_nonce_marker,
};
use crate::services::tui_prompt_dedupe::binding_events::{HookSignal, refreshes_source};
use crate::services::tui_prompt_dedupe::{
    AdoptSkip, adopt_claude_continuation_moved, claude_rotation_blocks_adoption,
    observe_current_claude_hook, resolve_tmux_session_name,
};

fn captured_nonce(envelope: Option<&HookBindingEnvelope>) -> Option<String> {
    match envelope.map(|e| &e.context) {
        Some(CapturedContext::Captured(context)) => Some(context.execution_nonce.clone()),
        _ => None,
    }
}

pub(super) fn released(context: &BindingContext) -> bool {
    session_host::execution_detached(&context.execution_nonce)
}

fn captured_pane_matches(tmux: &str, envelope: Option<&HookBindingEnvelope>) -> bool {
    match envelope.map(|envelope| &envelope.context) {
        Some(CapturedContext::Captured(context)) => {
            context.provider == "claude" && context.tmux_session == tmux
        }
        _ => true,
    }
}

fn observation_pane(command: &str, envelope: Option<&HookBindingEnvelope>) -> String {
    resolve_tmux_session_name("claude", command.trim())
        .or_else(|| match envelope.map(|e| &e.context) {
            Some(CapturedContext::Captured(context)) => Some(context.tmux_session.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn execution_current(tmux: &str, nonce: Option<&str>) -> Result<(), NotDurableReason> {
    let Some(nonce) = nonce else {
        return Ok(());
    };
    match observe_spawn_nonce_marker(tmux) {
        SpawnNonceMarker::Known(current) if current == nonce => Ok(()),
        SpawnNonceMarker::Unreadable => Err(NotDurableReason::ExecutionUnreadable),
        _ => Err(NotDurableReason::ExecutionChanged),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdoptionHttp {
    Durable(DurableKind),
    Skipped(AdoptSkip),
    NotDurable(NotDurableReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurableKind {
    Pending,
    Adopted,
    AlreadyRecorded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotDurableReason {
    Append,
    QueuedBehind,
    ExecutionChanged,
    ExecutionUnreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueStep {
    Pop,
    Hold,
    Yield,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettleOutcome {
    pub(crate) http: AdoptionHttp,
    pub(crate) queue: QueueStep,
}

#[derive(Clone)]
struct DeferredAdoption {
    command_session_id: String,
    payload_session_id: String,
    hook: HookSignal,
    execution_nonce: Option<String>,
    pending_record: Option<(u64, u64)>,
    recorded: bool,
    pending: bool,
}

static DEFERRED: LazyLock<Mutex<HashMap<String, VecDeque<DeferredAdoption>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn deferred() -> std::sync::MutexGuard<'static, HashMap<String, VecDeque<DeferredAdoption>>> {
    DEFERRED.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn queue_behind(tmux_session_name: &str, request: &DeferredAdoption) {
    let mut queues = deferred();
    let queue = queues.entry(tmux_session_name.to_owned()).or_default();
    if let Some(key) = request.pending_record
        && let Some(queued) = queue.iter_mut().find(|q| {
            q.pending_record == Some(key)
                && (q.execution_nonce.is_none() || q.execution_nonce == request.execution_nonce)
        })
    {
        if queued.execution_nonce.is_none() {
            queued.execution_nonce = request.execution_nonce.clone();
        }
        queued.recorded |= request.recorded;
        queued.pending |= request.pending;
        return;
    }
    let session = &request.payload_session_id;
    match queue.iter_mut().find(|q| {
        &q.payload_session_id == session
            && q.execution_nonce == request.execution_nonce
            && (q.pending_record.is_none()
                || request.pending_record.is_none()
                || q.pending_record == request.pending_record)
    }) {
        Some(queued) if queued.hook.event != "session_start" => {
            if request.hook.event == "session_start" {
                queued.hook = request.hook.clone();
            }
        }
        Some(_) => {}
        None => queue.push_back(request.clone()),
    }
}

fn front(tmux_session_name: &str) -> Option<DeferredAdoption> {
    deferred().get(tmux_session_name)?.front().cloned()
}

fn mark_front_recorded(tmux_session_name: &str, pending: bool, record: Option<(u64, u64)>) {
    if let Some(front) = deferred()
        .get_mut(tmux_session_name)
        .and_then(VecDeque::front_mut)
    {
        front.recorded = true;
        front.pending = pending;
        if record.is_some() {
            front.pending_record = record;
        }
    }
}

fn queued_count(tmux_session_name: &str) -> usize {
    deferred().get(tmux_session_name).map_or(0, VecDeque::len)
}

fn pop_front(tmux_session_name: &str) {
    let mut queues = deferred();
    if let Some(queue) = queues.get_mut(tmux_session_name) {
        queue.pop_front();
        if queue.is_empty() {
            queues.remove(tmux_session_name);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn adopt_from_hook(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
) -> AdoptionHttp {
    adopt_from_enveloped_hook(command_session_id, payload_session_id, hook, None)
}

pub(crate) fn adopt_from_enveloped_hook(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
) -> AdoptionHttp {
    let request = DeferredAdoption {
        command_session_id: command_session_id.to_owned(),
        payload_session_id: payload_session_id.to_owned(),
        hook: hook.clone(),
        execution_nonce: captured_nonce(envelope),
        pending_record: None,
        recorded: false,
        pending: false,
    };
    let tmux = observation_pane(command_session_id, envelope);
    with_tmux_source_authority(&tmux, |_| {
        if !captured_pane_matches(&tmux, envelope) {
            return AdoptionHttp::NotDurable(NotDurableReason::ExecutionChanged);
        }
        if let Err(reason) = execution_current(&tmux, request.execution_nonce.as_deref()) {
            return AdoptionHttp::NotDurable(reason);
        }
        while front(&tmux).is_some_and(|entry| {
            execution_current(&tmux, entry.execution_nonce.as_deref())
                == Err(NotDurableReason::ExecutionChanged)
        }) {
            pop_front(&tmux);
        }
        if !claude_rotation_blocks_adoption(&tmux)
            && front(&tmux).is_some_and(|f| f.pending && f.payload_session_id != payload_session_id)
        {
            let http = settle(&tmux, &request, false).http;
            if matches!(http, AdoptionHttp::Durable(_)) {
                pop_front(&tmux);
            }
            return http;
        }
        let Some((own_recorded, own_is_front)) = own_entry(&tmux, &request) else {
            if !deferred().contains_key(&tmux) {
                return settle(&tmux, &request, false).http;
            }
            queue_behind(&tmux, &request);
            return AdoptionHttp::NotDurable(NotDurableReason::QueuedBehind);
        };
        queue_behind(&tmux, &request);
        let settles_now = own_is_front && !claude_rotation_blocks_adoption(&tmux);
        match own_recorded {
            true => {
                let settled = front(&tmux).filter(|_| settles_now);
                match settled.map(|own| settle(&tmux, &own, true).http) {
                    Some(http @ (AdoptionHttp::NotDurable(_) | AdoptionHttp::Skipped(_))) => http,
                    _ => AdoptionHttp::Durable(DurableKind::AlreadyRecorded),
                }
            }
            false if settles_now => front(&tmux).map_or(
                AdoptionHttp::NotDurable(NotDurableReason::QueuedBehind),
                |own| settle(&tmux, &own, true).http,
            ),
            false => AdoptionHttp::NotDurable(NotDurableReason::QueuedBehind),
        }
    })
}

pub(crate) fn observe_launch_hook(
    session_id: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
    reclaim: bool,
) -> Result<Option<AdoptSkip>, NotDurableReason> {
    let tmux = observation_pane(session_id, envelope);
    with_tmux_source_authority(&tmux, |authority| {
        if !captured_pane_matches(&tmux, envelope) {
            return Err(NotDurableReason::ExecutionChanged);
        }
        let nonce = captured_nonce(envelope);
        execution_current(&tmux, nonce.as_deref())?;
        if nonce
            .as_deref()
            .is_some_and(session_host::execution_closing)
        {
            return Err(NotDurableReason::ExecutionChanged);
        }
        let refresh = nonce.is_some() && refreshes_source(&hook.event);
        let mut skip = None;
        let reclaimed = observe_current_claude_hook(
            authority, session_id, hook, refresh, &mut skip,
        )
        .map_err(|error| {
            tracing::warn!(tmux, %error, "Claude launch source verification not persisted");
            NotDurableReason::Append
        })?;
        if reclaim
            && reclaimed
            && front(&tmux).is_some_and(|f| f.pending && f.payload_session_id != session_id)
        {
            pop_front(&tmux);
        }
        let managed = matches!(envelope.map(|e| &e.context),
            Some(CapturedContext::Captured(ctx)) if ctx.channel_id.is_some());
        Ok(skip.filter(|_| refresh && managed))
    })
}

fn own_entry(tmux: &str, request: &DeferredAdoption) -> Option<(bool, bool)> {
    let queues = deferred();
    let queue = queues.get(tmux)?;
    let at = queue.iter().position(|q| {
        q.payload_session_id == request.payload_session_id
            && q.execution_nonce == request.execution_nonce
    })?;
    Some((queue[at].recorded, at == 0))
}

fn settle(tmux: &str, request: &DeferredAdoption, queued: bool) -> SettleOutcome {
    if let Err(reason) = execution_current(tmux, request.execution_nonce.as_deref()) {
        let changed = reason == NotDurableReason::ExecutionChanged;
        if queued && changed {
            pop_front(tmux);
        }
        return SettleOutcome {
            http: AdoptionHttp::NotDurable(reason),
            queue: if changed {
                QueueStep::Pop
            } else {
                QueueStep::Hold
            },
        };
    }
    let provider = "claude";
    let command_session_id = request.command_session_id.as_str();
    let payload_session_id = request.payload_session_id.as_str();
    if queued
        && resolve_tmux_session_name(provider, command_session_id.trim()).as_deref() != Some(tmux)
    {
        pop_front(tmux);
        let http = AdoptionHttp::Skipped(AdoptSkip::UnmappedCommandSession);
        return SettleOutcome {
            http,
            queue: QueueStep::Pop,
        };
    }
    let refresh = request.execution_nonce.is_some() && refreshes_source(&request.hook.event);
    match adopt_claude_continuation_moved(
        command_session_id,
        payload_session_id,
        &request.hook,
        refresh,
    ) {
        Ok(((adopted, skip), left)) => {
            let pending = adopted.is_none() && skip.is_none();
            let pending_record = pending
                .then(|| crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(tmux))
                .flatten()
                .and_then(|channel| {
                    crate::services::tui_prompt_dedupe::binding_events::pending_seq(
                        channel,
                        tmux,
                        payload_session_id,
                    )
                    .map(|seq| (channel, seq))
                });
            let no_channel = skip == Some(AdoptSkip::ChannelNotRestored);
            let transient = matches!(
                skip,
                Some(
                    AdoptSkip::HistoryUnreadable
                        | AdoptSkip::SourceUnreadable
                        | AdoptSkip::HostNotAdmitted
                )
            );
            let yields = pending && queued && queued_count(tmux) > 1;
            let held = if pending {
                !yields
            } else {
                no_channel
                    || transient
                    || (adopted.is_some() && claude_rotation_blocks_adoption(tmux))
            };
            let queue = match (held, yields) {
                (true, _) => QueueStep::Hold,
                (false, true) => QueueStep::Yield,
                (false, false) => QueueStep::Pop,
            };
            if queued && held && !no_channel && !transient {
                mark_front_recorded(tmux, pending, pending_record);
            } else if queued && !held {
                if !yields {
                    pop_front(tmux);
                }
            } else if pending {
                let (recorded, pending) = (true, true);
                let request = request.clone();
                queue_behind(
                    tmux,
                    &DeferredAdoption {
                        recorded,
                        pending,
                        pending_record,
                        ..request
                    },
                );
            }
            let http = match skip {
                Some(skip) => AdoptionHttp::Skipped(skip),
                None if adopted.is_some() => AdoptionHttp::Durable(DurableKind::Adopted),
                None => AdoptionHttp::Durable(DurableKind::Pending),
            };
            let Some((tmux_session_name, transcript_path)) = adopted else {
                tracing::debug!(
                    provider,
                    command_session_id,
                    payload_session_id,
                    ?skip,
                    "Claude hook payload session differs from command identity; no runtime binding was adopted"
                );
                return SettleOutcome { http, queue };
            };
            let advanced = left.map_or(Ok(()), |from| {
                let advance = crate::services::tmux_common::advance_claude_session_auth;
                advance(&tmux_session_name, &from, payload_session_id)
            });
            let persisted = advanced.and_then(|()| {
                crate::services::claude_tui::session::persist_claude_continuation_session(
                    &tmux_session_name,
                    payload_session_id,
                )
            });
            match persisted {
                Ok(true) => tracing::warn!(
                    provider,
                    command_session_id,
                    payload_session_id,
                    tmux_session_name,
                    transcript_path,
                    persistent_artifacts_changed = true,
                    "rebound Claude TUI runtime binding to the continuation session reported by \
                     the hook payload; rotation queued for delivery-path propagation (#5188)"
                ),
                Ok(false) => tracing::debug!(
                    provider,
                    command_session_id,
                    payload_session_id,
                    tmux_session_name,
                    transcript_path,
                    persistent_artifacts_changed = false,
                    "Claude TUI runtime binding already follows the continuation session"
                ),
                Err(error) => tracing::error!(
                    provider,
                    command_session_id,
                    payload_session_id,
                    tmux_session_name,
                    error,
                    "adopted Claude continuation in memory but failed to persist cutover artifacts"
                ),
            }
            SettleOutcome { http, queue }
        }
        Err(failure) => {
            if !queued {
                queue_behind(&failure.tmux_session, request);
            }
            tracing::error!(
                provider,
                tmux_session_name = failure.tmux_session,
                payload_session_id,
                error = %failure.error,
                "Claude continuation adoption deferred until its binding event can be persisted"
            );
            SettleOutcome {
                http: AdoptionHttp::NotDurable(NotDurableReason::Append),
                queue: QueueStep::Hold,
            }
        }
    }
}

pub fn retry_deferred_claude_adoptions() {
    let panes: Vec<String> = deferred().keys().cloned().collect();
    for tmux in panes {
        with_tmux_source_authority(&tmux, |_| {
            while !claude_rotation_blocks_adoption(&tmux)
                && let Some(request) = front(&tmux)
            {
                match settle(&tmux, &request, true).queue {
                    QueueStep::Pop => {}
                    QueueStep::Hold => break,
                    QueueStep::Yield if !replaced_by_next(&tmux) => break,
                    QueueStep::Yield => {}
                }
            }
        });
    }
}

fn replaced_by_next(tmux: &str) -> bool {
    let Some(yielded) = take_front(tmux) else {
        return false;
    };
    let Some(next) = front(tmux) else {
        restore_front(tmux, yielded);
        return false;
    };
    let settled = settle(tmux, &next, true);
    if matches!(settled.http, AdoptionHttp::Durable(_)) {
        return true;
    }
    restore_front(tmux, yielded);
    settled.queue == QueueStep::Pop
}

fn take_front(tmux_session_name: &str) -> Option<DeferredAdoption> {
    deferred().get_mut(tmux_session_name)?.pop_front()
}

fn restore_front(tmux_session_name: &str, entry: DeferredAdoption) {
    let mut queues = deferred();
    queues
        .entry(tmux_session_name.to_owned())
        .or_default()
        .push_front(entry);
}

#[cfg(any(test, feature = "test-support"))]
pub fn deferred_adoption_count() -> usize {
    deferred().values().map(VecDeque::len).sum()
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_deferred_adoptions_for_tests() {
    deferred().clear();
}
