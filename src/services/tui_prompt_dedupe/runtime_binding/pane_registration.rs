use super::*;
use crate::services::session_host::{
    TmuxSourceAuthority, current_tmux_owner_marker, with_tmux_source_authority,
};
use crate::services::tui_prompt_dedupe::binding_context::{
    self, CapturedContext, HookBindingEnvelope, SpawnNonceMarker,
};
use std::collections::HashSet;

mod codex_launch_cause;

/// Purges expired entries and drops the restore scope of a binding that just expired.
pub(super) fn purge_expired_under_authority(
    state: &mut TuiPromptDedupeState,
    authority: &TmuxSourceAuthority<'_>,
) {
    let had_runtime = state.runtime_by_tmux.contains_key(authority.session());
    state.purge_expired();
    state.purge_expired_runtime_binding_under_authority(authority);
    if had_runtime && !state.runtime_by_tmux.contains_key(authority.session()) {
        forget_restore_scope(state, authority.session());
    }
}

pub(super) fn forget_restore_scope(state: &mut TuiPromptDedupeState, tmux: &str) {
    #[cfg(unix)]
    state.codex_restore_by_tmux.remove(tmux);
    #[cfg(not(unix))]
    let _ = (state, tmux);
}

type Pane = (String, Option<String>);
#[derive(Default)]
struct UnreadyPane {
    launch: String,
    preferred: Option<String>,
    aliases: HashSet<String>,
}
static FAILED_PANES: LazyLock<Mutex<HashMap<Pane, UnreadyPane>>> = LazyLock::new(Default::default);
#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static BLOCK_ALIAS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static BEFORE_JUDGED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }
#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static BEFORE_COMPLETE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }

// The rehydrate pass registers through `register_judged_claude_pane`; these unjudged forms are for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn register_claude_pane(tmux: &str, channel: u64, binding: TuiRuntimeBinding) {
    register_claude_pane_with(tmux, channel, binding, Record::Stat);
}

/// A launch registration without a judged binding, for tests that drive it directly.
#[cfg(any(test, feature = "test-support"))]
pub fn register_launched_claude_pane(
    tmux: &str,
    channel: u64,
    binding: TuiRuntimeBinding,
    context_path: Option<&std::path::Path>,
) -> bool {
    register_claude_pane_with_cause(tmux, channel, binding, Record::Stat, context_path)
        .is_some_and(Persisted::published)
}

/// A rehydrate pass's registration of `binding`, decided from the pane's binding `judged`. It is
/// given up when a hook moved the binding since, so a stale source never replaces a newer one.
pub fn register_judged_claude_pane(
    tmux: &str,
    channel: u64,
    binding: TuiRuntimeBinding,
    context_path: Option<&std::path::Path>,
    judged: Option<&TuiRuntimeBinding>,
) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(seam) = BEFORE_JUDGED.with_borrow_mut(Option::take) {
        seam();
    }
    // Offsets move under a live relay; only the source a pass judged from is compared.
    let source =
        |b: &TuiRuntimeBinding| (b.runtime_kind, b.session_id.clone(), b.output_path.clone());
    let unmoved = |authority: &TmuxSourceAuthority<'_>| {
        runtime_binding_for_tmux_session_under_source_authority(authority)
            .as_ref()
            .map(source)
            == judged.map(source)
    };
    register_claude_pane_judged(tmux, channel, binding, Record::Stat, context_path, unmoved)
        .is_some_and(Persisted::published)
}

/// A new launch may replace the mirror of a prior execution. The mirror and the
/// binding log are checked together under source authority before publishing.
pub fn register_owned_claude_launch(
    tmux: &str,
    channel: u64,
    nonce: &str,
    binding: TuiRuntimeBinding,
    context_path: &std::path::Path,
) -> Result<bool, String> {
    use binding_events::BindingTarget;

    with_tmux_source_authority(tmux, |authority| {
        if launch_cause(authority, channel, &binding, Some(context_path))
            != Some(CauseSource::Launch)
            || binding_context::observe_spawn_nonce_marker(tmux)
                != SpawnNonceMarker::Known(nonce.to_owned())
        {
            return Err("launch identity changed".into());
        }
        if let Some(existing) = runtime_binding_for_tmux_session_under_source_authority(authority) {
            let events = binding_events::binding_events_since(channel, 0)
                .map_err(|error| error.to_string())?;
            let prior = events
                .iter()
                .rev()
                .filter(|event| event.tmux_session == tmux && event.provider == "claude")
                .find_map(|event| {
                    let path = match &event.new {
                        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
                            source.path.to_str()
                        }
                        BindingTarget::Pending {
                            payload_transcript_path,
                            ..
                        } => payload_transcript_path.as_deref(),
                        BindingTarget::Rejected { .. } => return None,
                    };
                    Some((event.execution_nonce.as_deref(), path))
                });
            if prior.is_some_and(|(execution, _)| execution == Some(nonce)) {
                return Ok(false);
            }
            if existing.runtime_kind != RuntimeHandoffKind::ClaudeTui
                || !prior.is_some_and(|(execution, path)| {
                    execution.is_some() && path == Some(existing.output_path.as_str())
                })
            {
                return Err("runtime binding provenance unavailable".into());
            }
        }
        let key = pane_key(tmux);
        begin_pane_registration(&key, &binding);
        let published = register_rehydrated_under_source_authority(
            authority,
            "claude",
            channel,
            binding,
            Record::Stat,
            CauseSource::Launch,
        )
        .is_some_and(Persisted::published);
        finish_under_authority(&key, published);
        if published {
            Ok(true)
        } else {
            Err("launch binding publication refused".into())
        }
    })
}

