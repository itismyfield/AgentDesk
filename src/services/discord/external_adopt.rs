use adk_runtime::services::discord_http::admitted;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::{
    AutoArchiveDuration, Channel, ChannelId, ChannelType, CreateThread, EditThread, GuildChannel,
    Http,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::SharedData;
use super::adk_session::build_namespaced_session_key;
use super::session_runtime::{is_actual_thread_kind, timed_channel_read};
use super::shared_state::health_ports::RuntimeHealth;
use crate::db::dispatched_sessions::hosted_execution::external::{self, AdoptRefusal};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedOwner, HostedRecord, HostedState,
};
use crate::domain::provider::ProviderKind;
use crate::services::session_host::TerminationFence;
use crate::services::session_host::herdr::external_probe::ProbeRefusal;
use crate::services::session_host::herdr_gate::{HerdrGateRefusal, close_execution_fence};
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::store::thread_children::ChildStore;
use crate::services::tui_o::writer::host::{ChildStores, drained, process_readiness};
use crate::services::tui_o::{cutover, store};
use crate::services::tui_prompt_dedupe::{binding_events, withhold_herdr_execution};

const LOCK_WAIT: Duration = Duration::from_secs(5);
const DRAIN_WAIT: Duration = Duration::from_secs(20);
const UNBOUND: &str = "이 스레드와 외부 세션의 연결을 해제했습니다. 세션은 그대로 실행 중이며, 이 스레드의 입력은 더 이상 전달되지 않습니다. 다시 연결하려면 `agentdesk bind`를 실행하세요.";
const MOVED: &str = "외부 세션이 다른 대화로 바뀌어 이 스레드와의 연결을 해제했습니다. 세션은 그대로 실행 중입니다. 계속 쓰려면 `agentdesk bind`를 실행하세요.";

pub const EXTERNAL_OWNED_NOTICE: &str = "이 스레드는 외부 세션에 연결되어 있어 AgentDesk가 초기화·재시작·종료하지 않습니다. 연결을 끊으려면 운영자가 `agentdesk unbind <스레드 번호>`를 실행하세요.";

pub async fn external_owned(shared: &SharedData, channel: ChannelId) -> Result<bool, sqlx::Error> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(false);
    };
    match external::thread_is_external_pg(pool, &channel.to_string()).await {
        Err(_) if Box::pin(discord_reads_no_thread(shared, channel)).await => Ok(false),
        read => read,
    }
}

async fn discord_reads_no_thread(shared: &SharedData, channel: ChannelId) -> bool {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return false;
    };
    let read = timed_channel_read(&http, channel, "external_ownership");
    match tokio::time::timeout(LOCK_WAIT, read).await {
        Ok(Ok(Channel::Guild(gc))) => gc.id == channel && !is_actual_thread_kind(gc.kind),
        Ok(Ok(Channel::Private(dm))) => dm.id == channel,
        _ => false,
    }
}

pub async fn external_refusal(shared: &SharedData, channel: ChannelId) -> Option<&'static str> {
    match external_owned(shared, channel).await {
        Ok(false) => None,
        Ok(true) => Some(EXTERNAL_OWNED_NOTICE),
        Err(error) => {
            tracing::warn!(%channel, %error, "external ownership unreadable");
            Some(OWNERSHIP_UNREAD_NOTICE)
        }
    }
}

const OWNERSHIP_UNREAD_NOTICE: &str = "이 채널이 외부 세션에 연결되어 있는지 확인하지 못해 아무것도 바꾸지 않았습니다. 잠시 후 다시 시도하세요.";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptRequest {
    pub pid: u32,
    pub parent_channel_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
    pub detail: String,
}

impl Refusal {
    pub fn new(status: u16, code: &'static str, detail: impl ToString) -> Self {
        Self {
            status,
            code,
            detail: detail.to_string(),
        }
    }
}

impl From<ProbeRefusal> for Refusal {
    fn from(refusal: ProbeRefusal) -> Self {
        let status = match refusal {
            ProbeRefusal::ProviderUnsupported => 422,
            ProbeRefusal::EndpointUnknown => 404,
            _ => 409,
        };
        Self::new(status, refusal.code(), refusal)
    }
}

impl From<AdoptRefusal> for Refusal {
    fn from(refusal: AdoptRefusal) -> Self {
        Self::new(409, refusal.code(), refusal)
    }
}

fn unavailable(detail: impl ToString) -> Refusal {
    Refusal::new(503, "unavailable", detail)
}

