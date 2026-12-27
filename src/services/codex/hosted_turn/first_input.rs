use super::*;
use crate::services::claude_tui::guarded_outcome::capture_preparation_value;
use crate::services::session_host::with_tmux_source_authority;

mod submitted {

    pub struct Submitted<T> {
        pub(super) target: T,
        pub(super) logged: tokio::sync::watch::Receiver<u64>,
    }
}
pub(super) use submitted::Submitted;

pub(super) fn submit<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    nonce: &str,
) -> Result<Option<Submitted<T>>, String> {
    let (logical, cancel) = (turn.owner.logical_key.as_str(), turn.cancel.as_deref());
    let at = (logical, turn.channel_id, nonce);
    write(
        at,
        cancel,
        turn.prompt,
        || T::of(&current_record(turn, runtime, nonce)?),
        || restore_pending(turn.pool, &turn.owner, runtime, nonce),
    )
    .map_err(SubmissionError::into_legacy)
}

pub(super) fn submit_owned<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    lineage: crate::services::claude_tui::owner_input::Lineage,
    record: &HostedExecution,
) -> Result<Submitted<T>, String> {
    let nonce = record.execution_nonce.as_str();
    let location = record
        .location
        .as_ref()
        .ok_or("hosted turn: the execution has no pane")?;
    let (socket, pane) = (location.socket_addr.clone(), location.pane_id.clone());
    let target = T::of(record)?;
    let logical = turn.owner.logical_key.clone();
    let attempt = serde_json::json!({"host":target.host(),"owner":logical,"root":socket,
        "execution_nonce":nonce});
    let source = serde_json::json!({"kind":"pre_source","expected_session_id":null,
        "expected_transcript":null,"binding_watermark":null});
    let (channel, cancel, nonce) = (turn.channel_id, turn.cancel.clone(), nonce.to_owned());
    let (pool, owner, runtime) = (turn.pool.clone(), turn.owner.clone(), Handle::current());
    crate::services::claude_tui::owner_input::run_hosted_hook(
        hook,
        lineage,
        attempt,
        source,
        format!("{socket}#{pane}"),
        clear_epoch::scoped_effect(move |frame: String| {
            let at = (logical.as_str(), channel, nonce.as_str());
            capture_preparation_value(|| {
                let written = write(
                    at,
                    cancel.as_deref(),
                    &frame,
                    || Ok(target),
                    || restore_pending(&pool, &owner, &runtime, &nonce),
                )?;
                let closed = "hosted turn: the input closed before its first key";
                written.ok_or_else(|| SubmissionError::Legacy(closed.into()))
            })
        }),
    )
}

fn restore_pending(
    pool: &PgPool,
    owner: &HostedOwner,
    runtime: &Handle,
    nonce: &str,
) -> Result<(), String> {
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context as context};
    let pending = runtime.block_on(load(pool, owner));
    if let Some(scope) = clear_epoch::current() {
        scope.check_epoch()?;
    }
    let order = dedupe::hosted_listing_order(&owner.logical_key);
    let order_guard = order.lock().unwrap_or_else(|p| p.into_inner());
    let restored = with_tmux_source_authority(&owner.logical_key, |authority| {
        let HostedLookup::Found(found) = pending else {
            return Err("hosted turn: Pending row unreadable before input".into());
        };
        let HostedRecord::Known(record) = found.record else {
            return Err("hosted turn: no Pending execution before input".into());
        };
        if record.state != HostedState::Pending
            || record.owner != *owner
            || record.execution_nonce != nonce
            || context::observe_spawn_nonce_marker(authority.session())
                != context::SpawnNonceMarker::Known(nonce.to_owned())
        {
            return Err("hosted turn: Pending execution changed before input".into());
        }
        if !dedupe::restore_hosted_execution_under_source_authority(authority, nonce) {
            return Err("hosted turn: another execution is registered before input".into());
        }
        Ok(())
    });
    drop(order_guard);
    restored
}