pub fn register_rehydrated_tmux_runtime_binding_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    provider: &str,
    channel_id: u64,
    binding: TuiRuntimeBinding,
) -> bool {
    let cause = if binding.runtime_kind == RuntimeHandoffKind::CodexTui {
        let Some(cause) = codex_launch_cause::cause(authority, channel_id, &binding) else {
            return false;
        };
        cause
    } else {
        CauseSource::Observed
    };
    if binding.runtime_kind == RuntimeHandoffKind::CodexTui
        && super::codex_cursor::migrate_raw_native_marker(authority, &binding).is_err()
    {
        return false;
    }
    let record = Record::Stat;
    let published = register_rehydrated_under_source_authority(
        authority, provider, channel_id, binding, record, cause,
    )
    .is_some_and(Persisted::published);
    #[cfg(unix)]
    if published && provider == "codex" {
        crate::services::codex_tui::execution_end::producer::binding_published_under(authority);
    }
    published
}

/// A restore names how the pane's binding is logged; see `Record`. `None` when nothing was published;
/// an unpublished `Persisted` when the pane's pin refused it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn register_claude_pane_with(
    tmux: &str,
    channel: u64,
    binding: TuiRuntimeBinding,
    record: Record,
) -> Option<Persisted> {
    register_claude_pane_with_cause(tmux, channel, binding, record, None)
}

/// `register_judged_claude_pane` of the pane's own binding, given up if a hook moved it since.
pub fn register_unmoved_claude_pane(tmux: &str, channel: u64, binding: TuiRuntimeBinding) -> bool {
    let judged = binding.clone();
    register_judged_claude_pane(tmux, channel, binding, None, Some(&judged))
}

#[cfg(any(test, feature = "test-support"))]
fn register_claude_pane_with_cause(
    tmux: &str,
    channel: u64,
    binding: TuiRuntimeBinding,
    record: Record,
    context_path: Option<&std::path::Path>,
) -> Option<Persisted> {
    register_claude_pane_judged(tmux, channel, binding, record, context_path, |_| true)
}

fn register_claude_pane_judged(
    tmux: &str,
    channel: u64,
    binding: TuiRuntimeBinding,
    record: Record,
    context_path: Option<&std::path::Path>,
    unmoved: impl FnOnce(&TmuxSourceAuthority<'_>) -> bool,
) -> Option<Persisted> {
    let key = pane_key(tmux);
    begin_pane_registration(&key, &binding);
    let mut moved = false;
    let registered = with_tmux_source_authority(tmux, |authority| {
        if !unmoved(authority) {
            moved = true;
            return None;
        }
        let cause = launch_cause(authority, channel, &binding, context_path)?;
        register_rehydrated_under_source_authority(
            authority, "claude", channel, binding, record, cause,
        )
    });
    #[cfg(any(test, feature = "test-support"))]
    if let Some(complete) = BEFORE_COMPLETE.with_borrow_mut(Option::take) {
        complete();
    }
    // A binding a hook moved meanwhile completes the registration if it is ready, as an adoption does.
    finish_registration(&key, moved || registered.is_some_and(Persisted::published));
    registered
}

// The selector and context path come from the same launch script observation.
// Refuse replaced executions while keeping same-execution continuations observed.
fn launch_cause(
    authority: &TmuxSourceAuthority<'_>,
    channel: u64,
    binding: &TuiRuntimeBinding,
    context_path: Option<&std::path::Path>,
) -> Option<CauseSource> {
    let Some(path) = context_path else {
        return Some(CauseSource::Observed);
    };
    let CapturedContext::Captured(context) =
        HookBindingEnvelope::capture_from_env("claude", |name| {
            (name == "AGENTDESK_BINDING_CONTEXT").then(|| path.as_os_str().to_owned())
        })
        .context
    else {
        return None;
    };
    let tmux = authority.session();
    let nonce = match binding_context::observe_spawn_nonce_marker(tmux) {
        SpawnNonceMarker::Known(nonce) => nonce,
        _ => return None,
    };
    if context.execution_nonce != nonce
        || binding_context::pane_context(tmux, &nonce).as_ref() != Some(context.as_ref())
        || binding.runtime_kind != RuntimeHandoffKind::ClaudeTui
        || context.channel_id != Some(channel)
        || context.owner_runtime_root != current_tmux_owner_marker()
    {
        return None;
    }
    let cause = if binding.session_id.as_deref().is_some_and(|session| {
        !session.trim().is_empty() && context.expected_native_session_id.as_deref() == Some(session)
    }) && matches!(context.launch_mode.as_str(), "fresh" | "resume")
    {
        CauseSource::Launch
    } else {
        CauseSource::Observed
    };
    Some(cause)
}

/// `register_claude_pane_with` for a caller that holds the pane's source authority across its
/// own judgment, so the registration and its completion land in that same hold.
pub fn register_claude_pane_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    channel: u64,
    binding: TuiRuntimeBinding,
    record: Record,
) -> Option<Persisted> {
    let key = pane_key(authority.session());
    begin_pane_registration(&key, &binding);
    let registered = register_rehydrated_under_source_authority(
        authority,
        "claude",
        channel,
        binding,
        record,
        CauseSource::Observed,
    );
    finish_under_authority(&key, registered.is_some_and(Persisted::published));
    registered
}