fn named(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(super) struct Place {
    pub(super) shared: Arc<SharedData>,
    pub(super) http: Arc<Http>,
    pub(super) parent: GuildChannel,
    pub(super) thread: GuildChannel,
}

async fn guild_channel(http: &Arc<Http>, channel: ChannelId) -> Result<GuildChannel, Refusal> {
    admitted(channel.to_channel(http))
        .await
        .map_err(|error| Refusal::new(409, "channel_unreadable", error))?
        .guild()
        .filter(|read| read.id == channel)
        .ok_or_else(|| Refusal::new(409, "not_a_guild_channel", channel))
}

async fn place(
    health: &dyn RuntimeHealth,
    provider: &ProviderKind,
    parent: ChannelId,
    cwd: &std::path::Path,
) -> Result<Place, Refusal> {
    let unserved = |parent| Refusal::new(409, "parent_not_served", parent);
    let directory = cwd.file_name().unwrap_or_default();
    let shared = health
        .shared_for_provider_on_channel(provider, parent)
        .await
        .ok_or_else(|| unserved(parent))?;
    let http = shared
        .serenity_http_or_token_fallback()
        .ok_or_else(|| unavailable("the provider bot is not connected"))?;
    let parent = guild_channel(&http, parent).await?;
    if cutover::boot_snapshot().is_none_or(|snapshot| {
        !snapshot.tui_bound(parent.id.get()) || snapshot.configured_id().is_none()
    }) {
        return Err(unserved(parent.id));
    }
    if parent.kind != ChannelType::Text {
        return Err(Refusal::new(409, "parent_unsupported", parent.id));
    }
    let name = format!("{} {}", provider.as_str(), directory.to_string_lossy());
    let builder = CreateThread::new(name.chars().take(100).collect::<String>())
        .kind(ChannelType::PublicThread)
        .auto_archive_duration(AutoArchiveDuration::OneWeek);
    let thread = admitted(parent.id.create_thread(&http, builder))
        .await
        .map_err(|error| Refusal::new(502, "thread_create_failed", error))?;
    Ok(Place {
        shared,
        http,
        parent,
        thread,
    })
}

impl Place {
    async fn unused_here(&self) -> bool {
        let thread = self.thread.id;
        let id = thread.get();
        super::settings::direct_role_binding(thread, None).is_none()
            && crate::config::runtime_root().is_some_and(|root| store::no_channel_store(&root, id))
            && binding_events::binding_events_since(id, 0).is_ok_and(|events| events.is_empty())
            && !process_readiness().is_hosted(id)
            && !super::mailbox_probe::settlement_holds_turn_or_unreadable(&self.shared, thread)
                .await
            && match self.shared.mailbox_peek(thread) {
                Some(mailbox) => mailbox.try_snapshot().await.is_ok_and(|s| {
                    s.cancel_token.is_none()
                        && s.pending_user_dispatch.is_none()
                        && s.intervention_queue.is_empty()
                        && s.v2_queue.is_none_or(|(depth, held)| depth == 0 && !held)
                }),
                None => true,
            }
    }

    pub(super) async fn usable(&self) -> Result<(), AdoptRefusal> {
        let deadline = tokio::time::Instant::now() + LOCK_WAIT;
        let read = guild_channel(&self.http, self.thread.id);
        let thread = match tokio::time::timeout_at(deadline, read).await {
            Ok(Ok(thread)) => thread,
            _ => return Err(AdoptRefusal::ThreadUnreadable),
        };
        if !matches!(
            thread.kind,
            ChannelType::PublicThread | ChannelType::PrivateThread
        ) || VerifiedSurface::checked_parent(&thread) != Some(self.parent.id.get())
        {
            return Err(AdoptRefusal::NotAThread);
        }
        if thread
            .thread_metadata
            .is_none_or(|state| state.archived || state.locked)
        {
            return Err(AdoptRefusal::ThreadClosed);
        }
        match tokio::time::timeout_at(deadline, self.unused_here()).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(AdoptRefusal::ThreadHasOutput),
            Err(_) => Err(AdoptRefusal::ThreadUnreadable),
        }
    }

    async fn discard(self) {
        let archived = EditThread::new().archived(true).locked(true);
        if let Err(error) = admitted(self.thread.id.edit_thread(&self.http, archived)).await {
            tracing::warn!(thread = %self.thread.id, %error, "unused adoption thread not archived");
        }
    }
}

pub mod binding;

pub(super) fn destination(
    place: &Place,
    provider: &ProviderKind,
) -> Result<(String, HostedOwner), Refusal> {
    let thread = place.thread.id;
    let basis = super::session_runtime::synthetic_thread_channel_name(&place.parent.name, thread);
    let session_key = build_namespaced_session_key(
        &place.shared.token_hash,
        provider,
        &provider.build_tmux_session_name(&basis),
    );
    let owner =
        crate::services::turn_host::expected_owner(provider, thread.get(), Some(&session_key))
            .ok_or_else(|| unavailable("this node has no runtime identity"))?;
    Ok((session_key, owner))
}

pub async fn adopt(
    health: &dyn RuntimeHealth,
    pool: &PgPool,
    request: AdoptRequest,
) -> Result<Value, Refusal> {
    binding::bind(health, pool, request).await
}

pub async fn list(pool: &PgPool) -> Result<Value, Refusal> {
    let bindings: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM external_threads e WHERE bind_state IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(unavailable)?;
    Ok(json!({ "ok": true, "bindings": bindings }))
}

struct ClosingInput(Option<TerminationFence>);

impl Drop for ClosingInput {
    fn drop(&mut self) {
        if let Some(fence) = &self.0 {
            fence.reopen();
        }
    }
}

async fn close_input(record: &HostedExecution) -> Result<ClosingInput, Refusal> {
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    loop {
        match close_execution_fence(record) {
            Ok(fence) => return Ok(ClosingInput(Some(fence))),
            Err(HerdrGateRefusal::MutationBusy) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(refusal) => {
                return Err(Refusal::new(409, "input_in_flight", format!("{refusal:?}")));
            }
        }
    }
}

pub async fn settle_ended(shared: &Arc<SharedData>, pool: &PgPool, provider: &ProviderKind) {
    let lock_idle = move |channel| async move {
        let transition = shared.session_transition_locks.lock(channel).lock_owned();
        let guard = tokio::time::timeout(LOCK_WAIT, transition).await.ok()?;
        if super::mailbox_probe::mailbox_has_active_turn_or_unreachable(shared, channel).await
            || super::mailbox_probe::settlement_holds_turn_or_unreadable(shared, channel).await
        {
            return None;
        }
        Some(guard)
    };
    binding::settle(pool, provider, &shared.token_hash, lock_idle).await;
}
