use super::*;
#[cfg(unix)]
use crate::services::discord::inflight;
#[path = "policy_commit.rs"]
mod policy_commit;
pub(super) use policy_commit::PolicyCommit;
pub async fn handle_terminal(
    ledger: &mut HashMap<LedgerKey, LedgerEntry>,
    pending_admission: &mut HashMap<LedgerKey, PendingCompletionAdmission>,
    key: TurnKey,
    provider: ProviderKind,
    event: TerminalEvent,
    ctx: FinalizeContext,
    evidence: TerminalEvidence,
    shared: &Arc<SharedData>,
) -> FinalizeOutcome {
    // Monitor producers carry an existing per-turn generation. Resolve only
    // its registered episode; a late/collected generation owns no current slot.
    let key = if key.episode.is_none() && key.generation != shared.restart.current_generation {
        let mut matches = ledger.values().filter(|entry| {
            entry.turn_key.channel_id == key.channel_id
                && entry.turn_key.user_msg_id == key.user_msg_id
                && entry.turn_key.generation == key.generation
        });
        let Some(entry) = matches.next() else {
            return FinalizeOutcome::AlreadyFinalized;
        };
        if matches.next().is_some() || entry.phase == Phase::Finalized {
            return FinalizeOutcome::AlreadyFinalized;
        }
        entry.turn_key
    } else {
        key
    };
    #[cfg(unix)]
    if shared.holds_native_finalizer(&provider, key) {
        return FinalizeOutcome::Deferred;
    }

    let released = if let TerminalEvent::OperatorRelease(release) = &event {
        let Some(finish) = release.claim(shared, &provider, key).await else {
            return FinalizeOutcome::AlreadyFinalized;
        };
        Some(finish)
    } else {
        None
    };
    // A producer lacking episode evidence cannot borrow a known successor's
    // ledger, nor enter the legacy AlreadyFinalized repair path.
    if key.episode.is_none()
        && ledger.keys().any(|known| {
            known.channel_id == key.channel_id
                && known.generation == key.generation
                && known.user_msg_id == key.user_msg_id
                && known.episode.is_some()
        })
    {
        return FinalizeOutcome::Deferred;
    }
    let claim_snapshot = evidence.claim_snapshot;
    let probed_tmux = evidence.probed_tmux_session;
    // #3866: test-only injection point — lets a test drive a real finalize
    // side-effect panic through the live actor loop to prove the catch_unwind
    // guard keeps the loop alive. No effect in production builds.
    #[cfg(any(test, feature = "test-support"))]
    test_panic_hook::maybe_panic();

    // Resolve to the entry this terminal acts on: a real id keys exactly; a
    // channel-only id-0 collapses onto the channel's single live entry
    // (recovery/orphan). An unregistered turn (post-restart inflight, no live
    // `Start`) still finalizes below — idempotent, exactly-once.
    let ledger_key = resolve_ledger_key(ledger, key);
    // Codex P1 — ambiguous channel-only terminal: an id-0 submission that fell
    // back to the literal orphan key (a recently-`Finalized` entry exists) is
    // most likely that turn's STALE terminal. With a DIFFERENT live entry on
    // this channel, the channel-scoped finish would release the follow-up's
    // token / decrement `global_active` — treat as no-op. (A genuine orphan
    // with NO live entry still finalizes below; idempotent + counter-gated.)
    if key.user_msg_id == 0 && !ledger.contains_key(&ledger_key) {
        let channel_has_live_turn = ledger.iter().any(|(lk, e)| {
            lk.channel_id == key.channel_id
                && lk.generation == key.generation
                && e.phase != Phase::Finalized
        });
        if channel_has_live_turn {
            return FinalizeOutcome::AlreadyFinalized;
        }
    }

    let pending = take_exact_pending_completion_admission(pending_admission, ledger_key);
    let entry = ledger
        .entry(ledger_key)
        .or_insert_with(|| LedgerEntry::orphan(key, provider));
    apply_pending_completion_admission(entry, pending);

    // A newly CAS-released lease may share a previously finalized episode.
    // Reopen only its phase; retain its delivery evidence and admission plan.
    if released.is_some() {
        entry.phase = Phase::Pending;
    }

    match entry.phase {
        Phase::Finalizing | Phase::Finalized => {
            return FinalizeOutcome::AlreadyFinalized;
        }
        Phase::Pending => {}
    }

    // #3646 OBSERVATION-ONLY (finalizer_ledger_owner companion): emit the
    // actor-owned ledger entry's `relay_owner` — the SECOND owner signal the
    // watcher-side `terminal_body_commit` event cannot read (the ledger lives on
    // this actor task; a synchronous cross-task query from the watcher would be
    // new behaviour). Keyed on the same `discord:<channel>:<user_msg_id>` turn id
    // so the two owner signals JOIN in PG and the #3607 "None-ledger vs
    // Watcher-finalize" ambiguity resolves. Read-only: it neither inspects nor
    // changes the clear_inflight / defer / finalize decision that follows.
    //
    // codex review #3678: key on the RESOLVED entry identity (`entry.turn_key`),
    // NOT the submitted `key`. A channel-only id-0 terminal collapses onto the
    // channel's real registered turn via `resolve_ledger_key`; that entry's
    // `turn_key` carries the real `user_msg_id`. Keying on the submitted `key`
    // would emit `user_msg_id=0` for exactly those collapsed terminals, dropping
    // the turn_id and breaking the JOIN against the watcher event — the #3607
    // cases this signal exists to disambiguate. Genuine orphans (id-0 with no
    // live entry) still carry id-0 here, which is correct (no real turn exists).
    super::super::relay_owner_observability::emit_finalizer_ledger_owner(
        entry.provider.as_str(),
        entry.turn_key.channel_id.get(),
        entry.turn_key.user_msg_id,
        entry.relay_owner.as_str(),
        terminal_event_kind_str(&event),
        ctx.clear_inflight,
    );

    // Gate-timeout with a still-busy pane AND a live relay owner is the only
    // event that defers instead of finalizing now.
    let mut effective_ctx = ctx;
    if let TerminalEvent::GateTimeout {
        pane_quiescent: Some(false),
    } = event
    {
        if entry.relay_owner != RelayOwnerKind::None {
            // Arm the backstop deadline ONCE. The watcher submits a
            // GateTimeout on every pass while the pane stays busy; if each
            // submission pushed the deadline forward by GATE_BACKSTOP the
            // backstop would never fire on a persistently busy pane (exactly
            // the never-finalizing bug). So only set it if not already armed.
            entry
                .terminal_deadline
                .get_or_insert_with(|| Instant::now() + GATE_BACKSTOP);
            return FinalizeOutcome::Deferred;
        }
        // No live relay owner → nothing will drive the pane to quiescence;
        // finalize now. This recovered/orphan watcher case (post-restart
        // inflight, no `register_start`) has no later watcher block to clear
        // inflight — the caller's `watcher()` submit SKIPS its cleanup block and
        // discards this outcome, so reproduce the deadline-armed
        // `gate_backstop()` context shape: clear inflight here (else the file
        // keeps blocking the channel after the mailbox release) and preserve the
        // queue-admission bit; actual drain is the #4048 `do_finalize` event.
        effective_ctx.clear_inflight = true;
        effective_ctx.kickoff_queue = true;
    }

    // Flip Pending → Finalizing, run the side-effects, flip → Finalized.
    entry.phase = Phase::Finalizing;
    let provider = entry.provider.clone();
    // Codex P1 — finalize on the RESOLVED identity: an id-0 terminal that
    // collapsed onto an entry registered with the real `user_msg_id` finalizes
    // under THAT identity, so `do_finalize` takes the guarded if-matches paths
    // instead of the unguarded channel-scoped finish (which could release a
    // newer turn's token when the entry is stale). Otherwise the same key.
    let finalize_key = if key.user_msg_id == 0 && entry.turn_key.user_msg_id != 0 {
        entry.turn_key
    } else {
        key
    };
    // #3866/#4048: `do_finalize` is the single chokepoint for finalize
    // side-effects (inflight clear, mailbox token release, `global_active`
    // decrement, completion-event publish). Contain a panic HERE
    // rather than only at the actor loop so the Finalizing->Finalized flip below
    // STILL runs on a caught panic.
    // That matters: the entry was just flipped to `Finalizing`, and reconcile GC
    // reaps only `Finalized` while every backstop/probe gates on `Pending`, so an
    // entry left stuck in `Finalizing` after a panic would leak FOREVER and
    // poison `ledger_has_live_watcher_pending` / `resolve_channel_only` for this
    // channel+generation. Resetting it to `Finalized` (the normal post-finalize
    // flip) lets GC reap it and frees the channel for the next turn.
    let exact_normal = released.is_none() && finalize_key.episode.is_some();
    let witness = super::episode::RuntimeWitness {
        native_prepared_before: None,
        probed_tmux: probed_tmux.as_deref(),
        claim_snapshot: claim_snapshot.as_ref(),
    };
    let outcome = match AssertUnwindSafe(super::finalize::do_finalize_with_probe(
        finalize_key,
        provider,
        &event,
        effective_ctx,
        witness,
        shared,
        (released, false),
    ))
    .catch_unwind()
    .await
    {
        Ok(outcome) => {
            if event.is_mute_settlement() {
                entry.completion_admission.operator_released = true;
                entry.completion_admission.queue_eligible_published = false;
            }
            note_mailbox_release_after_finalize(&outcome, entry, shared);
            // Only an exact finish that removed this episode's token proves its release.
            let removed = matches!(
                &outcome,
                FinalizeOutcome::Finalized {
                    removed_token: Some(_),
                    ..
                }
            );
            entry.exact_release_confirmed |= exact_normal && removed;
            outcome
        }
        Err(payload) => {
            tracing::error!(
                panic = %panic_payload_summary(payload.as_ref()),
                channel_id = ledger_key.channel_id.get(),
                user_msg_id = ledger_key.user_msg_id,
                "TurnFinalizer do_finalize panicked on the terminal path; contained, the \
                 ledger entry is reset Finalizing->Finalized below so it is never stuck (#3866)"
            );
            FinalizeOutcome::AlreadyFinalized
        }
    };
    if let Some(entry) = ledger.get_mut(&ledger_key) {
        entry.phase = Phase::Finalized;
        entry.finalized_at = Some(Instant::now());
        entry.terminal_deadline = None;
    }
    outcome
}

