#[cfg(unix)]
use super::producer::BootHost;
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::tui_o::channel_policy::BootChannels;
#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use std::future::Future;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;

pub fn scan_journal_custody(provider: &ProviderKind) -> Result<(), String> {
    #[cfg(unix)]
    if *provider == ProviderKind::Antigravity
        && let Some(root) = crate::config::runtime_root()
    {
        let journals = crate::services::tui_o::store::agy_delivery::journal_channels(&root)
            .map_err(|error| format!("{error:?}"))?;
        super::record_custody_scan(&root, journals);
    }
    #[cfg(not(unix))]
    let _ = provider;
    Ok(())
}

#[cfg(unix)]
async fn local_records(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
) -> Result<Vec<HostedExecution>, String> {
    let node = crate::config::session_hosts::local_node();
    let runtime = crate::config::runtime_root().map(|root| root.display().to_string());
    let local = |record: &HostedExecution| {
        record.state == HostedState::Bound
            && node.as_deref() == Some(record.owner.owner_node.as_str())
            && runtime.as_deref() == Some(record.owner.runtime_root.as_str())
    };
    type Raw = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Value,
    );
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT provider, identity_kind, discord_token_hash, channel_id, hosted_execution
           FROM sessions
          WHERE provider = $1 AND hosted_execution->>'state' = 'bound'
            AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL",
    )
    .bind(provider.as_str())
    .fetch_all(pool)
    .await
    .map_err(|error| format!("recorded ACP discovery: {error}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|(p, kind, token, channel, raw)| {
            herdr_execution(Some(&raw), &[p, kind, token, channel])
        })
        .filter(local)
        .collect())
}

#[cfg(unix)]
fn relay_source(record: &HostedExecution) -> Option<(u64, uuid::Uuid, PathBuf)> {
    let (log, dir) = record
        .source_ref
        .initial_source
        .as_deref()?
        .split_once(':')?;
    let dir = PathBuf::from(dir);
    let destination = record.owner.channel_id.parse().ok()?;
    Some((
        destination,
        uuid::Uuid::parse_str(log).ok()?,
        dir.is_absolute().then_some(dir)?,
    ))
}

#[cfg(unix)]
fn recover(record: &HostedExecution) -> Option<crate::services::session_host::HostRecovery> {
    use crate::services::session_host::{
        HerdrExecutionReader, HostRecover, NoHerdrEndpoint, SocketHerdrReader, host_for,
    };
    let kind = crate::services::session_host::model::HostKind::from_persisted(
        &record.location.as_ref()?.host,
    )?;
    let socket = SocketHerdrReader::of(record);
    let reader: &dyn HerdrExecutionReader = match &socket {
        Some(reader) => reader,
        None => &NoHerdrEndpoint,
    };
    Some(host_for(kind).recover(HostRecover::herdr(record, reader)))
}

#[cfg(unix)]
pub struct RecoveryScope<'a> {
    pub root: &'a Path,
    pub pool: &'a sqlx::PgPool,
    pub provider: &'a ProviderKind,
    pub token_hash: &'a str,
}

#[cfg(unix)]
pub struct RecoveryTurn {
    pub lease: super::TurnLease,
    pub execution: uuid::Uuid,
    pub cancel: Option<Arc<crate::services::provider::CancelToken>>,
    pub restarted: bool,
}

#[cfg(unix)]
async fn selected_destination(snapshot: &BootChannels, channel: u64) -> bool {
    if snapshot.agy_target(channel).is_some() {
        return true;
    }
    if channel == 0 || snapshot.configured_binding(channel) {
        return false;
    }
    let Some(lookup) =
        crate::services::tui_o::cutover::channel_lookup(ProviderKind::Antigravity.as_str())
    else {
        return false;
    };
    matches!(lookup(channel).await, Ok(Some(read)) if read.id.get()==channel && snapshot.record_agy_thread(&read))
}

