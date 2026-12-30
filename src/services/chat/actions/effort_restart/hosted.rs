use crate::services::chat::formatting::tool_markdown::command_reason;
use std::sync::Arc;

use crate::domain::ids::ChannelId;
use futures::FutureExt;

use super::super::channel_settings::{
    EFFORT_REFUSED, NEXT, SettingOutcome::*, SettingResult, effort_saved, notices,
};
use super::super::tui_passthrough::hosted_settings::Command;
use super::intent::{self, cancel_pending};
use super::recovery::Step;
use crate::services::chat::queue::resume_intent::{record_hosted, stored};
#[derive(Debug, PartialEq, Eq)]
pub(in crate::services::chat) enum Restart {
    Restarted { continues: bool, told: bool },
    Admitting,
    Kept(String),
    Unfinished(String),
}

use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue::input_owner::restart_gate::Gate;
use crate::services::chat::session_termination::http_force::{
    Released, terminate_for_http_with_transition,
};
use crate::services::chat::session_termination::{OperatorTerminate, RetiredExclusion};
use crate::services::chat::{SharedData, watch::supervisor::compact_pending};
use crate::services::codex::hosted_turn::restart_intent::live_source;

type Target = super::super::restart::hosted::Target;

pub(in crate::services::chat) async fn notice(
    shared: &Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    provider: &ProviderKind,
    level: &'static str,
    idle_only: bool,
) -> SettingResult {
    let order = Command::begin(shared, channel).await;
    let target = match live(shared, provider, channel).await {
        Ok(target) => target,
        Err(reason) => return (Refused, format!("{EFFORT_REFUSED} {reason}")),
    };
    {
        let settings = shared.settings.read().await;
        let current = settings.channel_effort_levels.get(&channel.to_string());
        let default = super::super::effort_capability::DEFAULT_EFFORT;
        if current.map_or(default, String::as_str) == level {
            return effort_saved(Ok(false), level, "");
        }
    }
    let target = match target {
        Some(target) if !compact_pending(channel.get(), &target.record.execution_nonce) => target,
        pending => {
            let save = super::super::config::effort::update_channel_effort;
            let result = save(shared, token, channel, provider, level).await;
            if pending.is_some() {
                return effort_saved(result, level, NEXT);
            }
            let next = notices::next_tui(provider);
            return effort_saved(result, level, &format!("실행 중인 TUI가 없어요. {next}"));
        }
    };
    let save = Save {
        order,
        token: token.to_string(),
        provider: provider.clone(),
        level,
    };
    let (restart, stored) = restart(shared, provider, channel, (*target, save), idle_only).await;
    let resume = " 중단한 작업은 자동으로 이어 가요.";
    let detail = match (restart, stored) {
        (Restart::Kept(reason), _) => {
            return (
                Refused,
                format!("{EFFORT_REFUSED} TUI를 다시 시작하지 못했어요. {reason}"),
            );
        }
        (restart, Some(Err(error))) => {
            let work = match restart {
                Restart::Restarted {
                    continues: true, ..
                }
                | Restart::Admitting => resume,
                _ => "",
            };
            let reason = command_reason(error);
            let reason = reason.trim_end_matches('.');
            return (
                Failed,
                format!(
                    "TUI를 종료했지만 추론 강도를 저장하지 못했어요. {reason}. 같은 세션에서 이전 값으로 이어 가요.{work}"
                ),
            );
        }
        (
            Restart::Restarted {
                continues: true,
                told,
            },
            _,
        ) => {
            let work = if told { "" } else { resume };
            format!("맥락을 유지한 채 같은 세션에서 지금 TUI를 다시 시작해요.{work}")
        }
        (Restart::Restarted { .. }, _) => {
            "TUI를 종료했어요. 맥락을 유지하고 다음 글부터 같은 세션에서 이 값으로 이어 가요."
                .into()
        }
        (Restart::Admitting, _) => {
            "TUI를 종료했어요. 자동 이어하기 접수를 확인한 뒤 같은 세션에서 다시 시작해요.".into()
        }
        (Restart::Unfinished(reason), _) => {
            let reason = reason.trim_end_matches('.');
            format!(
                "TUI를 종료했지만 중단한 작업의 자동 이어하기를 접수하지 못했어요. {reason}. 대기 중인 글은 보관했어요. 다음 글부터 같은 세션에서 이어 가요."
            )
        }
    };
    effort_saved(Ok(true), level, &detail)
}

