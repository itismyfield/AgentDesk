use super::*;
use crate::services::channel_roles;
use crate::services::discord::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
use crate::services::session_host::{
    herdr::external_probe,
    thread_host::{self, PolicyHost},
};

async fn caller(
    pid: u32,
    binding: bool,
) -> Result<(ProviderKind, crate::domain::host_observation::EffortResume), Refusal> {
    let found = tokio::task::spawn_blocking(move || external_probe::caller(pid, binding))
        .await
        .map_err(unavailable)?;
    found.map_err(|e| match e {
        ProbeRefusal::ProviderUnsupported => Refusal::new(
            422,
            e.code(),
            "Claude와 Codex 세션에서만 쓸 수 있습니다. agy는 #11415 이후 지원합니다.",
        ),
        _ => e.into(),
    })
}

pub async fn bind(
    health: &dyn RuntimeHealth,
    pool: &PgPool,
    pid: u32,
    mut request: AdoptRequest,
) -> Result<Value, Refusal> {
    let (provider, intent) = caller(pid, true).await?;
    let original = intent.original.as_ref().ok_or(AdoptRefusal::Incomplete)?;
    let cwd = &original.cwd;
    let asked = named(&request.parent_channel_id);
    let mut choices = Vec::new();
    for role in channel_roles::list_registered_channel_bindings() {
        if role.owner_provider != provider {
            continue;
        }
        let id = role.channel_id;
        let PolicyHost::Hosted { endpoint, .. } = thread_host::parent_policy(id) else {
            continue;
        };
        if endpoint.execution_node != original.node
            || !crate::config::session_hosts::local_cores()
                .iter()
                .any(|core| core.host == endpoint.host)
        {
            continue;
        }
        let name = role.fallback_name.as_deref();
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
            "이 노드에서 같은 공급자를 쓰는 부모 채널 번호를 지정하세요.",
        ));
    };
    request.parent_channel_id = Some(parent.to_string());
    let place = place(health, &provider, &request, cwd).await?;
    let thread = place.thread.id.get();
    let (_, key, owner) = destination(&place, &provider)?;
    let mut tx = pool.begin().await.map_err(unavailable)?;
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
    let moved = TerminalMove {
        host: host.as_str().into(),
        resume: Some(intent),
    };
    begin_terminal_move(&mut *tx, thread, &moved)
        .await
        .map_err(unavailable)?;
    tx.commit()
        .await
        .map_err(|e| Refusal::new(503, "commit_unknown", e))?;
    thread_host::begin_switch(thread, host, moved.resume);
    let guild = place.parent.guild_id;
    Ok(
        json!({"notice":"원래 창을 닫으면 AgentDesk의 다른 세션처럼 권한을 묻지 않고 이어서 실행합니다. 원하지 않으면 닫기 전에 /unbind-agentdesk 를 입력하세요.",
        "ok":true,"thread_id":thread.to_string(),"url":format!("https://discord.com/channels/{guild}/{thread}")}),
    )
}

