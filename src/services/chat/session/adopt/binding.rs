use super::*;
use crate::db::postgres::shared_config::Setting;
use crate::services::agy_acp::relay::launch::Screen;
use crate::services::channel_roles;
use crate::services::chat::agy_delivery::{Plan, autonomous};
use crate::services::chat::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
use crate::services::chat::shared_state::ChannelOwners;
use crate::services::cluster::intake_router_hook::owner_record::plan;
use crate::services::session_host::{
    hosted::external_probe,
    thread_host::{self, PolicyHost},
};
use sqlx::PgExecutor;
use std::io;
use std::path::{Path, PathBuf};

async fn blocking<T: Send + 'static, E: Send + 'static>(
    read: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<Result<T, E>, Refusal> {
    tokio::task::spawn_blocking(read).await.map_err(unavailable)
}

pub(in crate::services::chat) async fn state(
    pool: &PgPool,
    thread: u64,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT bind_state FROM external_threads WHERE thread_id=$1 AND bind_state IS NOT NULL",
    )
    .bind(thread.to_string())
    .fetch_optional(pool)
    .await
}

#[derive(serde::Serialize, Deserialize, PartialEq)]
pub(crate) struct Window {
    pub(crate) path: PathBuf,
    edges: Vec<u64>,
    start: Option<u64>,
}