async fn live(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<Box<Target>>, String> {
    use super::super::restart::hosted::{Selected, select};
    let target = match select(shared, provider, channel).await {
        Selected::Vacant => return Ok(None),
        Selected::External | Selected::Refused(_) | Selected::Unread => {
            return Err("현재 세션을 안전하게 확인할 수 없어요.".into());
        }
        Selected::Target(target) => target,
    };
    match target.record.state {
        HostedState::Retired => Ok(None),
        HostedState::Bound => Ok(Some(target)),
        _ => Err("세션을 시작하고 있어요. 시작한 뒤 다시 골라 주세요.".into()),
    }
}

struct Save {
    order: Command,
    token: String,
    provider: ProviderKind,
    level: &'static str,
}

struct Saved(Result<(), String>);
impl Released for Saved {}

async fn postlude(held: &RetiredExclusion, pool: sqlx::PgPool, save: Save) -> Saved {
    if let Err(error) = held.disconnect_session_keeping_provider(&pool).await {
        tracing::warn!(%error, "effort restart disconnect failed");
    }
    let Save {
        order,
        token,
        provider,
        level,
    } = save;
    let (shared, channel) = (&order.shared, order.channel);
    let update = super::super::config::effort::update_channel_effort;
    let saved = update(shared, &token, channel, &provider, level).await;
    super::super::control::consume_reflected(shared, &provider, channel).await;
    Saved(saved.map(drop).map_err(|error| error.to_string()))
}

async fn restart(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    (target, save): (Target, Save),
    idle_only: bool,
) -> (Restart, Option<Result<(), String>>) {
    let kept = |reason: String| (Restart::Kept(reason), None);
    let Ok(gate) = Gate::begin(shared, channel, false) else {
        return kept(notices::RESTART_BUSY.into());
    };
    let expect = crate::services::chat::session_termination::restart_recovery::expected_for_restart;
    let Ok(expected) = expect(shared, &target.record, target.dispatch.clone()).await else {
        return kept("채널의 현재 실행을 확인하지 못했어요.".into());
    };
    let Ok((_, source)) = live_source(channel.get(), &target.record) else {
        return kept("이어 갈 세션을 찾지 못했어요".into());
    };
    let native = source.session_id;
    let capture = crate::services::chat::session_termination::capture_turn;
    let Ok(turn) = capture(shared, provider, channel).await else {
        return kept("진행 중인 작업을 찾지 못했어요".into());
    };
    if idle_only && turn.is_some() {
        return kept("지금 답이 끝난 뒤 다시 시도해 주세요".into());
    }
    if stored(shared, channel)
        .await
        .is_some_and(|intent| intent.pending().is_some())
    {
        return kept("앞서 다시 시작한 작업이 아직 자동으로 이어지지 않았어요".into());
    }
    if !intent::owner_takes(shared, provider, channel).await {
        return kept("이 채널의 입력 방식으로는 바로 다시 시작할 수 없어요".into());
    }
    let transition = if idle_only {
        let Ok(guard) = shared.session_transition_locks.acquire(channel).await else {
            return kept("세션 전환 중이에요.".into());
        };
        Some((shared.clone(), guard))
    } else {
        None
    };
    let episode = match &turn {
        Some(turn) => match turn.nonce() {
            Some(nonce) => Some(nonce.to_string()),
            None => return kept("진행 중인 작업의 번호를 확인하지 못했어요".into()),
        },
        None => None,
    };
    let Ok(operation) = record_hosted(shared, channel, &target.record, native, episode).await
    else {
        return kept("자동 이어하기를 미리 기록하지 못했어요".into());
    };
    let Some(registry) = shared.health_registry() else {
        cancel_pending(shared, channel, &operation).await;
        return kept("종료 기능을 사용할 수 없어요".into());
    };
    let request = OperatorTerminate {
        session_key: target.key.clone(),
        execution_nonce: target.record.execution_nonce.clone(),
    };
    let pool = target.pool.clone();
    let ended = (request, expected);
    let (result, saved) = terminate_for_http_with_transition(
        registry.as_ref(),
        target.pool,
        ended,
        "effort_restart",
        transition,
        move |held| postlude(held, pool, save).boxed(),
    )
    .await;
    let Some(Saved(saved)) = saved else {
        cancel_pending(shared, channel, &operation).await;
        return kept(format!(
            "기존 실행을 종료하지 못했어요({})",
            command_reason(result.outcome().1)
        ));
    };
    drop(gate);
    if turn.is_none() {
        let done = Restart::Restarted {
            continues: false,
            told: false,
        };
        return (done, Some(saved));
    }
    let restart = match Step::advance(shared, provider, channel, &operation).await {
        Step::Admitted { told } => Restart::Restarted {
            continues: true,
            told,
        },
        Step::Admitting { .. } => Restart::Admitting,
        Step::Unproven(reason) => Restart::Unfinished(format!(
            "이전 TUI가 멈춘 곳을 아직 기록하지 못했어요({}). 기록되면 이어 가요",
            command_reason(reason)
        )),
        Step::Cancelled => Restart::Unfinished("자동 이어하기가 취소됐어요".into()),
        Step::Refused(reason) => Restart::Unfinished(command_reason(reason)),
    };
    (restart, Some(saved))
}