#[cfg(unix)]
pub async fn recover_pending<P, O, M>(
    scope: RecoveryScope<'_>,
    connect: impl Future<Output = Option<P>> + Send,
    lease: &impl crate::services::tui_o::writer::DeliveryLease,
    projection: &(impl super::Projection + Sync),
    (observe, mailbox_active): (
        impl Fn(u64) -> O + Send + Sync,
        impl Fn(u64) -> M + Send + Sync,
    ),
    permit: impl Fn(u64) -> Result<Option<BootHost>, String> + Send + Sync,
) where
    P: super::LiveTransport + Send,
    O: Future<Output = Result<Option<RecoveryTurn>, String>> + Send,
    M: Future<Output = Result<bool, String>> + Send,
{
    use super::{finish_recorded, recover_custody, recovery::sealed_plans};
    use crate::services::tui_o::store::agy_delivery::journal_channels;
    use crate::services::tui_o::{cutover, ownership};

    let RecoveryScope {
        root,
        pool,
        provider,
        token_hash,
    } = scope;
    if !super::idle_scan_complete(root) {
        return;
    }
    let Some(snapshot) = cutover::boot_snapshot() else {
        return;
    };
    if !snapshot.agy_home() {
        return;
    }
    let gate = ownership::gate(provider.as_str());
    let Some(epoch) = gate.current().epoch() else {
        return;
    };
    let records = match local_records(pool, provider).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "agy recorded rows could not be read");
            Vec::new()
        }
    };
    let mut connect = Some(connect);
    let mut transport = None;
    for record in records {
        let Some((channel, log_id, dir)) = relay_source(&record) else {
            continue;
        };
        if record.owner.discord_token_hash != token_hash {
            continue;
        }
        let Ok(nonce) = uuid::Uuid::parse_str(&record.execution_nonce) else {
            continue;
        };
        if super::idle_clear(root, channel, nonce)
            || !selected_destination(&snapshot, channel).await
        {
            continue;
        }
        let scope_root = root.to_owned();
        let candidate = tokio::task::spawn_blocking(move || {
            let within = dir
                .canonicalize()
                .ok()?
                .starts_with(scope_root.canonicalize().ok()?);
            let header = crate::services::agy_acp::relay::Prefix::header(&dir, log_id).ok()?;
            if !within
                || header.destination != channel
                || header.execution_nonce != nonce
                || header.owner_node.as_deref() != Some(record.owner.owner_node.as_str())
            {
                return None;
            }
            let host = recover(&record);
            Some((dir, header, host, record))
        })
        .await
        .ok()
        .flatten();
        let Some((dir, header, host, record)) = candidate else {
            continue;
        };
        let current = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions
              WHERE provider = $1 AND identity_kind = 'discord_channel' AND channel_id = $2
                AND discord_token_hash = $3 AND instance_id = $4 AND hosted_execution = $5)",
        )
        .bind(provider.as_str())
        .bind(&record.owner.channel_id)
        .bind(token_hash)
        .bind(&record.owner.owner_node)
        .bind(sqlx::types::Json(&record))
        .fetch_one(pool)
        .await;
        match current {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(channel, %error, "agy recovery execution could not be rechecked");
                continue;
            }
        }
        if let Some(connect) = connect.take() {
            transport = connect.await;
        }
        let Some(port) = transport.as_ref() else {
            break;
        };
        let turn = match observe(channel).await {
            Ok(turn) => turn,
            Err(error) => {
                tracing::warn!(channel, %error, "agy recovery mailbox could not be verified");
                continue;
            }
        };
        let cancel = match turn.as_ref() {
            Some(turn) if turn.execution == nonce => turn.cancel.as_ref(),
            Some(turn) if turn.cancel.is_some() => continue,
            _ => None,
        };
        if let Err(error) = recover_custody(
            root,
            channel,
            (&dir, &header, host, cancel),
            &gate,
            port,
            lease,
            projection,
        )
        .await
        {
            tracing::warn!(channel, ?error, "agy delivery custody recovery held");
        }
    }
    let node = crate::config::session_hosts::local_node();
    if let Some(node) = node.as_deref() {
        let channels: Result<Vec<String>, _> = sqlx::query_scalar(
            "SELECT s.channel_id FROM sessions s
          WHERE s.provider = $1 AND s.identity_kind = 'discord_channel'
            AND s.discord_token_hash = $2 AND s.channel_id IS NOT NULL
            AND (s.instance_id IS NULL OR s.instance_id = $3)
            AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id <> s.id
              AND other.provider = s.provider AND other.identity_kind = s.identity_kind
              AND other.channel_id = s.channel_id)",
        )
        .bind(provider.as_str())
        .bind(token_hash)
        .bind(node)
        .fetch_all(pool)
        .await;
        let channels = match channels {
            Ok(channels) => channels,
            Err(error) => {
                tracing::warn!(%error, "agy unsent custody owners could not be read");
                Vec::new()
            }
        };
        for channel in channels
            .into_iter()
            .filter_map(|value| value.parse::<u64>().ok())
        {
            if let Err(error) = finish_unbound(
                &scope,
                &snapshot,
                (&gate, epoch),
                (channel, node),
                (&observe, &permit),
            )
            .await
            {
                tracing::warn!(channel, %error, "agy pre-prompt custody could not be settled");
            }
        }
    }
    let channels = match journal_channels(root) {
        Ok(channels) => channels,
        Err(error) => {
            tracing::warn!(?error, "agy sealed custody destinations could not be read");
            return;
        }
    };
    for channel in channels {
        if !selected_destination(&snapshot, channel).await {
            continue;
        }
        if let Err(error) =
            close_orphaned(&scope, (&gate, epoch), channel, false, &mailbox_active).await
        {
            tracing::warn!(channel, %error, "agy orphan custody could not be established");
        }
        if let Err(error) =
            reconcile_cleared(&scope, (&gate, epoch), channel, None, &mailbox_active).await
        {
            tracing::warn!(channel, %error, "agy cleared custody projection held");
        }
        let plans = match sealed_plans(root, channel) {
            Ok(plans) => plans,
            Err(error) => {
                tracing::warn!(channel, ?error, "agy sealed custody could not be read");
                continue;
            }
        };
        if plans.is_empty() {
            continue;
        }
        let conflict = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions
              WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                AND (discord_token_hash IS DISTINCT FROM $3 OR active_dispatch_id IS NOT NULL
                     OR (instance_id IS NOT NULL AND instance_id IS DISTINCT FROM $4)))",
        )
        .bind(provider.as_str())
        .bind(channel.to_string())
        .bind(token_hash)
        .bind(node.as_deref())
        .fetch_one(pool)
        .await;
        match conflict {
            Ok(false) => {}
            Ok(true) => continue,
            Err(error) => {
                tracing::warn!(channel, %error, "agy sealed custody owner could not be rechecked");
                continue;
            }
        }
        if let Some(connect) = connect.take() {
            transport = connect.await;
        }
        let Some(port) = transport.as_ref() else {
            continue;
        };
        let current = match observe(channel).await {
            Ok(turn) => turn,
            Err(error) => {
                tracing::warn!(channel, %error, "agy sealed custody mailbox could not be verified");
                continue;
            }
        };
        for plan in plans {
            if current
                .as_ref()
                .is_some_and(|turn| turn.cancel.is_some() && turn.lease.key != plan.key)
            {
                continue;
            }
            if let Err(error) =
                finish_recorded(root, &gate, epoch, &plan, port, lease, projection).await
            {
                tracing::warn!(channel, ?error, "agy sealed custody settlement held");
            }
        }
    }
}