/// A restart's restore of a Codex pane's logged `source`, for a caller holding its source
/// authority: published only while the path still names that file, and nothing new is logged.
pub fn register_restored_codex_pane_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    channel: u64,
    binding: TuiRuntimeBinding,
    source: binding_events::SourceId,
) -> Option<Persisted> {
    let record = Record::RestoreLogged(source);
    let cause = CauseSource::Observed;
    register_rehydrated_under_source_authority(authority, "codex", channel, binding, record, cause)
}

pub(super) fn index_launch(
    aliases: &mut HashMap<PromptKey, TimedValue<String>>,
    proposal: Option<Proposal<'_>>,
) {
    let Some(proposal) =
        proposal.filter(|p| p.provider == "claude" && p.cause == CauseSource::Launch)
    else {
        return;
    };
    let Some(native) = proposal
        .session_id
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
    else {
        return;
    };
    let tmux_session = proposal.tmux_session;
    if let std::collections::hash_map::Entry::Vacant(entry) =
        aliases.entry(PromptKey::new("claude", native))
        && let SpawnNonceMarker::Known(nonce) =
            binding_context::observe_spawn_nonce_marker(tmux_session)
        && binding_context::pane_context(tmux_session, &nonce).is_some_and(|context| {
            context.channel_id == Some(proposal.channel_id)
                && context.owner_runtime_root == current_tmux_owner_marker()
                && matches!(context.launch_mode.as_str(), "fresh" | "resume")
                && context.expected_native_session_id.as_deref() == Some(native)
                && context.provider_root.as_deref().is_some_and(|root| {
                    crate::services::claude_tui::source_verify::is_top_level_transcript(
                        root,
                        std::path::Path::new(proposal.path),
                        native,
                    )
                })
        })
    {
        entry.insert(TimedValue {
            value: tmux_session.to_owned(),
            recorded_at: Instant::now(),
        });
    }
}

pub(in crate::services) fn claude_source_before_pin(
    context: &binding_context::BindingContext,
    channel: u64,
    native: &str,
    path: &std::path::Path,
) -> bool {
    context.owner_runtime_root == current_tmux_owner_marker()
        && matches!(binding_context::observe_spawn_nonce_marker(&context.tmux_session),
            SpawnNonceMarker::Known(nonce) if nonce == context.execution_nonce)
        && context.provider_root.as_deref().is_some_and(|root| {
            crate::services::claude_tui::source_verify::is_top_level_transcript(root, path, native)
        })
        && runtime_binding_for_tmux_session(&context.tmux_session).is_some_and(|binding| {
            binding.runtime_kind == RuntimeHandoffKind::ClaudeTui
                && ((binding.session_id.as_deref() == Some(native)
                    && std::path::Path::new(binding.relay_output_path()) == path)
                    || binding_events::claude_history(
                        channel,
                        &context.tmux_session,
                        Some(&context.execution_nonce),
                    )
                    .is_ok_and(|(_, history)| {
                        history.complete
                            && history
                                .awaiting
                                .is_some_and(|visit| visit.session == native)
                    }))
        })
}

fn begin_pane_registration(key: &Pane, binding: &TuiRuntimeBinding) {
    if let Some(launch) = binding
        .session_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        begin_registration(key, launch);
    }
}

pub fn note_claude_pane_registration(tmux: &str, launch: Option<&str>, ok: bool) {
    let Some(launch) = launch.filter(|s| !s.trim().is_empty()) else {
        return;
    };
    let key = pane_key(tmux);
    if ok {
        finish_registration(&key, true);
    } else {
        begin_registration(&key, launch);
    }
}

