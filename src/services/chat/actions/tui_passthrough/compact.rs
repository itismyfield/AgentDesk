use std::sync::Arc;

use super::channel_settings::notices::*;
use super::tui_hosted_settings;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedState};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderCompactionAdapter as Compact;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::watch::supervisor::expect_compact_end;
use crate::services::claude_tui::input::compact::Outcome;
use crate::services::session_host::host_decision::HostDecision;
use crate::services::session_host::hosted_run;
use crate::services::turn_orchestrator::{
    HeadlessTurnStartError, HeadlessTurnStartOutcome, HeadlessTurnStartStatus,
};

pub fn relay_notice(result: Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>) -> String {
    match result {
        Ok(turn) if turn.status == HeadlessTurnStartStatus::Started => COMPACT_STARTED.into(),
        Err(HeadlessTurnStartError::Conflict(_)) => compact_busy(""),
        _ => "/compact 시작 실패 · 압축할 대화가 없거나 세션이 준비되지 않았어요. 글로 대화를 시작한 뒤 다시 시도해 주세요.".into(),
    }
}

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
    let host = crate::services::chat::admin_host_guard::host_decision_of;
    let (key, node) = match host(shared, provider, channel.get()).await {
        HostDecision::Hosted {
            endpoint_key,
            execution_node,
        } => (endpoint_key, execution_node),
        HostDecision::Unconfigured => return Err(live_session_required_notice(provider)),
        HostDecision::Hold(reason) => return Err(reason.to_string()),
    };
    let (record, owned, native) =
        tui_hosted_settings::target_at(shared, provider, channel, Some((&key, &node))).await?;
    if owned != logical {
        return Err(SESSION_CHANGED.into());
    }
    Ok(Approved {
        provider: provider.clone(),
        native,
        record,
    })
}

impl Approved {
    pub async fn send(self, order: tui_hosted_settings::Command) -> Outcome {
        tokio::task::spawn_blocking(move || {
            let (shared, channel) = (&order.shared, order.channel);
            let runtime = tokio::runtime::Handle::current();
            let claude = match self.provider.session_feature(|f| f.compact) {
                Ok(Compact::ClaudeEnvironment) => true,
                Ok(Compact::CodexCli) => false,
                Ok(Compact::AgyRecorded) => {
                    return Outcome::Refused("이 세션의 TUI에서는 /compact를 쓸 수 없어요.".into());
                }
                Err(reason) => return Outcome::Refused(reason.into()),
            };
            let Some(run) = hosted_run::of(&self.record) else {
                return Outcome::Refused(NO_HOST.into());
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
    let order = tui_hosted_settings::Command::begin(shared, channel).await;
    let approved = match prepare(shared, provider, channel, logical).await {
        Ok(approved) => approved,
        Err(reason) => return compact_refused(&reason),
    };
    match approved.send(order).await {
        Outcome::Sent => COMPACT_STARTED.into(),
        Outcome::TimedOut => prompt_ready_timeout_notice(provider),
        Outcome::Cancelled => {
            "다른 중지·다시 시작·초기화 요청이 앞서 /compact 전달이 취소됐어요.".into()
        }
        Outcome::Refused(reason) => compact_refused(&reason),
        Outcome::Indeterminate(reason) => {
            tracing::warn!(channel_id = channel.get(), %logical, provider = provider.as_str(), %reason, "compact result unknown");
            "/compact가 전달됐는지 확인하지 못했어요. 자동으로 다시 보내지 않아요. 작업 상태를 확인해 주세요.".into()
        }
    }
}
