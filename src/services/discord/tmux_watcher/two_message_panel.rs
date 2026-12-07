//! Generation checks and orphan reconciliation for persisted watcher panels.

use super::*;

/// #3805 P2 (PR-C): the watcher completion guard — is this turn's status-panel
/// completion edit superseded by a NEWER epoch for the SAME owned panel on disk?
///
/// Reuses the ONE shared staleness predicate from PR-B's sink sibling so the sink
/// and watcher share identical epoch rules (parity). Ownership-scoped exactly
/// like the sink: only the panel THIS turn actually owns on disk can supersede
/// it, and a synthetic-headless id owns nothing. Inert on the default-OFF path
/// (every generation is `0`) and at PR-C (no mid-turn re-anchor bumps the epoch,
/// so this turn's local always equals the on-disk epoch); the later
/// re-anchor/recovery stages (PR-D/E) bump the epoch mid-turn so a stale in-flight
/// completion for the OLD generation is skipped here.
pub(in crate::services::discord) fn watcher_two_message_status_completion_superseded(
    this_turn_status_panel_generation: u64,
    status_panel_msg_id: Option<serenity::MessageId>,
    on_disk: Option<&InflightTurnState>,
) -> bool {
    let Some(on_disk) = on_disk else {
        return false;
    };
    let panel_owned_on_disk = match status_panel_msg_id {
        Some(id) if !crate::services::discord::is_synthetic_headless_message_id_raw(id.get()) => {
            on_disk.status_message_id == Some(id.get())
        }
        _ => false,
    };
    crate::services::discord::turn_bridge::two_message_status_edit_generation_is_stale(
        this_turn_status_panel_generation,
        panel_owned_on_disk,
        on_disk.status_panel_generation,
    )
}

/// #3805 P2 (PR-C): the watcher status-panel completion tail — apply the
/// generation guard, otherwise complete the panel, then reconcile the durable
/// orphan record.
///
/// The `generation_superseded` skip is the watcher parity of the sink completion
/// guard: a NEWER panel epoch for the SAME owned panel means a live re-anchored
/// panel (PR-D) now owns the surface, so this stale edit is skipped and treated
/// as committed (the panel this turn no longer owns is not enqueued as an
/// orphan). Inert on the default-OFF path (the caller passes `false`).
///
/// The completion + orphan reconcile is a VERBATIM move of the tail that used to
/// live in `single_message_footer.rs` (zero logic change for the panel path; the
/// footer path never reached the reconcile because footer mode carries no
/// separate panel id). Extracted here so the P2 guard lands in the sibling and
/// the 700-capped footer file stays lean.
///
/// #4891: `committed == false` here means the DISCORD completion surface was
/// not committed — that, and only that, may enqueue the panel for the orphan
/// drain's `delete_message`. A failed durable-singleton (ledger) commit is not a
/// completion failure: `commit_completed_binding` warns and returns, so a ledger
/// miss can no longer reach this `else` arm and delete a live panel.
#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn complete_watcher_status_panel_v2_with_generation_guard(
    http: &serenity::Http,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    started_at_unix: i64,
    status_panel_msg_id: Option<serenity::MessageId>,
    last_status_panel_text: &mut String,
    completion_background: bool,
    background_agent_pending: bool,
    status_panel_completion_user_msg_id: Option<u64>,
    turn_is_external_input_for_session: bool,
    generation_superseded: bool,
) {
    let committed = if generation_superseded {
        tracing::debug!(
            "  [tmux_watcher] skipping status-panel-v2 completion edit of msg {:?} in channel {}: a newer panel epoch now owns the panel",
            status_panel_msg_id,
            channel_id.get()
        );
        true
    } else {
        complete_watcher_status_panel_v2(
            http,
            shared,
            channel_id,
            status_panel_msg_id,
            provider,
            started_at_unix,
            last_status_panel_text,
            completion_background,
            background_agent_pending,
            status_panel_completion_user_msg_id,
        )
        .await
    };
    let Some(panel_msg_id) = status_panel_msg_id else {
        return;
    };
    if committed {
        crate::services::discord::status_panel_orphan_store::remove_pending_bind(
            provider,
            &shared.token_hash,
            channel_id.get(),
            panel_msg_id.get(),
        );
    }
    if !turn_is_external_input_for_session {
        return;
    }
    if committed {
        crate::services::discord::status_panel_orphan_store::remove(
            provider,
            &shared.token_hash,
            channel_id.get(),
            panel_msg_id.get(),
        );
    } else {
        enqueue_watcher_status_panel_orphan(shared.as_ref(), provider, channel_id, panel_msg_id);
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            "  [{ts}] ⚠ watcher: status panel completion failed for channel {} msg {}; queued durable orphan cleanup",
            channel_id.get(),
            panel_msg_id.get()
        );
    }
}

#[cfg(test)]
#[path = "two_message_panel_tests.rs"]
mod tests;
