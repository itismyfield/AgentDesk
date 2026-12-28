use super::super::{
    boot_recovery::*, producer, projection::AgyProjection, recovery, recovery_ports::ChannelLeases,
};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
use crate::services::{
    agy_acp::relay::{launch::Screen, output::RecordedTerminal},
    discord::{
        SharedData,
        external_adopt::binding::{Window, screen_window},
        queue_dispatch::canary_workspace::watch_directory,
    },
    session_host::{hosted::external_probe, registry},
    tui_o::{cutover, store::agy_delivery::Terminal},
};

pub(in crate::services::discord::agy_delivery) async fn restore<P: LatePort>(
    scope: &RecoveryScope<'_>,
    shared: &Arc<SharedData>,
    only: Option<u64>,
    connect: impl Future<Output = Option<Arc<P>>> + Clone,
) {
    let Some(boot) = cutover::boot_snapshot() else {
        return;
    };
    let node = crate::config::session_hosts::local_node();
    type Row = (String, String, Option<serde_json::Value>, bool);
    let rows = sqlx::query_as::<_, Row>(
        "SELECT s.channel_id,s.raw_provider_session_id,s.hosted_execution,e.bind_state IS NOT DISTINCT FROM 'registered'
        FROM sessions s LEFT JOIN external_threads e ON e.thread_id=s.channel_id
        WHERE s.provider='antigravity' AND s.identity_kind='discord_channel' AND s.instance_id=$1
        AND s.discord_token_hash=$2 AND ($3::text IS NULL OR s.channel_id=$3)
        AND s.raw_provider_session_id IS NOT NULL AND e.bind_state IS DISTINCT FROM 'released'")
    .bind(&node).bind(scope.token_hash).bind(only.map(|id| id.to_string()))
    .fetch_all(scope.pool).await;
    for (id, raw, record, original) in rows.unwrap_or_default() {
        let (Ok(dest), Ok(conversation)) = (id.parse::<NonZeroU64>(), Uuid::parse_str(&raw)) else {
            continue;
        };
        let channel = dest.get();
        if !selected_destination(&boot, channel).await {
            continue;
        }
        let Some((gate, epoch)) = fence(&boot, scope.provider, channel) else {
            continue;
        };
        let (execution, host, window) = match HostedRecord::decode(record.as_ref()) {
            HostedRecord::Known(r)
                if scope.owns(&r, channel, node.as_deref())
                    && recovery::screen_record(&r)
                    && registry::execution_alive(&r).await =>
            {
                let Ok(key) = Uuid::parse_str(&r.execution_nonce) else {
                    continue;
                };
                let window = screen_window(scope.pool, channel, &raw).await.ok();
                (key, Some(r), window)
            }
            HostedRecord::Legacy
                if original
                    && external_probe::original_matches(channel, "antigravity") == Some(true) =>
            {
                let window = Window::load(scope.pool, channel).await.ok().flatten();
                (conversation, None, window)
            }
            _ => {
                signal_screen(channel, false);
                continue;
            }
        };
        let Some(window) = window.filter(|w| w.edges.len() % 2 == 1) else {
            continue;
        };
        let (tx, mut changed) = watch::channel(true);
        let signal = Some(((conversation, epoch), tx.clone()));
        let Some((seat, _, _activity)) = seat(channel, execution, signal) else {
            continue;
        };
        let Some(parent) = window.path.parent() else {
            continue;
        };
        let Ok(directory) = watch_directory(parent, tx)
            .inspect_err(|error| tracing::warn!(channel,%error,"agy screen watch unavailable"))
        else {
            continue;
        };
        let Some(port) = connect.clone().await else {
            return;
        };
        let watcher = Watcher {
            seat,
            gate,
            epoch,
            port: port.late_port(),
            root: scope.root.into(),
            delivery: ChannelLeases::from_shared(shared.clone()),
            projection: AgyProjection(shared.clone()),
        };
        tokio::spawn(async move {
            let _directory = directory;
            let shared = &watcher.projection.0;
            let mut owner = watcher.gate.subscribe();
            let mut start = window.edges.last().copied().unwrap_or_default();
            let mut shown = None;
            let mut pending: Option<RecordedPrompt> = None;
            let mut partial = false;
            changed.mark_changed();
            loop {
                let expired = tokio::select! {
                    biased;
                    _ = owner.wait_for(|now| now.epoch()!=Some(epoch)) => return,
                    _ = changed.changed() => false,
                    _ = tokio::time::sleep(Duration::from_secs(30)), if !partial && pending.is_some() => true,
                };
                let transition = shared.session_transition_locks.lock(dest.into());
                let _lock = transition.lock_owned().await;
                let expired = expired && !changed.has_changed().unwrap_or(true);
                if !*changed.borrow_and_update() || watcher.gate.current().epoch() != Some(epoch) {
                    return;
                }
                if pending.is_none()
                    && !matches!(shared.has_active_recorded_mailbox(channel).await, Ok(false))
                {
                    continue;
                }
                if expired {
                    if let Some(host) = &host
                        && !producer::screen_at_rest(host).await
                    {
                        continue;
                    }
                    let Some(mut prompt) = pending.take() else {
                        continue;
                    };
                    let last = prompt.output.screen_inputs[0].saturating_add(1);
                    prompt.terminal = Some((last, RecordedTerminal::Refused));
                    if !matches!(watcher.post(&prompt, &mut shown).await, Ok(true)) {
                        return;
                    }
                    continue;
                }
                let Ok(turns) = survey(&watcher.root, channel) else {
                    return;
                };
                if turns
                    .iter()
                    .any(|s| !s.autonomous() && !s.sealed() && !s.is_terminal())
                {
                    continue;
                }
                let mut sent = HashSet::new();
                for state in turns {
                    if state.autonomous() && !state.is_terminal() {
                        continue;
                    }
                    let same = state.recorded_source().is_ok_and(|(seal, _)| {
                        matches!(seal.terminal, Terminal::Done { conversation: id, .. } if id == conversation)
                    });
                    if let Some(live) = state.live
                        && (same || live.execution_nonce == execution)
                    {
                        sent.extend(live.screen_inputs);
                    }
                }
                let source = (dest, execution, conversation);
                let read = Screen::typed((window.path.clone(), start), source, &sent);
                let Ok((end, split, prompts)) = read.await else {
                    return;
                };
                partial = split;
                for prompt in prompts {
                    if !matches!(watcher.post(&prompt, &mut shown).await, Ok(true)) {
                        return;
                    }
                    pending = prompt.terminal.is_none().then_some(prompt);
                }
                if pending.is_none() {
                    start = end;
                }
            }
        });
    }
}
