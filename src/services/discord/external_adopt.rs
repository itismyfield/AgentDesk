use adk_runtime::services::discord_http::admitted;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::{
    AutoArchiveDuration, Channel, ChannelId, ChannelType, CreateThread, EditThread, GuildChannel,
    Http,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use super::SharedData;
use super::adk_session::build_namespaced_session_key;
use super::recovery_engine::herdr_reader::first_input_waits;
use super::session_runtime::{is_actual_thread_kind, timed_channel_read};
use super::shared_state::health_ports::RuntimeHealth;
use crate::db::dispatched_sessions::hosted_execution::external::{self, AdoptRefusal, AdoptRow};
use crate::db::dispatched_sessions::hosted_execution::{
    ExternalAdoption, HOSTED_EXECUTION_SCHEMA, HostedExecution, HostedObservation, HostedOwner,
    HostedOwnership, HostedRecord, HostedState, SourceRef,
};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::cluster::intake_router_hook::owner_record::plan::retire_external;
use crate::services::session_host::adopted::AdoptedStanding;
use crate::services::session_host::herdr::external_probe::{
    ExternalSession, ExternalTarget, ProbeRefusal, find_external,
};
use crate::services::session_host::herdr_gate::{HerdrGateRefusal, close_execution_fence};
use crate::services::session_host::policy::permit::LaunchAdmissionGrant;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::session_host::{TerminationFence, adopted, herdr_endpoints, registry};
use crate::services::tui_o::store::thread_children::ChildStore;
use crate::services::tui_o::writer::host::{ChildStores, drained, process_readiness};
use crate::services::tui_o::{cutover, store};
use crate::services::tui_prompt_dedupe::{binding_events, withhold_herdr_execution};

const LOCK_WAIT: Duration = Duration::from_secs(5);
const DRAIN_WAIT: Duration = Duration::from_secs(20);
const UNBOUND: &str = "이 스레드와 외부 세션의 연결을 해제했습니다. 세션은 그대로 실행 중이며, 이 스레드의 입력은 더 이상 전달되지 않습니다. 다시 연결하려면 새 스레드에 입양하세요.";
const MOVED: &str = "외부 세션이 다른 대화로 바뀌어 이 스레드와의 연결을 해제했습니다. 세션은 그대로 실행 중입니다. 계속 쓰려면 새 스레드에 다시 입양하세요.";
const ENDED: &str = "외부 세션이 끝나 이 스레드와의 연결을 해제했습니다. 이 스레드의 입력은 더 이상 전달되지 않습니다. 새 세션은 새 스레드에 입양하세요.";

pub const EXTERNAL_OWNED_NOTICE: &str = "이 스레드는 외부 세션에 연결되어 있어 AgentDesk가 초기화·재시작·종료하지 않습니다. 연결을 끊으려면 운영자가 `agentdesk herdr unbind`를 실행하세요.";

pub async fn external_owned(shared: &SharedData, channel: ChannelId) -> Result<bool, sqlx::Error> {
    if adopted::by_channel(channel.get()).is_some() {
        return Ok(true);
    }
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

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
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
            ProbeRefusal::ServerUnavailable(_) | ProbeRefusal::PolicyUnread => 503,
            ProbeRefusal::EndpointUnknown | ProbeRefusal::PaneMissing => 404,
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

enum Destination {
    Thread(ChannelId),
    Parent(ChannelId),
}

impl AdoptRequest {
    fn target(&self) -> Result<ExternalTarget<'_>, Refusal> {
        match (named(&self.pane_id), named(&self.session_id)) {
            (Some(pane), None) => Ok(ExternalTarget::Pane(pane)),
            (None, Some(session)) => Ok(ExternalTarget::Session(session)),
            _ => Err(Refusal::new(
                400,
                "bad_request",
                "name one of pane_id and session_id",
            )),
        }
    }

    fn destination(&self) -> Result<Destination, Refusal> {
        let id = |raw: &str| {
            raw.parse()
                .ok()
                .filter(|id| *id != 0)
                .map(ChannelId::new)
                .ok_or_else(|| Refusal::new(400, "bad_request", "invalid channel id"))
        };
        match (named(&self.thread_id), named(&self.parent_channel_id)) {
            (Some(thread), None) if named(&self.name).is_none() => {
                id(thread).map(Destination::Thread)
            }
            (None, Some(parent)) => id(parent).map(Destination::Parent),
            _ => Err(Refusal::new(
                400,
                "bad_request",
                "name an unused thread_id, or a parent_channel_id with an optional name",
            )),
        }
    }

    pub fn check(&self) -> Result<(), Refusal> {
        self.target()?;
        self.destination().map(drop)
    }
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
    pub(super) created: bool,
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
    request: &AdoptRequest,
    cwd: &std::path::Path,
) -> Result<Place, Refusal> {
    let unserved = |parent| Refusal::new(409, "parent_not_served", parent);
    let (existing, parent) = match request.destination()? {
        Destination::Parent(parent) => (None, parent),
        Destination::Thread(thread) => {
            let http = health
                .provider_bot_http(provider.as_str())
                .await
                .ok_or_else(|| unavailable("no provider bot runs on this node"))?;
            let read = guild_channel(&http, thread).await?;
            let parent = VerifiedSurface::checked_parent(&read)
                .ok_or_else(|| Refusal::new(409, "not_a_thread", thread))?;
            (Some(read), ChannelId::new(parent))
        }
    };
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
    if let Some(thread) = existing {
        return Ok(Place {
            shared,
            http,
            parent,
            thread,
            created: false,
        });
    }
    if parent.kind != ChannelType::Text {
        return Err(Refusal::new(409, "parent_unsupported", parent.id));
    }
    let directory = cwd.file_name().unwrap_or_default();
    let name = named(&request.name).map_or_else(
        || format!("{} {}", provider.as_str(), directory.to_string_lossy()),
        str::to_owned,
    );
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
        created: true,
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

    async fn usable(&self) -> Result<(), AdoptRefusal> {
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
        if self.created {
            let archived = EditThread::new().archived(true).locked(true);
            if let Err(error) = admitted(self.thread.id.edit_thread(&self.http, archived)).await {
                tracing::warn!(thread = %self.thread.id, %error, "unused adoption thread not archived");
            }
        }
    }
}

pub mod binding;

pub(super) fn destination(
    place: &Place,
    provider: &ProviderKind,
) -> Result<(String, String, HostedOwner), Refusal> {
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
    Ok((basis, session_key, owner))
}

fn adoption_record(
    place: &Place,
    session: &ExternalSession,
    nonce: &str,
) -> Result<(String, HostedExecution), Refusal> {
    let (basis, session_key, owner) = destination(place, &session.provider)?;
    let provider = &session.provider;
    let sid = &session.provider_session_id;
    let pin = |sid: &str, path: &std::path::Path| {
        adopted::pin_transcript(sid, path)
            .map_err(|error| Refusal::new(409, "transcript_unreadable", error))
    };
    let children = adopted::child_transcripts(provider.as_str(), sid, &session.transcript)
        .map_err(|error| Refusal::new(409, "children_unreadable", error))?
        .iter()
        .map(|(agent, path)| pin(agent, path))
        .collect::<Result<_, _>>()?;
    let parent = pin(sid, &session.transcript)?;
    let transcript_path = session.transcript.to_string_lossy().into_owned();
    let record = HostedExecution {
        ownership: HostedOwnership::ExternalOwned(Box::new(ExternalAdoption {
            provider_session_id: session.provider_session_id.clone(),
            transcript_path: transcript_path.clone(),
            parent,
            children,
            server_identity: session.witness.identity_text(),
            owner_generation: 1,
            parent_channel_id: place.parent.id.to_string(),
            channel_name: basis,
            cwd: session.cwd.to_string_lossy().into_owned(),
        })),
        launch: None,
        schema: HOSTED_EXECUTION_SCHEMA,
        state: HostedState::Bound,
        execution_nonce: nonce.to_owned(),
        location: Some(session.location.clone()),
        expected: Some(session.expected.clone()),
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.to_owned(),
            initial_source: Some(transcript_path),
            baseline_event_seq: None,
        },
        owner,
    };
    Ok((session_key, record))
}