#[cfg(unix)]
pub async fn close_orphaned<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&crate::services::tui_o::ownership::OwnershipGate, u64),
    channel: u64,
    explicit_clear: bool,
    mailbox_active: &(impl Fn(u64) -> O + Sync),
) -> Result<(), String>
where
    O: Future<Output = Result<bool, String>> + Send,
{
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
    use crate::services::herdr_launch::unplaced::launch_in_flight;
    let node = crate::config::session_hosts::local_node();
    let turns = super::unfinished(scope.root, channel).map_err(|error| format!("{error:?}"))?;
    for turn in turns
        .into_iter()
        .filter(|turn| explicit_clear || !turn.sealed)
    {
        let nonce = turn.execution.simple().to_string();
        let mut retry = super::recovery::LockRetry::new();
        loop {
            if launch_in_flight(&nonce) || mailbox_active(channel).await? {
                break;
            }
            let mut tx = scope
                .pool
                .begin()
                .await
                .map_err(|error| error.to_string())?;
            type Row = (
                Option<String>,
                Option<String>,
                bool,
                Option<String>,
                Option<Value>,
            );
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT discord_token_hash, instance_id, active_dispatch_id IS NOT NULL, active_turn_nonce::text, hosted_execution
                   FROM sessions WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                  LIMIT 2 FOR UPDATE NOWAIT",
            ).bind(scope.provider.as_str()).bind(channel.to_string()).fetch_all(&mut *tx).await.map_err(|error| error.to_string())?;
            let orphaned = match rows.as_slice() {
                [] => true,
                [(token, owner, false, active, raw)]
                    if token.as_deref() == Some(scope.token_hash)
                        && owner
                            .as_deref()
                            .is_none_or(|owner| Some(owner) == node.as_deref()) =>
                {
                    let awaiting_unbound =
                        !explicit_clear && active.is_none() && turn.empty_reservation;
                    match HostedRecord::decode(raw.as_ref()) {
                        HostedRecord::Legacy => active.is_none() && !awaiting_unbound,
                        HostedRecord::Known(record)
                            if record.owner.provider == scope.provider.as_str()
                                && record.owner.channel_id == channel.to_string()
                                && record.owner.discord_token_hash == scope.token_hash
                                && Some(record.owner.owner_node.as_str()) == node.as_deref()
                                && Path::new(&record.owner.runtime_root) == scope.root =>
                        {
                            uuid::Uuid::parse_str(&record.execution_nonce).is_ok_and(|id| {
                                id != turn.execution
                                    || (record.state == HostedState::Retired && !awaiting_unbound)
                            })
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
            if !orphaned || launch_in_flight(&nonce) || mailbox_active(channel).await? {
                break;
            }
            let result =
                super::recovery::close_turn(scope.root, gate, epoch, turn, !explicit_clear);
            tx.rollback().await.map_err(|error| error.to_string())?;
            match result {
                Err(error) => {
                    if !retry.wait(&error).await {
                        return Err(format!("{error:?}"));
                    }
                }
                Ok(_) => break,
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub async fn reconcile_cleared<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&crate::services::tui_o::ownership::OwnershipGate, u64),
    channel: u64,
    expected_execution: Option<uuid::Uuid>,
    mailbox_active: &(impl Fn(u64) -> O + Sync),
) -> Result<(), String>
where
    O: Future<Output = Result<bool, String>> + Send,
{
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;

    let Some(node) = crate::config::session_hosts::local_node() else {
        return Ok(());
    };
    let cleared: Vec<_> = super::recovery::cleared_turns(scope.root, channel)
        .map_err(|error| format!("{error:?}"))?
        .into_iter()
        .filter(|(_, execution)| expected_execution.is_none_or(|expected| expected == *execution))
        .collect();
    if cleared.is_empty() || mailbox_active(channel).await? {
        return Ok(());
    }
    let channel_key = channel.to_string();
    let sql = "SELECT id, active_turn_nonce, hosted_execution
                FROM sessions s WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                  AND discord_token_hash=$3 AND (instance_id IS NULL OR instance_id=$4)
                  AND active_dispatch_id IS NULL AND active_turn_nonce IS NOT NULL
                  AND hosted_execution->>'state'='retired'
                  AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)
                  AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id<>s.id
                    AND other.provider=s.provider AND other.identity_kind=s.identity_kind
                    AND other.channel_id=s.channel_id)";
    let candidate: Option<(i64, String, Value)> = sqlx::query_as(sql)
        .bind(scope.provider.as_str())
        .bind(&channel_key)
        .bind(scope.token_hash)
        .bind(&node)
        .fetch_optional(scope.pool)
        .await
        .map_err(|error| error.to_string())?;
    let Some((row, turn_nonce, raw)) = candidate else {
        return Ok(());
    };
    let HostedRecord::Known(record) = HostedRecord::decode(Some(&raw)) else {
        return Ok(());
    };
    if record.state != HostedState::Retired
        || record.owner.provider != scope.provider.as_str()
        || record.owner.channel_id != channel_key
        || record.owner.discord_token_hash != scope.token_hash
        || record.owner.owner_node != node
        || Path::new(&record.owner.runtime_root) != scope.root
        || !cleared.iter().any(|(lease, execution)| {
            uuid::Uuid::parse_str(&record.execution_nonce).ok() == Some(*execution)
                && uuid::Uuid::parse_str(&turn_nonce).ok() == Some(lease.key.nonce)
        })
        || crate::services::herdr_launch::unplaced::launch_in_flight(&record.execution_nonce)
        || mailbox_active(channel).await?
    {
        return Ok(());
    }
    let write = sqlx::query(
        "UPDATE sessions s SET active_turn_nonce=NULL, status='disconnected'
          WHERE id=$1 AND hosted_execution=$2 AND active_turn_nonce=$3 AND active_dispatch_id IS NULL
            AND provider=$4 AND identity_kind='discord_channel' AND channel_id=$5
            AND discord_token_hash=$6 AND (instance_id IS NULL OR instance_id=$7)
            AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)
            AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id<>s.id
              AND other.provider=s.provider AND other.identity_kind=s.identity_kind
              AND other.channel_id=s.channel_id)",
    ).bind(row).bind(raw).bind(turn_nonce)
        .bind(scope.provider.as_str()).bind(channel_key).bind(scope.token_hash).bind(node)
        .execute(scope.pool);
    super::guarded(gate, epoch, write, || Ok(()))
        .await
        .map_err(|error| format!("{error:?}"))?
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(unix)]
async fn finish_unbound<O>(
    scope: &RecoveryScope<'_>,
    snapshot: &BootChannels,
    (gate, epoch): (&Arc<crate::services::tui_o::ownership::OwnershipGate>, u64),
    (channel, node): (u64, &str),
    (observe, permit): (
        &(impl Fn(u64) -> O + Sync),
        &(impl Fn(u64) -> Result<Option<BootHost>, String> + Sync),
    ),
) -> Result<(), String>
where
    O: Future<Output = Result<Option<RecoveryTurn>, String>> + Send,
{
    use super::recovery::seal_unbound;
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;

    let Some(turn) = observe(channel)
        .await?
        .filter(|turn| turn.restarted && turn.lease.key.destination.get() == channel)
    else {
        return Ok(());
    };
    if !selected_destination(snapshot, channel).await {
        return Ok(());
    }
    let mut resolved_source = None;
    loop {
        let mut tx = scope
            .pool
            .begin()
            .await
            .map_err(|error| error.to_string())?;
        let rows: Vec<Option<Value>> = sqlx::query_scalar(
            "SELECT s.hosted_execution FROM sessions s
              WHERE s.provider=$1 AND s.identity_kind='discord_channel' AND s.channel_id=$2
                AND s.discord_token_hash=$3 AND (s.instance_id IS NULL OR s.instance_id=$4)
                AND s.active_dispatch_id IS NULL AND s.active_turn_nonce IS NULL
                AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id <> s.id
                  AND other.provider=s.provider AND other.identity_kind=s.identity_kind
                  AND other.channel_id=s.channel_id)
              LIMIT 2 FOR UPDATE OF s NOWAIT",
        )
        .bind(scope.provider.as_str())
        .bind(channel.to_string())
        .bind(scope.token_hash)
        .bind(node)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        let [raw] = rows.as_slice() else {
            return Ok(());
        };
        let same_turn = |current: RecoveryTurn| {
            current.restarted && current.lease == turn.lease && current.execution == turn.execution
        };
        let nonce = turn.execution.simple().to_string();
        let exact_owner = |record: &HostedExecution| {
            record.owner.provider == scope.provider.as_str()
                && record.owner.channel_id == channel.to_string()
                && record.owner.discord_token_hash == scope.token_hash
                && record.owner.owner_node == node
                && Path::new(&record.owner.runtime_root) == scope.root
        };
        if !observe(channel).await?.is_some_and(same_turn) {
            return Ok(());
        }
        let unbound = match HostedRecord::decode(raw.as_ref()) {
            HostedRecord::Legacy => {
                resolved_source.is_none()
                    && no_local_launch(scope.root, turn.execution)
                        .map_err(|error| error.to_string())?
            }
            HostedRecord::Known(record)
                if resolved_source.is_none()
                    && record.state == HostedState::Pending
                    && exact_owner(&record)
                    && record.execution_nonce == nonce
                    && record.source_ref.initial_source.is_some() =>
            {
                tx.rollback().await.map_err(|error| error.to_string())?;
                let source = record.source_ref.clone();
                if !unadmitted(scope.root, &turn, &record).await?
                    || !observe(channel).await?.is_some_and(same_turn)
                {
                    return Ok(());
                }
                let Some(host) = permit(channel)? else {
                    return Ok(());
                };
                if !super::producer::retire_unadmitted_pending(
                    scope.pool,
                    *record,
                    (gate, epoch),
                    host,
                )
                .await?
                {
                    return Ok(());
                }
                resolved_source = Some(source);
                continue;
            }
            HostedRecord::Known(record)
                if record.state == HostedState::Retired && exact_owner(&record) =>
            {
                if record.execution_nonce == nonce {
                    resolved_source
                        .as_ref()
                        .is_none_or(|source| source == &record.source_ref)
                        && unadmitted(scope.root, &turn, &record).await?
                } else {
                    resolved_source.is_none()
                        && no_local_launch(scope.root, turn.execution)
                            .map_err(|error| error.to_string())?
                }
            }
            HostedRecord::Known(_) => false,
            HostedRecord::Unknown(_) => false,
        };
        if !unbound || !observe(channel).await?.is_some_and(same_turn) {
            return Ok(());
        }
        seal_unbound(scope.root, gate, epoch, turn.lease, turn.execution)
            .map_err(|error| format!("{error:?}"))?;
        tx.rollback().await.map_err(|error| error.to_string())?;
        return Ok(());
    }
}

