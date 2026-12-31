use crate::services::agy_acp::{CLAUDE_CLI, dialect::Dialect};
use crate::services::chat::{SharedData, outbound::answer_port};
use crate::services::chat::{agy_delivery::recovery_ports::ChannelLeases, shared_state::ReplayIo};
use crate::services::provider::CancelToken;
use crate::services::{
    chat::agy_delivery::{
        autonomous, boot_recovery,
        projection::AgyProjection,
        recovery_ports::{observe_turn, recover_channels},
    },
    tui_o::cutover::{intake_route::relay_gate, with_boot_channels},
};
use adk_runtime::services::claude_command::ClaudeBinary;
use futures::FutureExt;
use poise::serenity_prelude::Http;
use std::sync::Arc;

impl answer_port::GatewayPort {
    pub fn replay_io(http: &Arc<Http>) -> ReplayIo {
        let (send, wake) = (http.clone(), http.clone());
        ReplayIo {
            send: Arc::new(move |channel, content| {
                let http = send.clone();
                Box::pin(async move {
                    crate::services::chat::http::send_notice(
                        &http,
                        channel,
                        content,
                        "결과 미확인",
                        None,
                    )
                    .await
                    .map(drop)
                    .map_err(
                        |error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) },
                    )
                })
            }),
            wake: Arc::new(move |shared, channel| wake_timer(&wake, shared, channel)),
        }
    }
}

pub fn wake_timer(http: &Arc<Http>, shared: &Arc<SharedData>, channel: u64) {
    if shared.restart.timer_woken.insert(channel, true).is_some() {
        return;
    }
    let (http, shared) = (http.clone(), shared.clone());
    tokio::spawn(async move {
        let woken = &shared.restart.timer_woken;
        while woken
            .remove_if_mut(&channel, |_, pending| !std::mem::take(pending))
            .is_none()
        {
            recover_pending(&http, &shared, Some(channel)).await;
        }
    });
}

pub async fn recover_pending(http: &Arc<Http>, shared: &Arc<SharedData>, only: Option<u64>) {
    let provider = &shared.provider;
    CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, resolution)| resolution));
    if Dialect::named(provider.as_str()).is_none()
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return;
    };
    let connect = answer_port::GatewayPort::for_agy_boot(http, pool, provider.as_str()).shared();
    for relay in recover_channels(shared, only, connect.clone()).await {
        let channel = relay.1.destination;
        let gate = with_boot_channels(|boot| relay_gate(boot?, provider.as_str(), channel));
        let Some(gate) = gate.filter(|_| !autonomous::watched(channel, relay.1.execution_nonce))
        else {
            continue;
        };
        let Some(port) = connect.clone().await else {
            return;
        };
        let lease = ChannelLeases::from_shared(shared.clone());
        let projection = AgyProjection(shared.clone());
        autonomous::watch(
            root.clone(),
            relay,
            gate,
            provider.as_str(),
            (port, lease, projection),
        );
    }
}

pub async fn adopt_restarted_turns(
    shared: &Arc<SharedData>,
    resume: Option<&Arc<Http>>,
) -> Vec<u64> {
    use crate::domain::ids::{ChannelId, UserId};
    use crate::services::chat::{
        bot_runtime::increment_global_active, mailbox_finish::mailbox_clear_recovery_marker,
        task_supervisor,
    };

    if Dialect::named(shared.provider.as_str()).is_none() {
        return Vec::new();
    }
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return Vec::new();
    };
    let scope = boot_recovery::RecoveryScope {
        root: &root,
        pool,
        provider: &shared.provider,
        token_hash: &shared.token_hash,
    };
    let executions = match boot_recovery::bound_executions(&scope).await {
        Ok(executions) => executions,
        Err(error) => {
            tracing::warn!(%error, "agy restarted turns could not be read");
            return Vec::new();
        }
    };
    let mut adopted = Vec::new();
    let owner = UserId::new(shared.settings.read().await.owner_user_id.unwrap_or(1));
    for (channel, execution, record, raw) in executions {
        let turn = match observe_turn(shared, channel).await {
            Ok(Some(turn)) if turn.restarted && turn.execution == execution => turn,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(channel, %error, "agy restarted turn could not be adopted");
                continue;
            }
        };
        if turn.recorded_end(&scope, record, raw).await {
            adopted.push(channel);
            continue;
        }
        let key = turn.lease.key;
        let cancel = CancelToken::from_persisted_turn_nonce(Some(key.nonce.to_string()));
        let channel = ChannelId::from(key.destination);
        let id = Some(key.id.into());
        let kickoff = shared
            .mailboxes
            .with_current_mailbox(channel, |mailbox| async move {
                mailbox.recovery_kickoff(Arc::new(cancel), owner, id).await
            })
            .await;
        if kickoff.activated_turn() {
            increment_global_active(shared, "agy_restarted_turn");
            mailbox_clear_recovery_marker(shared, channel).await;
            adopted.push(channel.get());
        }
    }
    let Some(http) = resume else {
        return adopted;
    };
    for channel in adopted.iter().copied() {
        let (http, shared) = (http.clone(), shared.clone());
        task_supervisor::spawn_observed("agy_resume_adopted_turn", async move {
            let Some(pool) = shared.pg_pool.as_ref() else {
                return;
            };
            let provider = shared.provider.as_str();
            let connect = answer_port::GatewayPort::for_agy_boot(&http, pool, provider);
            recover_channels(&shared, Some(channel), connect).await;
        });
    }
    adopted
}
