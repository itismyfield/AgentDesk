use std::sync::Arc;

use crate::domain::ids::ChannelId;
use futures::FutureExt;

use super::super::channel_settings::{SettingOutcome::*, SettingResult, effort_saved};
use super::super::tui_passthrough::hosted_settings::Command;
use super::intent::{self, cancel_pending};
use super::recovery::Step;
use crate::services::discord::queue_io::resume_intent::{record_hosted, stored};
#[derive(Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum Restart {
    Restarted { continues: bool, told: bool },
    Admitting,
    Kept(String),
    Unfinished(String),
}

use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::domain::provider::ProviderKind;
use crate::services::codex::hosted_turn::restart_intent::live_source;
use crate::services::discord::queue_io::input_owner::restart_gate::Gate;
use crate::services::discord::session_termination::http_force::{
    Released, terminate_for_http_with_transition,
};
use crate::services::discord::session_termination::{OperatorTerminate, RetiredExclusion};
use crate::services::discord::{SharedData, turn_presence::supervisor::compact_pending};

type Target = super::super::restart::hosted::Target;

pub(in crate::services::discord) async fn notice(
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
        Err(reason) => return (Refused, format!("effort를 바꾸지 않았습니다: {reason}")),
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
            let applies = if pending.is_some() {
                "다음 글부터 적용됩니다."
            } else {
                "실행 중인 TUI가 없어 다음 기동부터 적용합니다."
            };
            let save = super::super::config::effort::update_channel_effort;
            return effort_saved(
                save(shared, token, channel, provider, level).await,
                level,
                applies,
            );
        }
    };
    let save = Save {
        order,
        token: token.to_string(),
        provider: provider.clone(),
        level,
    };
    let (restart, stored) = restart(shared, provider, channel, (*target, save), idle_only).await;
    let said = format!("effort 설정을 저장했습니다: `{level}`.");
    match (restart, stored) {
        (Restart::Kept(reason), _) => (
            Refused,
            format!("effort를 바꾸지 않았습니다: 지금은 재기동하지 못했습니다({reason})."),
        ),
        (restart, Some(Err(error))) => (
            Failed,
            format!(
                "기존 TUI는 종료했지만 effort 설정을 저장하지 못했습니다: {error}. 같은 세션은 이전 값으로 이어집니다.{}",
                match restart {
                    Restart::Restarted {
                        continues: true, ..
                    }
                    | Restart::Admitting => {
                        " 중단한 작업은 자동으로 이어갑니다."
                    }
                    _ => "",
                }
            ),
        ),
        (restart, _) => (Deferred, restart_notice(&said, provider, restart)),
    }
}

fn restart_notice(saved: &str, provider: &ProviderKind, restart: Restart) -> String {
    match restart {
        Restart::Restarted {
            continues: true,
            told: true,
        } => format!("{saved} 같은 세션으로 TUI를 지금 다시 시작합니다(맥락 유지)."),
        Restart::Restarted {
            continues: true,
            told: false,
        } => format!(
            "{saved} 같은 세션으로 TUI를 지금 다시 시작합니다(맥락 유지). 진행 중이던 작업은 중단했고, 재기동 뒤 자동으로 이어갑니다."
        ),
        Restart::Restarted {
            continues: false, ..
        } => format!(
            "{saved} 실행 중이던 TUI를 종료했고, 다음 입력부터 같은 세션에서 이 값으로 이어집니다(맥락 유지)."
        ),
        Restart::Admitting => format!(
            "{saved} 기존 TUI를 종료했습니다. 자동 이어하기 접수를 확인한 뒤 같은 세션으로 다시 시작합니다."
        ),
        Restart::Kept(reason) => format!(
            "{saved} 지금은 재기동하지 않았습니다: {reason}. {}",
            next_launch_notice(provider)
        ),
        Restart::Unfinished(reason) => format!(
            "{saved} TUI는 종료했지만 중단한 작업의 자동 이어하기를 접수하지 못했습니다: {reason}. 대기 중인 입력은 보존되며, 다음 입력부터 같은 세션에서 이어집니다."
        ),
    }
}

fn next_launch_notice(provider: &ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Codex => "다음 Codex TUI 기동부터 적용합니다.",
        _ => "다음 새 턴 시작 때 같은 세션으로 TUI를 재기동해 적용합니다(맥락 유지).",
    }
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
            return Err("현재 세션을 안전하게 확인할 수 없습니다".into());
        }
        Selected::Target(target) => target,
    };
    match target.record.state {
        HostedState::Retired => Ok(None),
        HostedState::Bound => Ok(Some(target)),
        _ => Err("세션이 아직 시작 중입니다. 시작이 끝난 뒤 다시 골라 주세요".into()),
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
    let Ok(gate) = Gate::begin(shared, channel, false) else {
        return (
            Restart::Kept("다른 재시작 요청을 처리하고 있습니다".into()),
            None,
        );
    };
    let kept = |reason: String| (Restart::Kept(reason), None);
    let expect =
        crate::services::discord::session_termination::restart_recovery::expected_for_restart;
    let expected = match expect(shared, &target.record, target.dispatch.clone()).await {
        Ok(expected) => expected,
        Err(result) => {
            return kept(format!(
                "기존 실행을 확인하지 못했습니다({})",
                result.outcome().1
            ));
        }
    };
    let native = match live_source(channel.get(), &target.record) {
        Ok((_, source)) => source.session_id,
        Err(reason) => return kept(format!("이어갈 세션을 특정하지 못했습니다({reason})")),
    };
    let capture = crate::services::discord::session_termination::capture_turn;
    let turn = match capture(shared, provider, channel).await {
        Ok(turn) => turn,
        Err(reason) => return kept(format!("진행 중인 턴을 특정하지 못했습니다({reason})")),
    };
    if idle_only && turn.is_some() {
        return kept("진행 중인 턴이 끝난 뒤 다시 시도해 주세요".into());
    }
    if stored(shared, channel)
        .await
        .is_some_and(|intent| intent.pending().is_some())
    {
        return kept("앞선 재기동의 자동 이어하기가 아직 시작되지 않았습니다".into());
    }
    if !intent::owner_takes(shared, provider, channel).await {
        return kept("이 채널의 입력 경로는 즉시 재기동을 지원하지 않습니다".into());
    }
    let transition = if idle_only {
        let Ok(guard) = shared.session_transition_locks.acquire(channel).await else {
            return kept("세션 전환 중입니다".into());
        };
        Some((shared.clone(), guard))
    } else {
        None
    };
    let episode = match &turn {
        Some(turn) => match turn.nonce() {
            Some(nonce) => Some(nonce.to_string()),
            None => return kept("진행 중인 턴의 식별자를 확인하지 못했습니다".into()),
        },
        None => None,
    };
    let operation = match record_hosted(shared, channel, &target.record, native, episode).await {
        Ok(operation) => operation,
        Err(reason) => {
            return kept(format!(
                "자동 이어하기를 미리 기록하지 못했습니다({reason})"
            ));
        }
    };
    let Some(registry) = shared.health_registry() else {
        cancel_pending(shared, channel, &operation).await;
        return kept("종료 경로를 사용할 수 없습니다".into());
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
            "기존 실행을 종료하지 못했습니다({})",
            result.outcome().1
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
            "옛 TUI의 종료 지점을 아직 기록하지 못했습니다({reason}). 기록되는 대로 이어갑니다"
        )),
        Step::Cancelled => Restart::Unfinished("자동 이어하기가 취소되었습니다".into()),
        Step::Refused(reason) => Restart::Unfinished(reason),
    };
    (restart, Some(saved))
}