impl LedgerEntry {
    /// A terminal-first entry with no prior `register_start`: no borrowed takeover lease, and it
    /// finalizes right away, so it never needs the watcher far-backstop.
    fn orphan(key: TurnKey, provider: ProviderKind) -> Self {
        let immediate = CompletionAdmissionPlan::Immediate;
        Self::registered(key, provider, RelayOwnerKind::None, None, immediate, None)
    }
}

/// The finalizer half of a policy close: the exact entry owns its commit until the tail settles,
/// and anything short of that restores the entry so the close stays retryable.
pub(super) async fn handle_policy_close(
    ledger: &mut HashMap<LedgerKey, LedgerEntry>,
    mut intent: super::episode::PolicyCloseIntent,
    shared: &Arc<SharedData>,
) -> PolicyCloseOutcome {
    let key = intent.key;
    if key.episode.is_none() || key.generation != shared.restart.current_generation {
        return PolicyCloseOutcome::Superseded;
    }
    let exact = key.exact_key();
    let entry = ledger
        .entry(exact)
        .or_insert_with(|| LedgerEntry::orphan(key, intent.provider.clone()));
    let prior = std::mem::replace(&mut entry.phase, Phase::Finalizing);
    // The fence only refuses episodes older than the latest release, so the receipt-only grant
    // also needs this exact key and a release of its own token.
    let request = &intent.request;
    let (message, nonce) = (request.user_message_id, request.turn_nonce.as_str());
    let named = key.user_msg_id == message.get() && key.matches_episode_nonce(Some(nonce));
    let reused = (entry.pending_policy_commit.as_ref())
        .filter(|commit| commit.ticket().names(message, nonce))
        .cloned();
    intent.request.release_reconcile_allowed =
        named && prior == Phase::Finalized && entry.exact_release_confirmed;
    let commit = match reused {
        Some(commit) => commit,
        _ => entry
            .pending_policy_commit
            .insert(PolicyCommit::new(&intent))
            .clone(),
    };
    intent.request.ticket = Some(commit.ticket());
    let settled = AssertUnwindSafe(policy_commit::settle(intent, &commit, shared))
        .catch_unwind()
        .await;
    let (outcome, released) = settled.unwrap_or((
        PolicyCloseOutcome::Unconfirmed(PolicyStage::FinalizerPanic),
        None,
    ));
    if let Some(entry) = ledger.get_mut(&exact) {
        if matches!(
            outcome,
            PolicyCloseOutcome::Settled | PolicyCloseOutcome::DuplicateConfirmed
        ) {
            // A finalized entry keeps its age, so a confirmation never widens the reconcile window.
            if prior != Phase::Finalized {
                entry.finalized_at = Some(Instant::now());
            }
            entry.phase = Phase::Finalized;
            entry.terminal_deadline = None;
            entry.exact_release_confirmed |= matches!(outcome, PolicyCloseOutcome::Settled);
            if let Some(commit) = entry.pending_policy_commit.take() {
                commit.release();
            }
        } else {
            entry.phase = prior;
        }
        if let Some(released) = released.as_ref() {
            note_mailbox_release_after_finalize(released, entry, shared);
        }
    }
    outcome
}