/// `note_claude_pane_registration(.., true)` for a caller holding the pane's source authority.
pub(crate) fn note_claude_pane_registered_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    launch: Option<&str>,
) {
    if launch.is_some_and(|s| !s.trim().is_empty()) {
        finish_under_authority(&pane_key(authority.session()), true);
    }
}

fn pane_key(tmux: &str) -> Pane {
    let nonce = match binding_context::observe_spawn_nonce_marker(tmux) {
        SpawnNonceMarker::Known(nonce) => Some(nonce),
        _ => None,
    };
    (tmux.to_owned(), nonce)
}

fn begin_registration(key: &Pane, launch: &str) {
    let tmux = key.0.as_str();
    let context = key
        .1
        .as_deref()
        .and_then(|n| binding_context::pane_context(tmux, n));
    let mut failed = FAILED_PANES.lock().unwrap_or_else(|p| p.into_inner());
    let pane = failed.entry(key.clone()).or_default();
    pane.launch = launch.to_owned();
    pane.aliases.insert(launch.to_owned());
    let expected = context.and_then(|c| c.expected_native_session_id);
    pane.aliases.extend(expected.clone());
    let state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let newest = state
        .tmux_by_provider_session
        .iter()
        .filter(|(k, v)| k.provider == "claude" && v.value == tmux && k.key != launch)
        .max_by_key(|(_, v)| v.recorded_at)
        .map(|(k, _)| k.key.clone());
    pane.preferred = newest.or_else(|| pane.preferred.clone()).or(expected);
    pane.aliases.extend(
        state
            .tmux_by_provider_session
            .iter()
            .filter(|(k, v)| k.provider == "claude" && v.value == tmux)
            .map(|(k, _)| k.key.clone()),
    );
}

fn finish_registration(key: &Pane, ok: bool) {
    with_tmux_source_authority(&key.0, |_| {
        finish_under_authority(key, ok);
    });
}

fn finish_under_authority(key: &Pane, ok: bool) {
    let tmux = key.0.as_str();
    let mut failed = FAILED_PANES.lock().unwrap_or_else(|p| p.into_inner());
    match binding_context::observe_spawn_nonce_marker(tmux) {
        SpawnNonceMarker::Known(current) if key.1.as_deref() != Some(current.as_str()) => {
            // A confirmed replacement retires only the captured incarnation.
            failed.remove(key);
            return;
        }
        SpawnNonceMarker::Unreadable => return,
        SpawnNonceMarker::Absent if key.1.is_some() => return,
        _ => {}
    }
    if !ok {
        return;
    }
    let Some(pane) = failed.get(key) else { return };
    #[cfg(any(test, feature = "test-support"))]
    if BLOCK_ALIAS.get() {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let ready = state.runtime_by_tmux.get(tmux).is_some_and(|b| {
        b.value.runtime_kind == RuntimeHandoffKind::ClaudeTui
            && b.value.session_id.as_deref().is_some_and(|session| {
                state
                    .tmux_by_provider_session
                    .get(&PromptKey::new("claude", session))
                    .is_some_and(|m| m.value == tmux)
            })
    }) && pane.aliases.iter().all(|alias| {
        state
            .tmux_by_provider_session
            .get(&PromptKey::new("claude", alias))
            .is_none_or(|m| m.value == tmux)
    });
    if ready {
        // Cached commands stay newer than the launch selector for existing hook waiters.
        for alias in
            std::iter::once(&pane.launch)
                .chain(pane.aliases.iter().filter(|alias| {
                    *alias != &pane.launch && Some(*alias) != pane.preferred.as_ref()
                }))
                .chain(pane.preferred.as_ref())
        {
            state.tmux_by_provider_session.insert(
                PromptKey::new("claude", alias),
                TimedValue {
                    value: tmux.to_owned(),
                    recorded_at: Instant::now(),
                },
            );
        }
        failed.remove(key);
    }
}

pub fn pane_registration_failed(command: &str, envelope: Option<&HookBindingEnvelope>) -> bool {
    let failed = FAILED_PANES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(HookBindingEnvelope {
        context: CapturedContext::Captured(ctx),
        ..
    }) = envelope
        && ctx.schema == 1
        && ctx.provider == "claude"
    {
        return failed.contains_key(&(ctx.tmux_session.clone(), Some(ctx.execution_nonce.clone())));
    }
    let state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let mapped = state
        .tmux_by_provider_session
        .get(&PromptKey::new("claude", command.trim()));
    failed.iter().any(|((tmux, _), pane)| {
        pane.aliases.contains(command.trim()) && mapped.is_none_or(|m| &m.value == tmux)
    })
}