fn write<T: CodexSeat>(
    (logical, channel, nonce): (&str, u64, &str),
    cancel: Option<&CancelToken>,
    prompt: &str,
    target: impl FnOnce() -> Result<T, String>,
    restore: impl FnOnce() -> Result<(), String>,
) -> Result<Option<Submitted<T>>, SubmissionError> {
    let epoch = checked_epoch()?;
    let owned = crate::services::claude_tui::owner_input::active();
    let plan = if owned {
        crate::services::codex_tui::input::owned_prompt_plan(prompt)?
    } else {
        plan_prompt_submit(prompt)?
    };
    let logged = subscribe_binding_events(channel).map_err(|error| {
        if owned {
            crate::services::claude_tui::owner_input::vetoed("binding_log_unavailable");
        }
        format!("hosted turn: binding log unavailable: {error}")
    })?;
    drop(
        crate::services::tui_prompt_dedupe::binding_context::hosted_resume::pending_start(nonce)
            .inspect_err(|_| {
                if owned {
                    crate::services::claude_tui::owner_input::vetoed("resume_start_unavailable");
                }
            })?,
    );
    let target = target()?;
    restore().inspect_err(|_| {
        if owned {
            crate::services::claude_tui::owner_input::vetoed("pending_restore_refused");
        }
    })?;
    crate::services::tui_prompt_dedupe::register_provider_session("codex", logical, logical);
    crate::services::tui_prompt_dedupe::register_codex_hosted_placeholder(logical, channel);
    let at = (logical, channel, nonce);
    if !write_guarded(at, cancel, epoch, &target, &plan, None)? {
        return Ok(None);
    }
    Ok(Some(Submitted { target, logged }))
}

fn wait_for_source(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    nonce: &str,
    logged: &mut tokio::sync::watch::Receiver<u64>,
    timeout: Duration,
) -> Result<SourceId, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(source) = logged_source(turn, nonce) {
            return Ok(source);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "hosted turn: no session start of codex execution {nonce}"
            ));
        }
        let poll = left.min(Duration::from_millis(200));
        let _ = runtime.block_on(tokio::time::timeout(poll, logged.changed()));
    }
}

pub(super) fn observe<T: CodexSeat>(
    turn: &CodexHostedTurn<'_>,
    runtime: &Handle,
    ports: &dyn CodexHostedPorts,
    nonce: &str,
    created: bool,
    sender: Sender<StreamMessage>,
    submitted: Submitted<T>,
) -> Result<(), String> {
    let Submitted { target, mut logged } = submitted;
    let source = wait_for_source(turn, runtime, nonce, &mut logged, SOURCE_WAIT)?;
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("codex", nonce)?;
    let offset = crate::services::tui_prompt_dedupe::binding_context::hosted_resume::start_offset(
        &context, &source,
    )?;
    let record = current_record(turn, runtime, nonce)?;
    if !ports.attach(&turn.owner, &record, &source, &|| target.confirmed())? {
        return Err(format!("hosted turn: codex execution {nonce} is not bound"));
    }
    crate::services::turn_host::seed_child(&context, turn.channel_id, &turn.endpoint);
    #[cfg(unix)]
    if created && let Some(_permit) = clear_end_effect() {
        crate::services::codex_tui::execution_end::hosted::observe_successor(
            turn.channel_id,
            &turn.owner,
            &turn.endpoint,
            turn.row,
            &context,
            &source,
        );
    }
    #[cfg(not(unix))]
    let _ = created;
    if context.resume_start.is_some() {
        let _ = sender.send(StreamMessage::ProviderProcessResumed {
            session_id: source.session_id.clone(),
        });
    }
    let start = HostedTurnStart {
        execution_nonce: nonce.to_owned(),
        source: source.path.clone(),
        file: Some((source.dev, source.ino)),
        offset,
        prior_turn: None,
        submitted_at: None,
    };
    record_turn_start(turn.cancel.as_deref(), start)?;
    read_reply(
        turn,
        &target,
        &source.path,
        offset,
        source.session_id.clone(),
        sender,
    )
}
