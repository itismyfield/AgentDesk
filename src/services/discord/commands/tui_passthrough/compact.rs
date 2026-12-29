use std::sync::Arc;

use super::super::channel_settings::notices::*;
use super::hosted_settings;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderCompactionAdapter as Compact;
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::input::compact::Outcome;
use crate::services::discord::SharedData;
use crate::services::discord::turn_presence::supervisor::expect_compact_end;
use crate::services::session_host::host_decision::HostDecision;
use crate::services::session_host::hosted_run;
use crate::services::turn_orchestrator::{
    HeadlessTurnStartError, HeadlessTurnStartOutcome, HeadlessTurnStartStatus,
};

pub fn relay_notice(result: Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>) -> String {
    match result {
        Ok(turn) if turn.status == HeadlessTurnStartStatus::Started => {
            "대화를 줄이는 중이에요.".into()
        }
        Err(HeadlessTurnStartError::Conflict(_)) => BUSY.into(),
        _ => "/compact를 시작하지 못했어요. 줄일 대화가 아직 없거나 세션이 준비되지 않았어요. 메시지를 먼저 보내 대화를 시작한 뒤 다시 시도해 주세요.".into(),
    }
}

const BUSY: &str = "지금은 /compact를 보낼 수 없어요. 현재 작업이 끝난 뒤 다시 시도해 주세요.";

#[derive(PartialEq, Eq)]
pub struct Approved {
    provider: ProviderKind,
    native: Option<String>,
    record: HostedExecution,
}

pub async fn prepare(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> Result<Approved, String> {
    let host = super::super::super::admin_host_guard::host_decision_of;
    let (key, node) = match host(shared, provider, channel.get()).await {
        HostDecision::Hosted {
            endpoint_key,
            execution_node,
        } => (endpoint_key, execution_node),
        HostDecision::Unconfigured => return Err(live_session_required_notice(provider)),
        HostDecision::Hold(reason) => return Err(reason.to_string()),
    };
    let (record, owned, native) =
        hosted_settings::target_at(shared, provider, channel, Some((&key, &node))).await?;
    if owned != logical {
        return Err("채널의 현재 세션이 바뀌었습니다".into());
    }
    Ok(Approved {
        provider: provider.clone(),
        native,
        record,
    })
}

impl Approved {
    pub async fn send(self, order: hosted_settings::Command) -> Outcome {
        tokio::task::spawn_blocking(move || {
            let (shared, channel) = (&order.shared, order.channel);
            let runtime = tokio::runtime::Handle::current();
            let claude = match self.provider.session_feature(|f| f.compact) {
                Ok(Compact::ClaudeEnvironment) => true,
                Ok(Compact::CodexCli) => false,
                Ok(Compact::AgyRecorded) => {
                    return Outcome::Refused("이 세션은 TUI에서 압축하지 않습니다.".into());
                }
                Err(reason) => return Outcome::Refused(reason.into()),
            };
            let Some(run) = hosted_run::of(&self.record) else {
                return Outcome::Refused("세션의 실행 컴퓨터를 확인하지 못했어요".into());
            };
            let logical = self.record.owner.logical_key.clone();
            let original = std::cell::RefCell::new(self);
            let sent_at = std::cell::Cell::new(chrono::Utc::now());
            let sent = run.compact(claude, &logical, &|| {
                let mut pinned = original.borrow_mut();
                let now = runtime
                    .block_on(prepare(shared, &pinned.provider, channel, &logical))
                    .ok()?;
                if pinned.record.state == HostedState::Pending {
                    pinned.record.state = now.record.state;
                }
                if pinned.native.is_none() {
                    pinned.native.clone_from(&now.native);
                }
                sent_at.set(chrono::Utc::now());
                (*pinned == now)
                    .then_some(now.record.state == HostedState::Bound && now.native.is_some())
            });
            if sent == Outcome::Sent {
                expect_compact_end(channel.get(), sent_at.get());
            }
            drop(order);
            sent
        })
        .await
        .unwrap_or_else(|error| Outcome::Indeterminate(error.to_string()))
    }
}

pub async fn notice(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> String {
    let order = hosted_settings::Command::begin(shared, channel).await;
    let name = COMPACT;
    let approved = match prepare(shared, provider, channel, logical).await {
        Ok(approved) => approved,
        Err(reason) => return format!("{name}를 전달하지 않았어요. {reason}"),
    };
    match approved.send(order).await {
        Outcome::Sent => "압축을 시작했어요.".into(),
        Outcome::TimedOut => prompt_ready_timeout_notice(provider),
        Outcome::Cancelled => {
            format!("{name} 전달이 취소됐습니다. 다른 stop/restart/reset이 먼저 들어온 상태입니다.")
        }
        Outcome::Refused(reason) => format!("{name}를 전달하지 않았어요. {reason}"),
        Outcome::Indeterminate(reason) => {
            tracing::warn!(channel_id = channel.get(), %logical, provider = provider.as_str(), %reason, "compact result unknown");
            format!("{name} 전달 결과를 확인하지 못했습니다. 자동 재전송 없이 종료했습니다.")
        }
    }
}