pub async fn adopt(
    health: &dyn RuntimeHealth,
    pool: &PgPool,
    request: AdoptRequest,
) -> Result<Value, Refusal> {
    if let Some(pid) = request.pid {
        return binding::bind(health, pool, pid, request).await;
    }
    request.check()?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let (asked, probing) = (request.clone(), nonce.clone());
    let session = tokio::task::spawn_blocking(move || {
        let panes = herdr_endpoints();
        find_external(panes, named(&asked.endpoint), asked.target()?, &probing)
            .map_err(Refusal::from)
    })
    .await
    .map_err(unavailable)??;
    let grant = session.admitted(herdr_endpoints(), &nonce).await?;
    let place = place(health, &session.provider, &request, &session.cwd).await?;
    let committed = match commit(pool, &place, &session, &nonce, grant).await {
        Ok(record) => record,
        Err(refusal) => {
            if refusal.code != "commit_unknown" {
                place.discard().await;
            }
            return Err(refusal);
        }
    };
    let connected = connect(&place.shared, pool, &session.provider, &committed).await;
    Ok(json!({
        "ok": true,
        "connected": connected,
        "adoption": summary(&committed),
    }))
}

pub(super) async fn commit(
    pool: &PgPool,
    place: &Place,
    session: &ExternalSession,
    nonce: &str,
    grant: Option<LaunchAdmissionGrant>,
) -> Result<HostedExecution, Refusal> {
    let (session_key, record) = adoption_record(place, session, nonce)?;
    let row = AdoptRow {
        session_key: &session_key,
        agent_id: None,
        cwd: &session.cwd.to_string_lossy(),
        record: &record,
    };
    let admitted = async {
        place.usable().await?;
        let Some(grant) = grant else {
            return Ok(());
        };
        let host = herdr_endpoints()
            .launch_host()
            .ok_or(AdoptRefusal::AdmissionUnstored)?;
        host.keep_grant(grant).await.map_err(|error| {
            tracing::warn!(%error, "adoption grant not stored");
            AdoptRefusal::AdmissionUnstored
        })
    };
    match external::adopt_external_pg(pool, row, admitted).await {
        Ok(Ok(_)) => Ok(record),
        Ok(Err(refusal)) => Err(refusal.into()),
        Err(error) => {
            match external::load_external_by_thread_pg(pool, &record.owner.channel_id).await {
                Ok(Some(row)) if row.record == HostedRecord::Known(Box::new(record.clone())) => {
                    Ok(record)
                }
                Ok(_) => Err(unavailable(error)),
                Err(_) => Err(Refusal::new(503, "commit_unknown", error)),
            }
        }
    }
}