#[cfg(unix)]
pub(super) fn native_row_matches(
    row: &super::super::inflight::InflightTurnState,
    key: TurnKey,
    source: &crate::services::tui_input::human_frame::history::v2::Source,
) -> bool {
    row.provider == "claude"
        && row.channel_id == key.channel_id.get()
        && row.effective_finalizer_turn_id() == key.user_msg_id
        && row.born_generation == key.generation
        && key.matches_episode_nonce(row.turn_nonce.as_deref())
        && row.session_id.as_deref() == Some(source.session_id.as_str())
        && row.output_path.as_deref() == source.transcript.to_str()
        && source.matches_row_execution(
            row.hosted_execution_nonce.as_deref(),
            row.tmux_execution_nonce.as_deref(),
            row.tmux_session_name.as_deref(),
        )
}

#[cfg(unix)]
pub fn withdrawal_notice_expired(message_id: u64, now_ms: i64) -> bool {
    use crate::db::session_transcripts::discord_message_started_at_millis;
    use crate::services::discord::reaction_lifecycle::is_real_discord_message_id_value;
    use serenity::model::id::MessageId;

    is_real_discord_message_id_value(message_id)
        && discord_message_started_at_millis(Some(MessageId::new(message_id)))
            .is_some_and(|created_ms| now_ms.saturating_sub(created_ms) > 86_400_000)
}