fn problem(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

#[derive(Clone, Copy)]
pub(crate) enum Change<'a> {
    Read,
    Attach(&'a Path),
    Switch(bool),
    Close(&'a Window, u64),
}

impl Window {
    pub(crate) fn cursor(&self) -> u64 {
        self.start.or(self.edges.last().copied()).unwrap_or(0)
    }

    pub(crate) fn limit(&self) -> u64 {
        match self.edges.chunks(2).next_back() {
            Some([_, end]) => *end,
            _ => u64::MAX,
        }
    }

    pub(crate) async fn initial(transcript: &Path) -> Result<Self, String> {
        let path = transcript.with_file_name("transcript_full.jsonl");
        let task = tokio::task::spawn_blocking(move || {
            use crate::services::codex_tui::session::checkpoint;
            let start = match path.metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Ok(meta) => Some(checkpoint::at(&path, meta.len()).map_err(problem)?),
                Err(e) => return Err(problem(e)),
            };
            let edges = start.into_iter().collect();
            Ok(Self { path, edges, start })
        });
        task.await.map_err(problem)?
    }

    pub(crate) async fn store(&self, db: impl PgExecutor<'_>, id: u64) -> Result<(), String> {
        let key = Setting("agy_window", &id.to_string());
        let value = serde_json::to_string(self).map_err(problem)?;
        key.put(db, &value, false).await.map_err(problem)
    }

    pub async fn update(db: &PgPool, id: u64, op: Change<'_>) -> Result<Option<Self>, String> {
        use Change::*;
        let thread = id.to_string();
        let key = Setting("agy_window", &thread);
        let mut sample: Option<(_, Self)> = None;
        loop {
            let mut tx = db.begin().await.map_err(problem)?;
            let owner = sqlx::query_as::<_, (bool,bool)>(
                "SELECT coalesce(s.instance_id=$2,false) AND e.bind_state <> 'released', e.release_requested
                 FROM external_threads e LEFT JOIN sessions s ON s.channel_id=e.thread_id
                    AND s.identity_kind='discord_channel' AND s.provider='antigravity'
                 WHERE e.thread_id=$1 AND e.bind_state IS NOT NULL FOR UPDATE OF e")
                .bind(&thread).bind(crate::config::session_hosts::local_node())
                .fetch_optional(&mut *tx).await.map_err(problem)?;
            let (true, releasing) = owner.unwrap_or((true, false)) else {
                return Ok(None);
            };
            let raw = key.lock_preference(&mut tx).await.map_err(problem)?;
            let decode = |s: &str| serde_json::from_str::<Self>(s).map_err(problem);
            let mut current = raw.as_deref().map(decode).transpose()?;
            let open = current.as_ref().is_some_and(|w| w.limit() == u64::MAX);
            let path = match (op, current.as_mut()) {
                (Close(expected, end), Some(w)) if w == expected && !(releasing && open) => {
                    w.edges.extend(w.edges.is_empty().then_some(0));
                    w.edges.extend(open.then_some(end));
                    w.start = w.edges.last().copied();
                    None
                }
                (Close(..), _) => return Ok(None),
                (_, Some(w)) if releasing && open => Some(w.path.as_path()),
                _ if releasing => return Ok(current),
                (Attach(path), w) if w.as_ref().is_none_or(|w| w.path != path) => Some(path),
                (Switch(screen), Some(w)) if screen || open => Some(w.path.as_path()),
                _ => return Ok(current),
            };
            if let Some(path) = path {
                let version = (releasing, raw);
                let Some((_, mut fresh)) = sample.filter(|(v, _)| v == &version) else {
                    tx.rollback().await.map_err(problem)?;
                    let measured = Self::initial(path).await?;
                    let history = current.is_some_and(|w| !w.edges.is_empty());
                    if releasing && history && measured.start.is_none() {
                        let check = tokio::task::spawn_blocking(move || delivered(id));
                        check.await.map_err(problem)??;
                    }
                    sample = Some((version, measured));
                    continue;
                };
                if let Some(mut w) = current.filter(|w| w.path == fresh.path) {
                    let last = w.edges.last().copied().unwrap_or(0);
                    let renew = !releasing && open && matches!(op, Switch(true));
                    let end = match fresh.start {
                        None if renew && w.edges.is_empty() => return Ok(Some(w)),
                        None if releasing || last == 0 => last,
                        Some(end) if end >= last => end,
                        _ => return Err("agy transcript missing or truncated".into()),
                    };
                    w.start = Some(if releasing || renew { w.cursor() } else { end });
                    w.edges.extend(w.edges.is_empty().then_some(0));
                    w.edges.push(end);
                    w.edges.extend(renew.then_some(end));
                    fresh = w;
                }
                current = Some(fresh);
            }
            let window = current.ok_or("agy window disappeared")?;
            window.store(&mut *tx, id).await?;
            tx.commit().await.map_err(problem)?;
            if releasing && open || !releasing && matches!(op, Switch(false)) {
                autonomous::signal_screen(id, releasing);
            }
            return Ok(Some(window));
        }
    }
}

pub(crate) async fn screen_window(pool: &PgPool, id: u64, raw: &str) -> Result<Window, String> {
    use crate::services::agy_acp::session_files::Folder;
    use adk_engine::services::session_selector_validity::agy_profile;
    let folder = agy_profile().ok_or("agy profile unavailable")?;
    let path = Screen::transcript(&folder.join(Folder::Shared.name()), raw)
        .ok_or("invalid agy conversation")?;
    let w = Window::update(pool, id, Change::Attach(&path)).await?;
    w.filter(|w| w.path == path)
        .ok_or("agy window changed".into())
}

pub(crate) async fn switch_window(pool: &PgPool, id: u64, screen: bool) -> Result<(), String> {
    let switch = Change::Switch(screen);
    Window::update(pool, id, switch).await.map(drop)
}

fn delivered(id: u64) -> Result<Vec<store::agy_delivery::State>, String> {
    let root = crate::config::runtime_root().ok_or("runtime root is missing")?;
    let turns = store::agy_delivery::survey(&root, id).map_err(problem)?;
    let sent = turns.iter().all(Plan::delivered);
    sent.then_some(turns)
        .ok_or_else(|| "agy delivery is still pending".into())
}

pub(crate) async fn agy_notice(pool: &PgPool, id: u64) -> Result<bool, String> {
    let window = Window::update(pool, id, Change::Read).await?;
    let task = tokio::task::spawn_blocking(move || {
        let logs = delivered(id)?.into_iter().filter_map(|turn| turn.live);
        let sent = logs.flat_map(|live| live.screen_inputs).collect();
        let Some(w) = window else { return Ok(false) };
        match Screen::missed(&w.path, &w.edges, &sent) {
            Ok(true) if w.limit() != u64::MAX && w.cursor() < w.limit() => {
                Err("agy input awaits delivery".into())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            result => result.map_err(problem),
        }
    });
    task.await.map_err(problem)?
}

pub(super) async fn bind(
    health: &HealthRegistry,
    pool: &PgPool,
    request: AdoptRequest,
) -> Result<Value, Refusal> {
    let (provider, intent) = blocking(move || external_probe::caller(request.pid)).await??;
    let original = intent.original.as_ref().ok_or(AdoptRefusal::Incomplete)?;
    let (launched, window) = (provider.clone(), original.process.pid);
    let launched = blocking(move || external_probe::launched_for(&launched, window)).await??;
    if let Some(thread) = launched
        && state(pool, thread).await.map_err(unavailable)?.as_deref() != Some("released")
    {
        return Err(ProbeRefusal::ManagedPane.into());
    }
    external::check_session(pool, provider.as_str(), &intent.native_session)
        .await
        .map_err(unavailable)??;
    let cwd = &original.cwd;
    let asked = named(&request.parent_channel_id);
    let local = crate::config::session_hosts::local_cores();
    let (mut choices, mut known) = (Vec::new(), Vec::new());
    for role in channel_roles::list_registered_channel_bindings() {
        if role.owner_provider != provider {
            continue;
        }
        let id = role.channel_id;
        let PolicyHost::Hosted { endpoint, .. } = thread_host::parent_policy(id) else {
            continue;
        };
        if endpoint.execution_node != original.node
            || !local.iter().any(|core| core.host == endpoint.host)
        {
            continue;
        }
        let name = role.fallback_name.as_deref();
        known.push(format!("{} ({id})", name.unwrap_or("-")));
        if let Some(key) = asked {
            if key == id.to_string() || Some(key.trim_start_matches('#')) == name {
                choices.push((0, id, endpoint.host));
            }
        } else if let Some(path) = channel_roles::resolve_workspace(ChannelId::new(id), name)
            && let Ok(root) = std::fs::canonicalize(path)
            && cwd.starts_with(&root)
        {
            choices.push((root.components().count(), id, endpoint.host));
        }
    }
    choices.sort_by_key(|c| std::cmp::Reverse(c.0));
    let Some(&(_, parent, host)) = choices
        .first()
        .filter(|first| choices.get(1).is_none_or(|next| next.0 != first.0))
    else {
        return Err(Refusal::new(
            409,
            "parent_not_unique",
            format!(
                "이 노드에서 같은 공급자를 쓰는 부모 채널 번호를 지정하세요. 후보: {}",
                known.join(", ")
            ),
        ));
    };
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, custody, read_latest_owner_in_tx,
    };
    let window = if provider == ProviderKind::Antigravity {
        Some(Window::initial(&original.path).await.map_err(unavailable)?)
    } else {
        None
    };
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let id = OwnerIdentity::new(provider.as_str(), &parent.to_string());
    custody::lock(&mut tx, &id).await.map_err(unavailable)?;
    let home = crate::db::channel_home_preferences::read(&mut *tx, &id)
        .await
        .map_err(unavailable)?
        .and_then(|home| home.home_instance_id)
        .or_else(|| cutover::with_boot_channels(|boot| Some(boot?.configured_home(parent)?.1)));
    let latest = read_latest_owner_in_tx(&mut tx, &id)
        .await
        .map_err(unavailable)?;
    if home.as_ref() != Some(&original.node)
        || latest
            .is_some_and(|row| row.status == "active" && row.owner_instance_id != original.node)
    {
        return Err(Refusal::new(409, "parent_not_served", parent));
    }
    let mut place = place(health, &provider, ChannelId::new(parent), cwd).await?;
    let thread = place.thread.get();
    let (key, owner) = destination(&place, &provider)?;
    let registered = external::register(
        &mut tx,
        &owner,
        &key,
        &cwd.to_string_lossy(),
        &intent.native_session,
        place.usable(),
    )
    .await
    .map_err(unavailable)?;
    if let Err(refusal) = registered {
        drop(tx);
        place.discard().await;
        return Err(refusal.into());
    }
    if let Some(window) = window {
        window.store(&mut *tx, thread).await.map_err(unavailable)?;
    }
    let moved = TerminalMove {
        host: host.as_str().into(),
        resume: Some(intent),
        mode: None,
    };
    begin_terminal_move(&mut *tx, thread, &moved)
        .await
        .map_err(unavailable)?;
    if let Err(error) = tx.commit().await
        && !matches!(state(pool, thread).await, Ok(Some(_)))
    {
        return Err(Refusal::new(503, "commit_unknown", error));
    }
    thread_host::begin_switch(thread, host, moved.resume);
    (place.checked.as_ref())
        .filter(|thread| match provider {
            ProviderKind::Antigravity => {
                cutover::boot_snapshot().is_some_and(|boot| boot.record_agy_thread(thread))
            }
            _ => cutover::record_thread_child(thread),
        })
        .ok_or_else(|| unavailable("binding registered; parent relation unavailable"))?;
    if provider == ProviderKind::Antigravity
        && let Some(io) = place.shared.turn_io()
    {
        (io.replay.wake)(&place.shared, thread);
    }
    let guild = place.parent.guild_id;
    Ok(
        json!({"notice":"원래 창을 닫으면 AgentDesk의 다른 세션처럼 권한을 묻지 않고 이어서 실행합니다. 원하지 않으면 닫기 전에 `agentdesk unbind`를 실행하세요.",
        "ok":true,"thread_id":thread.to_string(),"url":format!("https://discord.com/channels/{guild}/{thread}")}),
    )
}

pub async fn release_self(pool: &PgPool, pid: u32) -> Result<Value, Refusal> {
    let (provider, intent) = blocking(move || external_probe::caller(pid)).await??;
    let missing = || Refusal::new(404, "not_bound", "이 세션과 연결된 스레드가 없습니다.");
    let thread:String=sqlx::query_scalar("SELECT s.channel_id FROM sessions s JOIN external_threads e ON s.channel_id=e.thread_id
        WHERE s.identity_kind='discord_channel' AND s.provider=$1 AND s.claude_session_id=$2 AND e.bind_state IN ('registered','managed') AND s.instance_id=$3")
        .bind(provider.as_str()).bind(intent.native_session).bind(crate::config::session_hosts::local_node()).fetch_optional(pool).await.map_err(unavailable)?.ok_or_else(missing)?;
    request(pool, &thread).await.ok_or_else(missing)?
}

pub async fn request(pool: &PgPool, thread: &str) -> Option<Result<Value, Refusal>> {
    let id = thread.parse().ok()?;
    let state = external::request_release(pool, thread).await.transpose()?;
    if state.is_ok()
        && let Err(e) = Window::update(pool, id, Change::Read).await
    {
        return Some(Err(unavailable(e)));
    }
    Some(state.map(|state| json!({"ok":true,"thread_id":thread,"state":state,"release_requested":true})).map_err(unavailable))
}

pub async fn settle_ended(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    provider: &ProviderKind,
    only: Option<&str>,
) {
    use crate::services::chat::mailbox_probe;
    let rows = sqlx::query_as::<_, (String, bool)>(
        "SELECT e.thread_id,e.release_requested
        FROM external_threads e JOIN sessions s ON s.channel_id=e.thread_id AND s.identity_kind='discord_channel'
        WHERE (e.bind_state='registered' OR (e.bind_state='managed' AND release_requested))
        AND s.instance_id=$1 AND s.provider=$2 AND s.discord_token_hash=$3
        AND ($4::text IS NULL OR e.thread_id=$4)",
    )
    .bind(crate::config::session_hosts::local_node())
    .bind(provider.as_str())
    .bind(&shared.token_hash)
    .bind(only)
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else { return };
    for (thread, requested) in rows {
        let Ok(id) = thread.parse::<u64>() else {
            continue;
        };
        let moved = external_probe::original_matches(id, provider.as_str()) == Some(false);
        if !requested && !(moved && matches!(request(pool, &thread).await, Some(Ok(_)))) {
            continue;
        }
        let channel = ChannelId::new(id);
        let transition = shared.session_transition_locks.lock(channel).lock_owned();
        let Ok(_transition) = tokio::time::timeout(LOCK_WAIT, transition).await else {
            continue;
        };
        let recovery = tokio::time::timeout(LOCK_WAIT, process_readiness().clear_blocked(id)).await;
        if !matches!(recovery, Ok(Ok(()))) {
            tracing::warn!(id, ?recovery, "binding release waiting for blocked writer");
            continue;
        }
        if *provider == ProviderKind::Antigravity
            && let Err(error) = shared.settle_deleted_agy(channel, LOCK_WAIT).await
        {
            tracing::warn!(id, error, "agy binding release held");
            continue;
        }
        if mailbox_probe::mailbox_has_active_turn_or_unreachable(shared, channel).await
            || mailbox_probe::settlement_holds_turn_or_unreadable(shared, channel).await
        {
            continue;
        }
        let raw = sqlx::query_as::<_, (Option<Value>, Option<String>)>(
            "SELECT hosted_execution, COALESCE(raw_provider_session_id, claude_session_id)
             FROM sessions WHERE channel_id=$1 AND provider=$2 AND identity_kind='discord_channel'",
        )
        .bind(&thread)
        .bind(provider.as_str())
        .fetch_one(pool)
        .await;
        let Ok(session) = raw else { continue };
        let owners = shared.restart.native_channel_owners.get();
        if let Err(error) = finish(owners, pool, provider, id, moved, session).await {
            if *provider == ProviderKind::Antigravity
                && !autonomous::watching_screen(id)
                && let Some(io) = shared.turn_io()
            {
                (io.replay.wake)(shared, id);
            }
            tracing::warn!(id, error, "binding release held");
        }
    }
}

async fn answering(provider: &ProviderKind, id: u64, session: &str) -> Result<bool, String> {
    use crate::services::tui_o::writer::physical_end;
    let Some(bound) = physical_end::bound(provider, id, session)? else {
        return Ok(false);
    };
    let root = crate::config::runtime_root().ok_or("runtime root is missing")?;
    let read = blocking(move || bound.answering(&root));
    read.await.map_err(|error| error.detail)?
}

async fn finish(
    owners: Option<&ChannelOwners>,
    pool: &PgPool,
    provider: &ProviderKind,
    id: u64,
    moved: bool,
    (raw, native): (Option<Value>, Option<String>),
) -> Result<(), String> {
    use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
    let owner = OwnerIdentity::new(provider.as_str(), &id.to_string());
    let agy = *provider == ProviderKind::Antigravity;
    let direct = agy && agy_notice(pool, id).await?;
    let record = &HostedRecord::decode(raw.as_ref());
    let mut notice = if moved { MOVED } else { UNBOUND }.to_owned();
    let mut closing = match record {
        HostedRecord::Known(r) if r.state == HostedState::Bound => {
            if !agy && answering(provider, id, &r.owner.logical_key).await? {
                return Err("the window is still answering".into());
            }
            let fence = close_input(r).await.map_err(|e| e.detail)?;
            if agy && r.is_recorded() {
                use crate::services::agy_acp::{IdleRelay, end_relay, leave_quiet};
                use io::ErrorKind::{ConnectionRefused, NotFound};
                match leave_quiet(r).await {
                    Ok(true) => {}
                    Err(e) if matches!(e.kind(), NotFound | ConnectionRefused) => {}
                    Ok(false) => return Err("agy relay is still busy".into()),
                    Err(e) => return Err(problem(e)),
                }
                let ended = tokio::time::timeout(LOCK_WAIT, end_relay(r, true)).await;
                if ended.map_err(problem)?.map_err(problem)? != IdleRelay::Sealed {
                    return Err("awaiting agy relay seal".into());
                }
                let conversation = native
                    .as_deref()
                    .filter(|id| crate::services::agy_acp::session_files::is_native_session_id(id))
                    .unwrap_or("<번호>");
                notice = format!(
                    "이 스레드와의 연결을 해제했습니다. 같은 대화를 다시 연결하려면 `agy --conversation {conversation}`로 열고 `agentdesk bind`를 실행하세요."
                );
            }
            fence
        }
        HostedRecord::Unknown(_) => return Err("execution unreadable".into()),
        _ => ClosingInput(None),
    };
    let release = async |missing: Option<usize>| -> Result<bool, String> {
        if !agy && let HostedRecord::Known(r) = record {
            owners
                .ok_or("native channel owner inactive")?
                .seal_execution(id, &r.owner.logical_key, &r.execution_nonce)
                .await?;
        }
        let text = match missing {
            Some(0) if direct => format!(
                "{notice} 창에서 직접 나눈 대화는 여기에 올라오지 않았어요. 창에서 볼 수 있어요."
            ),
            Some(0) => notice,
            Some(count) => format!("{notice} 이 스레드에서 게시하지 못한 조각 {count}개."),
            None => format!("{notice} 이 스레드에 일부 내용을 게시하지 못했습니다."),
        };
        Ok(!plan::release_thread(pool, owner, &text).await?)
    };
    if !agy && process_readiness().undelivered(id).is_some() {
        let missing = drain_for_release(id, DRAIN_WAIT).await?;
        let pinned = ChildStores.pin(id).ok_or("writer not pinned")?;
        if let Err(error) = ChildStores.retire(pinned, Box::pin(release(missing))).await
            && !matches!(state(pool, id).await, Ok(Some(now)) if now == "released")
        {
            return Err(error);
        }
    } else if !(agy || matches!(record, HostedRecord::Legacy) || cutover::child_dormant(id))
        || release(Some(0)).await?
    {
        return Err("awaiting writer".into());
    }
    if agy {
        autonomous::signal_screen(id, false);
    }
    if let Some(fence) = closing.0.take() {
        fence.detach();
    }
    if let HostedRecord::Known(record) = record {
        withhold_hosted_execution(&record.owner.logical_key, Some(&record.execution_nonce));
    }
    thread_host::end_switch(id, false);
    thread_host::note_live(id, None);
    if let Some(boot) = cutover::boot_snapshot() {
        boot.retire_released(id);
        boot.install_execution(id, None);
    }
    Ok(())
}

async fn close_retired_adoptions(pool: &PgPool) -> sqlx::Result<()> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, http_force};
    let mut tx = pool.begin().await?;
    let mark = "UPDATE external_threads SET bind_state='released' WHERE thread_id=$1";
    for raw in sqlx::query(
        "SELECT s.id,s.session_key,s.provider,s.identity_kind,s.discord_token_hash,s.channel_id,s.status,s.hosted_execution
         FROM external_threads e JOIN sessions s ON s.channel_id=e.thread_id AND s.thread_channel_id=e.thread_id
         JOIN intake_session_owners o ON o.raw_channel_id=e.thread_id AND o.provider=s.provider
         WHERE e.bind_state IS NULL AND NOT e.release_requested AND s.status='disconnected'
           AND s.external_source_key IS NULL AND s.claude_session_id IS NULL AND s.raw_provider_session_id IS NULL
           AND s.instance_id=$1 AND s.hosted_execution #>> '{owner,owner_node}'=$1
           AND s.hosted_execution #>> '{location,execution_node}'=$1 AND s.hosted_execution #>> '{owner,runtime_root}'=$2
           AND o.owner_instance_id=$1 AND o.status='released' AND o.adopted_from_session
           AND o.generation::text=s.hosted_execution #>> '{ownership,external_owned,owner_generation}'
           AND NOT EXISTS (SELECT 1 FROM intake_session_owners WHERE raw_channel_id=e.thread_id AND status='active')
           AND NOT EXISTS (SELECT 1 FROM sessions WHERE channel_id=e.thread_id AND id<>s.id)
         FOR UPDATE OF e,s,o SKIP LOCKED")
        .bind(crate::config::session_hosts::local_node())
        .bind(crate::config::runtime_root().map(|root| root.display().to_string()))
        .fetch_all(&mut *tx).await?
    {
        if let HostedLookup::Found(row) = HostedLookup::from_session_row(&raw)
            && let (Some(key), HostedRecord::Known(record)) = (row.session_key(), &row.record)
            && record.external().is_some()
            && http_force::detach_retired(&mut tx, row.session_id(), key, record).await?
        {
            let id = &record.owner.channel_id;
            sqlx::query(mark).bind(id).execute(&mut *tx).await?;
        }
    }
    tx.commit().await
}

pub async fn retire_released(pool: &PgPool) -> sqlx::Result<()> {
    if let Err(error) = close_retired_adoptions(pool).await {
        tracing::warn!(%error, "could not recover retired external sessions");
    }
    let read = "SELECT thread_id FROM external_threads WHERE bind_state='released'";
    let released: Vec<String> = sqlx::query_scalar(read).fetch_all(pool).await?;
    let boot = cutover::boot_snapshot();
    let threads = released.iter().filter_map(|id| id.parse().ok());
    threads.for_each(|id| boot.iter().for_each(|boot| boot.retire_released(id)));
    Ok(())
}