async fn connect(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    provider: &ProviderKind,
    record: &HostedExecution,
) -> bool {
    let kind = match provider {
        ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
        _ => RuntimeHandoffKind::CodexTui,
    };
    adopted::register(record.clone(), registry::adopted_pane, pool);
    let selected = cutover::boot_snapshot()
        .is_some_and(|snapshot| snapshot.adopt_external_thread(record, kind));
    let Some(channel) = channel_of(record).filter(|_| selected) else {
        return false;
    };
    !first_input_waits(shared, provider, channel).await
}

fn channel_of(record: &HostedExecution) -> Option<ChannelId> {
    let id = record.owner.channel_id.parse().ok()?;
    (id != 0).then(|| ChannelId::new(id))
}

fn summary(record: &HostedExecution) -> Value {
    let location = record.location.as_ref();
    let adoption = record.external();
    json!({
        "thread_id": record.owner.channel_id,
        "parent_channel_id": adoption.map(|adoption| &adoption.parent_channel_id),
        "provider": record.owner.provider,
        "session_id": adoption.map(|adoption| &adoption.provider_session_id),
        "node": location.map(|location| &location.execution_node),
        "host": location.map(|location| &location.host),
        "endpoint": location.map(|location| &location.endpoint_config_key),
        "pane_id": location.map(|location| &location.pane_id),
        "state": record.state,
        "execution_nonce": record.execution_nonce,
    })
}

pub async fn list(pool: &PgPool) -> Result<Value, Refusal> {
    let rows = external::list_external_pg(pool, &["bound", "retired"])
        .await
        .map_err(unavailable)?;
    let adoptions: Vec<_> = rows
        .iter()
        .filter_map(|row| known(row).map(summary))
        .collect();
    let bindings: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM external_threads e WHERE bind_state IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(unavailable)?;
    Ok(json!({ "ok": true, "adoptions": adoptions,"bindings":bindings }))
}

fn known(row: &HostedObservation) -> Option<&HostedExecution> {
    match &row.record {
        HostedRecord::Known(record) => Some(record),
        _ => None,
    }
}