#[cfg(unix)]
#[path = "native_supply.rs"]
pub mod native_supply;

#[cfg(unix)]
impl SharedData {
    pub(super) fn stage_native_placeholder(
        &self,
        provider: &ProviderKind,
        current: &inflight::InflightTurnState,
        anchor: &mut Option<u64>,
    ) -> bool {
        let id = current.current_msg_id;
        if provider != &ProviderKind::Claude
            || current.provider != provider.as_str()
            || current
                .hosted_execution_nonce
                .as_deref()
                .is_none_or(str::is_empty)
            || current.anchorless_turn_mode
            || current.terminal_delivery_completed()
            || !crate::services::tui_input::input_key::is_discord_key(id)
            || current.user_msg_id == id
            || current.source_message_ids.contains(&id)
            || current.injected_prompt_message_id == Some(id)
            || current.status_message_id == Some(id)
            || current.stop_notice_message_id == Some(id)
        {
            return true;
        }
        *anchor = Some(id);
        self.enqueue_native_placeholder(current.channel_id, id)
            && super::super::busy_followup_retry_store::release_notice_if_matches(
                provider,
                current.channel_id,
                current,
                Some(id),
            )
    }

    pub fn try_pin_native_row(
        &self,
        channel: u64,
    ) -> Result<(impl Drop + Send + use<>, inflight::InflightTurnState), String> {
        let provider = &ProviderKind::Claude;
        let root = inflight::inflight_runtime_root().ok_or("native runtime root missing")?;
        let path = inflight::inflight_state_path(&root, provider, channel);
        let pin = inflight::try_lock_inflight_state_path(&path)?;
        let row = inflight::load_inflight_state_read_only_result(provider, channel)?
            .filter(|row| row.born_generation == self.restart.current_generation)
            .ok_or("native row missing")?;
        Ok((pin, row))
    }

    pub fn retire_native_row(
        self: &Arc<Self>,
        provider: &ProviderKind,
        row: &inflight::InflightTurnState,
        committed: bool,
    ) -> (inflight::GuardedClearOutcome, &'static str) {
        use inflight::GuardedClearOutcome;
        let mut anchor = None;
        let (cleared, detail) =
            GuardedClearOutcome::retire_native_snapshot(provider, row, committed, |current| {
                self.stage_native_placeholder(provider, current, &mut anchor)
            });
        if cleared == GuardedClearOutcome::Cleared
            && let Some(id) = anchor
        {
            self.retry_native_placeholder(row.channel_id, id);
        }
        (cleared, detail.reason)
    }
}
