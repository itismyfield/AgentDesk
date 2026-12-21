//! The restart itself, under the channel's transition guard from capture to admission.
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::intent::{owner_takes, record, stored};
use super::recovery::{Restart, Step, advance, cancel};
use super::witness;
use crate::services::discord::SharedData;
use crate::services::discord::router::SessionTransitionCompletion;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::effort_intent::{Cut, Request};

/// Ends the channel's live TUI now and settles only the turn captured on it. A captured turn
/// gets one continuation on the same session; with none captured, nothing is owed.
pub(in crate::services::discord) async fn restart(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Restart {
    use super::super::tmux_recreate::{Relaunch, end_channel_tmux_keeping_session};
    use crate::services::discord::herdr_terminate::{capture_turn, settle_captured};
    // Declared before the guard: the owner is woken once the guard is released.
    let _completion = SessionTransitionCompletion::new(shared, channel);
    let Ok(_transition) = shared.session_transition_locks.acquire(channel).await else {
        return Restart::Kept("다른 세션 전환이 진행 중입니다".into());
    };
    let named = {
        let core = shared.core.lock().await;
        let session = core.sessions.get(&channel);
        session.and_then(|session| {
            let name = session.channel_name.as_deref()?;
            let tmux = provider.build_tmux_session_name(name);
            Some((tmux, session.session_id.clone()))
        })
    };
    let Some((tmux, native_session)) = named else {
        return Restart::NotRunning;
    };
    if !crate::services::tmux_diagnostics::tmux_session_has_live_pane(&tmux) {
        return Restart::NotRunning;
    }
    let Some(native_session) = native_session else {
        return Restart::Kept("이 채널의 세션 ID를 확인하지 못했습니다".into());
    };
    let turn = match capture_turn(shared, provider, channel).await {
        Ok(turn) => turn,
        Err(reason) => {
            return Restart::Kept(format!("진행 중인 턴을 특정하지 못했습니다({reason})"));
        }
    };
    // A continuation not yet submitted keeps its own episode; a running turn would be another one.
    let waiting = stored(shared, channel)
        .await
        .filter(|intent| intent.pending().is_some());
    if let Some(intent) = &waiting
        && (turn.is_some() || intent.native_session != native_session)
    {
        return Restart::Kept("앞선 재기동의 자동 이어하기가 아직 시작되지 않았습니다".into());
    }
    if (turn.is_some() || waiting.is_some()) && !owner_takes(shared, provider, channel).await {
        return Restart::Kept(
            "이 채널의 입력 경로는 진행 중 턴의 즉시 재기동을 지원하지 않습니다".into(),
        );
    }
    // Before anything ends, the cut turn's continuation and the process ending are stored, so a
    // server stopping at any later step still owes that continuation, or cancels it.
    let operation = match (&turn, waiting) {
        (Some(turn), _) => {
            let Some(episode) = turn.nonce() else {
                return Restart::Kept("진행 중인 턴의 식별자를 확인하지 못했습니다".into());
            };
            let operation = uuid::Uuid::new_v4().simple().to_string();
            let request = prepared(
                provider,
                channel,
                &tmux,
                (operation.as_str(), native_session.as_str(), episode),
            );
            if let Err(reason) = record(shared, channel, request).await {
                return Restart::Kept(format!(
                    "자동 이어하기를 미리 기록하지 못했습니다({reason})"
                ));
            }
            Some(operation)
        }
        (None, Some(intent)) => Some(intent.operation),
        (None, None) => None,
    };
    if turn.is_some() {
        // The watcher reads this death as a stop of ours, not as a crash to hand off.
        let record = crate::services::discord::record_turn_stop_tombstone;
        record(channel, Some(&tmux), "effort_restart").await;
    }
    let refused =
        match end_channel_tmux_keeping_session(shared, provider, channel, &tmux, "effort restart")
            .await
        {
            Relaunch::Relaunched => None,
            Relaunch::Refused(reason) => Some(reason),
            Relaunch::KillFailed | Relaunch::Deferred => Some("TUI를 종료하지 못했습니다".into()),
        };
    if let Some(reason) = refused {
        // The prepared continuation of a turn that keeps running is owed nothing.
        if turn.is_some()
            && let Some(operation) = &operation
        {
            cancel(shared, channel, operation).await;
        }
        return Restart::Kept(reason);
    }
    // The ended TUI's next launch reads the settings now saved; the pendings they answer are spent.
    super::super::control::consume_reflected(shared, provider, channel).await;
    if turn.is_some() {
        let settled = settle_captured(shared, provider, turn).await;
        tracing::info!(
            channel_id = channel.get(),
            ?settled,
            "effort restart settled its turn"
        );
    }
    let Some(operation) = operation else {
        return Restart::Restarted {
            continues: false,
            told: false,
        };
    };
    match advance(shared, provider, channel, &operation).await {
        Step::Admitted { told } => Restart::Restarted {
            continues: true,
            told,
        },
        Step::Admitting { told } => Restart::Admitting { told },
        Step::Unproven(reason) => Restart::Unfinished(format!(
            "옛 TUI의 종료 지점을 아직 기록하지 못했습니다({reason}). 기록되는 대로 이어갑니다"
        )),
        Step::Cancelled => Restart::Unfinished("자동 이어하기가 취소되었습니다".into()),
        Step::Refused(reason) => Restart::Unfinished(reason),
    }
}

/// The not-ready intent a restart stores before it ends `tmux`: the cut episode's ticket and the
/// process the pane last bound.
fn prepared(
    provider: &ProviderKind,
    channel: ChannelId,
    tmux: &str,
    (operation, native_session, episode): (&str, &str, &str),
) -> Request {
    let bound = witness::bound(provider, channel.get(), tmux);
    let bind_nonce = bound.ok().flatten().map(|bound| bound.nonce().to_string());
    Request {
        operation: operation.into(),
        native_session: native_session.into(),
        interrupted_episode: Some(episode.into()),
        desired_revision: chrono::Utc::now().timestamp_millis().max(0) as u64,
        ready: false,
        cut: Some(Cut {
            tmux: tmux.into(),
            bind_nonce,
            herdr: None,
        }),
    }
}