pub async fn adopted_row(
    pool: &PgPool,
    thread: ChannelId,
) -> Result<(HostedObservation, HostedExecution), Refusal> {
    let row = external::load_external_by_thread_pg(pool, &thread.to_string())
        .await
        .map_err(unavailable)?
        .ok_or_else(|| Refusal::new(404, "not_adopted", thread))?;
    let record = known(&row)
        .cloned()
        .ok_or_else(|| Refusal::new(409, "record_unreadable", thread))?;
    Ok((row, record))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnbindCause {
    Operator,
    Ended,
    Moved,
}

impl UnbindCause {
    fn notice(self) -> &'static str {
        match self {
            Self::Operator => UNBOUND,
            Self::Ended => ENDED,
            Self::Moved => MOVED,
        }
    }

    fn drain_wait(self) -> Duration {
        match self {
            Self::Operator => DRAIN_WAIT,
            Self::Ended | Self::Moved => LOCK_WAIT,
        }
    }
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

pub async fn unbind(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    thread: ChannelId,
    cause: UnbindCause,
) -> Result<Value, Refusal> {
    let transition = shared.session_transition_locks.lock(thread).lock_owned();
    let _transition = tokio::time::timeout(LOCK_WAIT, transition)
        .await
        .map_err(|_| Refusal::new(409, "transition_busy", thread))?;
    let (row, record) = adopted_row(pool, thread).await?;
    if record.state == HostedState::Retired {
        return Ok(json!({ "ok": true, "already": true, "adoption": summary(&record) }));
    }
    if super::mailbox_ops::mailbox_snapshot(shared, thread)
        .await
        .cancel_token
        .is_some()
    {
        return Err(Refusal::new(
            409,
            "turn_in_progress",
            "stop the thread's turn first",
        ));
    }
    let nonce = record.execution_nonce.as_str();
    let mut closing = close_input(&record).await?;
    drained(thread.get(), cause.drain_wait())
        .await
        .map_err(|error| Refusal::new(409, "output_not_settled", error))?;
    let pinned = ChildStores
        .pin(thread.get())
        .ok_or_else(|| Refusal::new(409, "output_not_settled", "no writer hosts the thread"))?;
    let retire = async {
        match retire_external(pool, &row, nonce, cause.notice()).await? {
            true => Ok(false),
            false => Err("the adoption changed while it was unbound".to_owned()),
        }
    };
    let retired = ChildStores.retire(pinned, Box::pin(retire)).await;
    let settled = match (retired, adopted_row(pool, thread).await) {
        (_, Ok((_, now))) if now.state == HostedState::Retired => now,
        (Err(error), _) => return Err(Refusal::new(409, "output_not_settled", error)),
        (Ok(()), Err(refusal)) => return Err(refusal),
        (Ok(()), Ok(_)) => return Err(unavailable("the retirement is not visible")),
    };
    closing.0.take();
    withhold_herdr_execution(&record.owner.logical_key, Some(nonce));
    adopted::forget(nonce);
    Ok(json!({ "ok": true, "adoption": summary(&settled) }))
}

pub async fn unbind_offline(pool: &PgPool, thread: ChannelId) -> Result<Value, Refusal> {
    let (row, record) = adopted_row(pool, thread).await?;
    let nonce = record.execution_nonce.as_str();
    if record.state != HostedState::Retired
        && !retire_external(pool, &row, nonce, UNBOUND)
            .await
            .map_err(unavailable)?
    {
        return Err(Refusal::new(409, "adoption_changed", thread));
    }
    adopted::forget(nonce);
    let (_, settled) = adopted_row(pool, thread).await?;
    Ok(json!({ "ok": true, "forced": true, "adoption": summary(&settled) }))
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
    for held in adopted::of_bot(provider.as_str(), &shared.token_hash) {
        let Some(channel) = channel_of(&held) else {
            continue;
        };
        let Ok((_, record)) = adopted_row(pool, channel).await else {
            continue;
        };
        if record.state != HostedState::Bound || record.execution_nonce != held.execution_nonce {
            continue;
        }
        let cause = match adopted::standing(&record).await {
            Ok(AdoptedStanding::Ended) => UnbindCause::Ended,
            Ok(AdoptedStanding::Moved) => UnbindCause::Moved,
            Ok(AdoptedStanding::Live) | Err(_) => continue,
        };
        if let Err(refusal) = unbind(shared, pool, channel, cause).await {
            tracing::warn!(%channel, ?cause, ?refusal, "adopted session not released yet");
        }
    }
}