#[cfg(unix)]
async fn unadmitted(
    root: &Path,
    turn: &RecoveryTurn,
    record: &HostedExecution,
) -> Result<bool, String> {
    if record.source_ref.initial_source.is_none() {
        return no_local_launch(root, turn.execution).map_err(|error| error.to_string());
    }
    if crate::services::herdr_launch::unplaced::launch_in_flight(&record.execution_nonce) {
        return Ok(false);
    }
    let (record, key) = (record.clone(), turn.lease.key);
    tokio::task::spawn_blocking(move || {
        crate::services::agy_acp::relay::launch::RelayLaunch::unadmitted_for_recovery(
            (
                &record.owner.runtime_root,
                &record.execution_nonce,
                &record.owner.owner_node,
            ),
            record.source_ref.initial_source.as_deref(),
            (key.destination, key.nonce),
        )
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())
}

#[cfg(unix)]
fn no_local_launch(root: &Path, execution: uuid::Uuid) -> std::io::Result<bool> {
    let nonce = execution.simple().to_string();
    if execution.is_nil() || crate::services::herdr_launch::unplaced::launch_in_flight(&nonce) {
        return Ok(false);
    }
    let mut dir = root.to_owned();
    for part in ["ar", &nonce, "relay"] {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(false),
        }
    }
    Ok(false)
}