pub async fn release_self(pool: &PgPool, pid: u32) -> Result<Value, Refusal> {
    let (provider, intent) = caller(pid, false).await?;
    let missing = || Refusal::new(404, "not_bound", "이 세션과 연결된 스레드가 없습니다.");
    let thread:String=sqlx::query_scalar("SELECT s.channel_id FROM sessions s JOIN external_threads e ON s.channel_id=e.thread_id
        WHERE s.provider=$1 AND s.claude_session_id=$2 AND e.bind_state IN ('registered','managed') AND s.instance_id=$3")
        .bind(provider.as_str()).bind(intent.native_session).bind(crate::config::session_hosts::local_node()).fetch_optional(pool).await.map_err(unavailable)?.ok_or_else(missing)?;
    request(pool, &thread).await.ok_or_else(missing)?
}

pub async fn request(pool: &PgPool, thread: &str) -> Option<Result<Value, Refusal>> {
    let saved=sqlx::query_scalar::<_,String>("UPDATE external_threads SET release_requested=TRUE WHERE thread_id=$1 AND bind_state IS NOT NULL RETURNING bind_state")
        .bind(thread).fetch_optional(pool).await;
    match saved {
        Ok(state) => Some(Ok(
            json!({"ok":true,"thread_id":thread,"state":state?,"release_requested":true}),
        )),
        Err(e) => Some(Err(unavailable(e))),
    }
}

pub async fn waiting(pool: &PgPool, channel: u64, provider: &ProviderKind) -> bool {
    let state=sqlx::query_as::<_,(bool,bool)>("SELECT e.release_requested,e.bind_state='registered' AND COALESCE(s.hosted_execution->>'state','retired')='retired'
        FROM external_threads e LEFT JOIN sessions s ON s.channel_id=e.thread_id
        WHERE e.thread_id=$1 AND e.bind_state IS NOT NULL")
        .bind(channel.to_string()).fetch_optional(pool).await;
    match state {
        Ok(None | Some((false, false))) => false,
        Ok(Some((false, true))) => {
            thread_host::registration(channel).is_none()
                || !external_probe::available(channel, provider.as_str()).await
        }
        _ => true,
    }
}

pub(super) async fn settle(shared: &Arc<SharedData>, pool: &PgPool, provider: &ProviderKind) {
    let rows = sqlx::query_as::<_, (String, bool, Option<Value>)>(
        "SELECT e.thread_id,e.release_requested,s.hosted_execution
        FROM external_threads e JOIN sessions s ON s.channel_id=e.thread_id
        WHERE (e.bind_state='registered' OR (e.bind_state='managed' AND release_requested))
        AND s.instance_id=$1 AND s.provider=$2 AND s.discord_token_hash=$3",
    )
    .bind(crate::config::session_hosts::local_node())
    .bind(provider.as_str())
    .bind(&shared.token_hash)
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else { return };
    for (thread, requested, raw) in rows {
        let Ok(id) = thread.parse::<u64>() else {
            continue;
        };
        if !requested
            && (!external_probe::changed(id, provider.as_str())
                || !matches!(request(pool, &thread).await, Some(Ok(_))))
        {
            continue;
        }
        let channel = ChannelId::new(id);
        let _transition = shared
            .session_transition_locks
            .lock(channel)
            .lock_owned()
            .await;
        use crate::services::discord::mailbox_probe;
        if mailbox_probe::mailbox_has_active_turn_or_unreachable(shared, channel).await
            || mailbox_probe::settlement_holds_turn_or_unreadable(shared, channel).await
        {
            continue;
        }
        let notice = if requested { UNBOUND } else { MOVED };
        let output = HostedRecord::decode(raw.as_ref());
        if let Err(error) = finish(pool, provider, id, notice, &output).await {
            tracing::warn!(id, error, "binding release held");
        }
    }
}

async fn finish(
    pool: &PgPool,
    provider: &ProviderKind,
    id: u64,
    notice: &str,
    record: &HostedRecord,
) -> Result<(), String> {
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, plan};
    let owner = OwnerIdentity::new(provider.as_str(), &id.to_string());
    let mut closing = match record {
        HostedRecord::Known(r) if r.state == HostedState::Bound => {
            close_input(r).await.map_err(|e| e.detail)?
        }
        HostedRecord::Unknown(_) => return Err("execution unreadable".into()),
        _ => ClosingInput(None),
    };
    if process_readiness().undelivered(id).is_some() {
        let missing = drained(id, DRAIN_WAIT).await?;
        let pinned = ChildStores.pin(id).ok_or("writer not pinned")?;
        let text = format!("{notice} 게시하지 못한 조각 {missing}개.");
        let release = async {
            plan::release_thread(pool, owner, &text)
                .await
                .map(|done| !done)
        };
        ChildStores.retire(pinned, Box::pin(release)).await?;
    } else if !matches!(record, HostedRecord::Legacy)
        || !plan::release_thread(pool, owner, notice).await?
    {
        return Err("awaiting writer".into());
    }
    closing.0.take();
    if let HostedRecord::Known(record) = record {
        withhold_herdr_execution(&record.owner.logical_key, Some(&record.execution_nonce));
    }
    thread_host::end_switch(id, false);
    thread_host::note_live(id, None);
    Ok(())
}
