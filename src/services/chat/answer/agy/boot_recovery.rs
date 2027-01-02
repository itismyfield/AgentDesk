use super::autonomous::{Relay, owns, watched};
use super::producer::BootHost;
pub use super::recovery::RecoveryScope;
use super::recovery::{Recovery, RelayAccess, ScreenRecovery, recover, screen_record, screen_turn};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedRecord, HostedState, SourceRef,
};
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::dialect::Dialect;
use crate::services::session_host::{
    HostLiveness, HostRecovery, registry,
    thread_host::{RecordedSeat, recorded_seat},
    thread_launch::placed_elsewhere,
};
use crate::services::tui_o::channel_policy::BootChannels;
use crate::services::tui_o::cutover::{self, intake_route::relay_gate};
use crate::services::tui_o::ownership::OwnershipGate;
use serde_json::Value;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn scan_journal_custody(provider: &ProviderKind) -> Result<(), String> {
    if Dialect::named(provider.as_str()).is_some()
        && let Some(root) = crate::config::runtime_root()
    {
        match crate::services::tui_o::store::agy_delivery::journal_channels(&root) {
            Ok(journals) => super::record_custody_scan(&root, journals),
            Err(error) if *provider == ProviderKind::Antigravity => {
                return Err(format!("{error:?}"));
            }
            Err(error) => tracing::warn!(?error, "recorded journals could not be listed"),
        }
    }
    Ok(())
}

pub async fn bound_executions(
    scope: &RecoveryScope<'_>,
) -> Result<Vec<(u64, uuid::Uuid, HostedExecution, Value)>, sqlx::Error> {
    let node = crate::config::session_hosts::local_node();
    let records = local_records(scope, HostedState::Bound, node.as_deref(), None).await?;
    Ok(records
        .into_iter()
        .filter_map(|(record, raw, _)| {
            Some((
                record.owner.channel_id.parse().ok()?,
                uuid::Uuid::parse_str(&record.execution_nonce).ok()?,
                record,
                raw,
            ))
        })
        .collect())
}

type LocalRecord = (
    HostedExecution,
    Value,
    Option<(super::Unfinished, Option<String>)>,
);

async fn local_records(
    scope: &RecoveryScope<'_>,
    state: HostedState,
    node: Option<&str>,
    only: Option<u64>,
) -> Result<Vec<LocalRecord>, sqlx::Error> {
    type Row = (String, Value, Option<String>, Option<String>);
    let screens = state == HostedState::Bound && *scope.provider == ProviderKind::Antigravity;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT channel_id, hosted_execution, raw_provider_session_id, active_turn_nonce::text
         FROM sessions WHERE provider=$1 AND identity_kind='discord_channel'
         AND discord_token_hash=$2 AND channel_id IS NOT NULL AND instance_id=$3 AND ($4::text IS NULL OR channel_id=$4)
         AND hosted_execution->'state'=$5 AND (hosted_execution->'source_ref'->>'initial_source' IS NOT NULL OR $6)",
    ).bind(scope.provider.as_str()).bind(scope.token_hash).bind(node).bind(only.map(|id| id.to_string())).bind(sqlx::types::Json(state)).bind(screens).fetch_all(scope.pool).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(channel, raw, selector, active)| {
            let channel = channel.parse().ok()?;
            let HostedRecord::Known(record) = HostedRecord::decode(Some(&raw)) else {
                return None;
            };
            if !scope.owns(&record, channel, node) {
                return None;
            }
            let screen = match &record.source_ref.initial_source {
                Some(_) => None,
                None => Some((screen_turn(scope.root, &record, channel, active)?, selector)),
            };
            Some((*record, raw, screen))
        })
        .collect())
}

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

pub(super) fn verified_relay(record: &HostedExecution, nonce: uuid::Uuid) -> Option<Relay> {
    let (channel, log, dir) = relay_source(record)?;
    let root = Path::new(&record.owner.runtime_root).canonicalize().ok()?;
    if !dir.canonicalize().ok()?.starts_with(root) {
        return None;
    }
    let header = crate::services::agy_acp::relay::Prefix::header(&dir, log).ok()?;
    (header.destination == channel
        && header.execution_nonce == nonce
        && header.owner_node.as_deref() == Some(record.owner.owner_node.as_str()))
    .then_some((dir, header))
}

type HostRead = Box<dyn FnOnce(&HostedExecution) -> Option<HostRecovery> + Send>;

pub(super) fn host_read(record: &HostedExecution) -> HostRead {
    if record.direct {
        return Box::new(|record| match registry::recorded_root_liveness(record) {
            HostLiveness::Live => Some(HostRecovery::SameExecution),
            HostLiveness::DeadOrAbsent => Some(HostRecovery::Gone),
            HostLiveness::ProbeError => None,
        });
    }
    #[cfg(unix)]
    {
        let reader = registry::reader_of(record);
        Box::new(move |record| {
            reader.map(|reader| crate::services::session_host::recover(record, reader.as_ref()))
        })
    }
    #[cfg(windows)]
    Box::new(|_| None)
}

fn moved(snapshot: &BootChannels, channel: u64, record: &HostedExecution) -> bool {
    snapshot.relay_target(channel).is_some_and(|target| {
        let seat = recorded_seat(channel, target.logical_channel(), &record.owner.provider);
        placed_elsewhere(record, seat.as_ref().and_then(RecordedSeat::core))
    })
}

pub(super) fn fence(
    snapshot: &BootChannels,
    provider: &ProviderKind,
    channel: u64,
) -> Option<(Arc<OwnershipGate>, u64)> {
    let gate = relay_gate(snapshot, provider.as_str(), channel)?;
    let epoch = gate.current().epoch()?;
    Some((gate, epoch))
}

pub struct RecoveryTurn {
    pub lease: super::TurnLease,
    pub execution: uuid::Uuid,
    pub cancel: Option<Arc<crate::services::provider::CancelToken>>,
    pub restarted: bool,
    pub waiting: bool,
}

pub fn restart_token(lease: super::TurnLease) -> Arc<crate::services::provider::CancelToken> {
    Arc::new(
        crate::services::provider::CancelToken::from_persisted_turn_nonce(Some(
            lease.key.nonce.to_string(),
        )),
    )
}

pub(super) async fn recovery_fence(
    snapshot: &BootChannels,
    provider: &ProviderKind,
    channel: u64,
) -> Option<(Arc<OwnershipGate>, u64)> {
    if snapshot.receives(channel) {
        return fence(snapshot, provider, channel);
    }
    if *provider != ProviderKind::Antigravity
        && let Some(current) = fence(snapshot, provider, channel)
    {
        return Some(current);
    }
    if channel == 0 || snapshot.configured_binding(channel) {
        return None;
    }
    let lookup = cutover::channel_lookup(provider.as_str())?;
    let read = lookup(channel).await.ok()??;
    if read.id.get() != channel {
        return None;
    }
    let parent =
        crate::services::session_host::surface_policy::VerifiedSurface::checked_parent(&read)?;
    snapshot.receives(parent).then_some(())?;
    if snapshot.agy_target(parent).is_some() {
        snapshot.record_agy_thread(&read).then_some(())?;
    } else {
        cutover::record_thread_child(&read).then_some(())?;
    }
    fence(snapshot, provider, channel)
}

pub(super) async fn check_owner(
    pool: &sqlx::PgPool,
    record: &HostedExecution,
    raw: &Value,
    timer: Option<super::TurnLease>,
) -> Result<bool, sqlx::Error> {
    record
        .claim_turn_pg(pool, raw, timer.map(|turn| turn.key.nonce.to_string()))
        .await
}

fn checked<T, E: std::fmt::Debug>(
    result: Result<T, E>,
    channel: Option<u64>,
    why: &str,
) -> Option<T> {
    result
        .inspect_err(|error| tracing::warn!(channel, ?error, "{why}"))
        .ok()
}

pub async fn recover_pending<P, O, M>(
    scope: RecoveryScope<'_>,
    only: Option<u64>,
    connect: impl Future<Output = Option<P>> + Send,
    lease: &impl crate::services::tui_o::writer::DeliveryLease,
    projection: &(impl super::Projection + Sync),
    (observe, mailbox_active): (
        impl Fn(u64) -> O + Send + Sync,
        impl Fn(u64) -> M + Send + Sync,
    ),
    permit: impl Fn(u64) -> Result<Option<BootHost>, String> + Send + Sync,
) -> Vec<Relay>
where
    P: super::live::LatePort,
    O: Future<Output = Result<Option<RecoveryTurn>, String>> + Send,
    M: Future<Output = Result<bool, String>> + Send,
{
    use super::{finish_recorded, recovery::sealed_plans};
    use crate::services::agy_acp::relay::output::pending_timer;
    use crate::services::tui_o::store::agy_delivery::listed_channels;

    let RecoveryScope {
        root,
        pool,
        provider,
        token_hash,
    } = scope;
    let mut settled = Vec::new();
    if !super::idle_scan_complete(root) {
        return settled;
    }
    let Some(snapshot) = cutover::boot_snapshot() else {
        return settled;
    };
    let streams = *provider != ProviderKind::Antigravity;
    if !streams && !snapshot.agy_acp_enabled() && snapshot.agy_channels().is_empty() {
        return settled;
    }
    let node = crate::config::session_hosts::local_node();
    take_over_pending(
        &scope,
        (&snapshot, node.as_deref(), only),
        (&mailbox_active, &permit),
    )
    .await;
    let mut records = checked(
        local_records(&scope, HostedState::Bound, node.as_deref(), only).await,
        only,
        "agy recorded rows could not be read",
    )
    .unwrap_or_default();
    records.sort_by_key(|(_, _, screen)| screen.is_some());
    let observed = async |channel| {
        checked(
            observe(channel).await,
            Some(channel),
            "agy recovery mailbox could not be verified",
        )
    };
    let mut connect = std::pin::pin!(connect);
    let transport = tokio::sync::OnceCell::new();
    for (record, raw, screen) in records {
        let Ok(channel) = record.owner.channel_id.parse() else {
            continue;
        };
        let Ok(nonce) = uuid::Uuid::parse_str(&record.execution_nonce) else {
            continue;
        };
        let Some((gate, epoch)) = recovery_fence(&snapshot, provider, channel).await else {
            continue;
        };
        let still_owned = async |record: &HostedExecution, timer| {
            let check = check_owner(pool, record, &raw, timer);
            let Ok(owner) = super::replay::guarded(&gate, epoch, check, || Ok(())).await else {
                return false;
            };
            checked(
                owner,
                Some(channel),
                "agy recovery execution could not be rechecked",
            ) == Some(true)
        };
        if let Some((turn, selector)) = screen {
            let Some(Some(current)) = observed(channel).await else {
                continue;
            };
            if current.execution != nonce || current.lease != turn.lease {
                continue;
            }
            let pending = connect.as_mut();
            let Some(port) = transport.get_or_init(move || pending).await.as_ref() else {
                break;
            };
            if !still_owned(&record, None).await {
                continue;
            }
            let Some(host) = super::producer::hosted_screen(&record, &gate, None) else {
                continue;
            };
            let screen = ScreenRecovery {
                pool,
                record: &record,
                turn,
                selector: selector.as_deref(),
                host: &host,
            };
            let resume = recover(
                (root, channel),
                Recovery::Screen(screen),
                (&gate, epoch),
                (current.cancel.as_ref(), false),
                port,
                lease,
                projection,
            );
            checked(resume.await, Some(channel), "agy screen recovery held");
            continue;
        }
        let moved = moved(&snapshot, channel, &record);
        let independent = streams && !moved;
        let read_host = (!independent).then(|| host_read(&record));
        let scope_root = root.to_owned();
        let candidate = tokio::task::spawn_blocking(move || {
            let (dir, header) = verified_relay(&record, nonce)?;
            let timer = if !streams && super::idle_clear(&scope_root, channel, nonce) {
                let timer = pending_timer(&scope_root, &dir, &header).ok()?;
                if timer.is_none() && !moved {
                    return None;
                }
                timer
            } else {
                None
            };
            let host = read_host.and_then(|read| read(&record));
            Some((dir, header, host, record, timer))
        })
        .await
        .ok()
        .flatten();
        let Some((dir, header, host, record, timer)) = candidate else {
            continue;
        };
        let retiring = moved
            && timer.is_none()
            && matches!(host, Some(HostRecovery::Gone))
            && super::producer::can_reattach(root, channel, nonce, false, &record);
        let transition = if timer.is_some() || retiring {
            let Ok(Some(hold)) = permit(channel) else {
                continue;
            };
            if !matches!(mailbox_active(channel).await, Ok(false))
                || !super::pending_for(root, channel, provider.as_str(), false)
                    .is_ok_and(|v| v.is_empty())
                || !streams && pending_timer(root, &dir, &header) != Ok(timer)
            {
                continue;
            }
            Some(hold)
        } else {
            None
        };
        if independent && only.is_some() {
            let deadline =
                tokio::time::Instant::now() + crate::services::tui_o::writer::deliver::POST_TIMEOUT;
            if super::recovery::wait_for_channel_writers(
                root.to_owned(),
                provider.as_str(),
                channel,
                deadline,
            )
            .await
            .is_err()
            {
                continue;
            }
        }
        if !still_owned(&record, timer).await {
            continue;
        }
        if retiring && let Some(host) = transition {
            let resolved = super::producer::recover_execution(pool, record, (&gate, epoch), host);
            checked(
                resolved.await,
                Some(channel),
                "moved recorded execution is still held",
            );
            continue;
        }
        if let Some(timer) = timer
            && super::LiveReplay::reserve_recorded(
                root,
                &gate,
                epoch,
                timer,
                (nonce, &[], None),
                None,
            )
            .is_err()
        {
            continue;
        }
        drop(transition);
        let pending = connect.as_mut();
        let Some(port) = transport.get_or_init(move || pending).await.as_ref() else {
            break;
        };
        let Some(turn) = observed(channel).await else {
            continue;
        };
        let (cancel, waiting) = match turn.as_ref() {
            Some(turn) if turn.execution == nonce => (turn.cancel.as_ref(), turn.waiting),
            Some(turn) if turn.cancel.is_some() => continue,
            _ => (None, false),
        };
        let follow = only.is_some() && cancel.is_some();
        let access = if independent {
            RelayAccess::Journal
        } else {
            RelayAccess::Host(host)
        };
        let relay = Recovery::Relay(&dir, &header, access, follow);
        let at = (root, channel);
        let turn = (cancel, waiting);
        match recover(at, relay, (&gate, epoch), turn, port, lease, projection).await {
            Ok(true) if streams => settled.push((dir, header)),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(channel, ?error, "agy delivery custody recovery held");
            }
        }
    }
    if only.is_some() {
        return settled;
    }
    let journals = checked(
        listed_channels(root),
        None,
        "agy sealed custody destinations could not be read",
    )
    .unwrap_or_default();
    let mut owned = Vec::new();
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
        let channels = checked(
            channels,
            None,
            "agy unsent custody owners could not be read",
        )
        .unwrap_or_default();
        owned = channels
            .into_iter()
            .filter_map(|value| value.parse::<u64>().ok())
            .filter(|channel| !streams || journals.contains(channel))
            .collect();
        for &channel in &owned {
            if let Err(error) = finish_unbound(
                &scope,
                &snapshot,
                (channel, node),
                (&observe, &permit),
                None,
            )
            .await
            {
                tracing::warn!(channel, %error, "agy pre-prompt custody could not be settled");
            }
        }
    }
    for channel in journals {
        if streams && !owned.contains(&channel) {
            continue;
        }
        let Some((gate, epoch)) = recovery_fence(&snapshot, provider, channel).await else {
            continue;
        };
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
        let plans = checked(
            sealed_plans(root, channel, provider.as_str()),
            Some(channel),
            "agy sealed custody could not be read",
        )
        .unwrap_or_default();
        if plans.is_empty() {
            continue;
        }
        let conflict = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions
              WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                AND (discord_token_hash IS DISTINCT FROM $3
                     OR (instance_id IS NOT NULL AND instance_id IS DISTINCT FROM $4)))",
        )
        .bind(provider.as_str())
        .bind(channel.to_string())
        .bind(token_hash)
        .bind(node.as_deref())
        .fetch_one(pool)
        .await;
        if checked(
            conflict,
            Some(channel),
            "agy sealed custody owner could not be rechecked",
        ) != Some(false)
        {
            continue;
        }
        let pending = connect.as_mut();
        let Some(port) = transport.get_or_init(move || pending).await.as_ref() else {
            continue;
        };
        let Some(current) = observed(channel).await else {
            continue;
        };
        for plan in plans.into_iter().filter(|plan| !owns(plan.key)) {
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
    settled
}

async fn take_over_pending<M>(
    scope: &RecoveryScope<'_>,
    (snapshot, node, only): (&BootChannels, Option<&str>, Option<u64>),
    (mailbox_active, permit): (
        &(impl Fn(u64) -> M + Sync),
        &(impl Fn(u64) -> Result<Option<BootHost>, String> + Sync),
    ),
) where
    M: Future<Output = Result<bool, String>> + Send,
{
    let records = checked(
        local_records(scope, HostedState::Pending, node, only).await,
        only,
        "unbound recorded launches could not be read",
    )
    .unwrap_or_default();
    for (record, ..) in records {
        let Some((channel, ..)) = relay_source(&record) else {
            continue;
        };
        let Some((gate, epoch)) = recovery_fence(snapshot, scope.provider, channel).await else {
            continue;
        };
        let displaced = moved(snapshot, channel, &record);
        if !displaced {
            let pending = record.clone();
            let live = tokio::task::spawn_blocking(move || {
                crate::services::hosted_launch::relay_inactive(&pending).is_ok_and(|ended| !ended)
            });
            if !live.await.unwrap_or(false) {
                continue;
            }
        }
        let Ok(Some(host)) = permit(channel) else {
            continue;
        };
        if !matches!(mailbox_active(channel).await, Ok(false))
            || displaced
                && !super::pending_for(scope.root, channel, scope.provider.as_str(), false)
                    .is_ok_and(|v| v.is_empty())
        {
            continue;
        }
        let resolved = super::producer::recover_execution(scope.pool, record, (&gate, epoch), host);
        checked(
            resolved.await,
            Some(channel),
            "recorded launch still waits for its evidence",
        );
    }
}

pub async fn stop_autonomous(
    scope: &RecoveryScope<'_>,
    channel: u64,
) -> Result<Option<bool>, String> {
    if let Some(stopped) = super::autonomous::stop_for(channel, scope.provider.as_str()).await {
        return Ok(Some(stopped));
    }
    let node = crate::config::session_hosts::local_node();
    let records = local_records(scope, HostedState::Bound, node.as_deref(), Some(channel))
        .await
        .map_err(|error| error.to_string())?;
    let relay = records.iter().find(|(_, _, screen)| screen.is_none());
    let Some((_, log_id, dir)) = relay.and_then(|(r, ..)| relay_source(r)) else {
        return Ok(None);
    };
    let header = crate::services::agy_acp::relay::Prefix::header(&dir, log_id)
        .map_err(|error| error.to_string())?;
    let gate =
        cutover::with_boot_channels(|boot| relay_gate(boot?, scope.provider.as_str(), channel))
            .ok_or("agy stop authority is missing")?;
    super::autonomous::stop_unwatched(&(dir, header), &gate).await
}

pub async fn close_orphaned<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&OwnershipGate, u64),
    channel: u64,
    explicit_clear: bool,
    mailbox_active: &(impl Fn(u64) -> O + Sync),
) -> Result<(), String>
where
    O: Future<Output = Result<bool, String>> + Send,
{
    use crate::services::hosted_launch::unplaced::launch_in_flight;
    let node = crate::config::session_hosts::local_node();
    if explicit_clear && *scope.provider == ProviderKind::Antigravity {
        super::autonomous::signal_screen(channel, false);
    }
    let turns = super::pending_for(scope.root, channel, scope.provider.as_str(), true)
        .map_err(|error| format!("{error:?}"))?;
    for turn in turns
        .into_iter()
        .filter(|turn| explicit_clear || !turn.sealed && !watched(channel, turn.execution))
    {
        let nonce = turn.execution.simple().to_string();
        let mut retry = super::recovery::LockRetry::new(
            tokio::time::Instant::now() + std::time::Duration::from_millis(200),
        );
        loop {
            if launch_in_flight(&nonce) || mailbox_active(channel).await? {
                break;
            }
            let mut tx = scope
                .pool
                .begin()
                .await
                .map_err(|error| error.to_string())?;
            let closed = close_orphan_locked(
                scope,
                (gate, epoch),
                (turn, explicit_clear),
                node.as_deref(),
                mailbox_active,
                &mut tx,
            )
            .await;
            tx.rollback().await.map_err(|error| error.to_string())?;
            match closed? {
                Some(Err(error)) => {
                    if explicit_clear || !error.would_block() || !retry.wait().await {
                        return Err(format!("{error:?}"));
                    }
                }
                Some(Ok(_)) | None => break,
            }
        }
    }
    Ok(())
}

async fn close_orphan_locked<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&OwnershipGate, u64),
    (turn, explicit_clear): (super::Unfinished, bool),
    node: Option<&str>,
    mailbox_active: &(impl Fn(u64) -> O + Sync),
    tx: &mut sqlx::PgConnection,
) -> Result<Option<Result<bool, crate::services::tui_o::store::StoreError>>, String>
where
    O: Future<Output = Result<bool, String>> + Send,
{
    type Row = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<Value>,
    );
    let channel = turn.lease.key.destination.get();
    let mut screen = false;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT discord_token_hash, instance_id, active_turn_nonce::text, hosted_execution
           FROM sessions WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
          LIMIT 2 FOR UPDATE NOWAIT",
    )
    .bind(scope.provider.as_str())
    .bind(channel.to_string())
    .fetch_all(tx)
    .await
    .map_err(|error| error.to_string())?;
    let orphaned = match rows.as_slice() {
        [] => true,
        [(token, executor, active, raw)]
            if token.as_deref() == Some(scope.token_hash)
                && executor.as_deref().is_none_or(|id| Some(id) == node) =>
        {
            let awaiting_unbound = !explicit_clear
                && turn.empty_reservation
                && active.as_ref().is_none_or(|nonce| {
                    *scope.provider == ProviderKind::Antigravity
                        && nonce == &turn.lease.key.nonce.to_string()
                });
            match HostedRecord::decode(raw.as_ref()) {
                HostedRecord::Legacy => active.is_none() && !awaiting_unbound,
                HostedRecord::Known(record)
                    if !explicit_clear
                        && !record.is_recorded()
                        && scope.owns(&record, channel, node)
                        && record.execution_nonce == turn.execution.simple().to_string() =>
                {
                    if screen_record(&record) {
                        return Ok(None);
                    }
                    screen = super::producer::screen_at_rest(&record).await;
                    screen
                }
                HostedRecord::Known(record) if scope.owns(&record, channel, node) => {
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
    if !orphaned
        || crate::services::hosted_launch::unplaced::launch_in_flight(
            &turn.execution.simple().to_string(),
        )
        || mailbox_active(channel).await?
    {
        return Ok(None);
    }
    if screen {
        let sealed = super::recovery::seal_interrupted(scope.root, gate, epoch, &turn);
        return Ok(Some(sealed));
    }
    let closed = super::recovery::close_turn(scope.root, gate, epoch, turn, !explicit_clear);
    Ok(Some(closed))
}

pub async fn reconcile_cleared<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&OwnershipGate, u64),
    channel: u64,
    expected_execution: Option<uuid::Uuid>,
    mailbox_active: &(impl Fn(u64) -> O + Sync),
) -> Result<(), String>
where
    O: Future<Output = Result<bool, String>> + Send,
{
    let Some(node) = crate::config::session_hosts::local_node() else {
        return Ok(());
    };
    let cleared: Vec<_> =
        super::recovery::cleared_turns(scope.root, channel, scope.provider.as_str())
            .map_err(|error| format!("{error:?}"))?
            .into_iter()
            .filter(|(_, execution)| {
                expected_execution.is_none_or(|expected| expected == *execution)
            })
            .collect();
    if cleared.is_empty() || mailbox_active(channel).await? {
        return Ok(());
    }
    let archive_finished =
        async |cleared: &[(super::replay::TurnLease, uuid::Uuid)]| -> Result<(), String> {
            for (lease, execution) in cleared {
                let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions
                WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                  AND discord_token_hash=$3 AND (replace(active_turn_nonce,'-','')=$4
                  OR replay_session_held(current_replay_receipt_id,active_dispatch_id)
                  OR (replace(hosted_execution->>'execution_nonce','-','')=$5 AND hosted_execution->>'state' IN ('pending','bound'))))")
                .bind(scope.provider.as_str()).bind(channel.to_string()).bind(scope.token_hash)
                .bind(lease.key.nonce.simple().to_string()).bind(execution.simple().to_string())
                .fetch_one(scope.pool).await.map_err(|e|e.to_string())?;
                if !held && !mailbox_active(channel).await? {
                    gate.admit(|current| {
                        (current == epoch).then(|| {
                            crate::services::tui_o::store::agy_delivery::finish_clear(
                                scope.root,
                                scope.provider.as_str(),
                                *lease,
                                *execution,
                            )
                        })
                    })
                    .flatten()
                    .transpose()
                    .map_err(|e| format!("{e:?}"))?;
                }
            }
            Ok(())
        };
    let channel_key = channel.to_string();
    let sql = "SELECT id, active_turn_nonce, hosted_execution
                FROM sessions s WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                  AND discord_token_hash=$3 AND (instance_id IS NULL OR instance_id=$4)
                  AND active_turn_nonce IS NOT NULL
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
        return archive_finished(&cleared).await;
    };
    let HostedRecord::Known(record) = HostedRecord::decode(Some(&raw)) else {
        return Ok(());
    };
    if record.state != HostedState::Retired
        || !scope.owns(&record, channel, Some(&node))
        || !cleared.iter().any(|(lease, execution)| {
            uuid::Uuid::parse_str(&record.execution_nonce).ok() == Some(*execution)
                && uuid::Uuid::parse_str(&turn_nonce).ok() == Some(lease.key.nonce)
        })
        || crate::services::hosted_launch::unplaced::launch_in_flight(&record.execution_nonce)
        || mailbox_active(channel).await?
    {
        return Ok(());
    }
    let orphan = crate::db::dispatched_sessions::recorded_turn::RecordedTurn {
        channel_id: &channel_key,
        discord_token_hash: scope.token_hash,
        turn_nonce: &turn_nonce,
    };
    let write = orphan.disconnect_retired_pg(scope.pool, (row, raw), (scope.provider, &node));
    super::replay::guarded(gate, epoch, write, || Ok(()))
        .await
        .map_err(|error| format!("{error:?}"))?
        .map_err(|error| error.to_string())?;
    archive_finished(&cleared).await
}

enum Unbound {
    Done,
    Pending(Box<HostedExecution>),
    Cancelled,
}

pub(super) async fn finish_unbound<O>(
    scope: &RecoveryScope<'_>,
    snapshot: &BootChannels,
    (channel, node): (u64, &str),
    (observe, permit): (
        &(impl Fn(u64) -> O + Sync),
        &(impl Fn(u64) -> Result<Option<BootHost>, String> + Sync),
    ),
    cancel: Option<&RecoveryTurn>,
) -> Result<bool, String>
where
    O: Future<Output = Result<Option<RecoveryTurn>, String>> + Send,
{
    let Some(turn) = observe(channel)
        .await?
        .filter(|turn| turn.restarted && turn.lease.key.destination.get() == channel)
    else {
        return Ok(false);
    };
    if cancel.is_some_and(|expected| !expected.same(&turn)) {
        return Ok(false);
    }
    let Some((gate, epoch)) = recovery_fence(snapshot, scope.provider, channel).await else {
        return Ok(false);
    };
    let mut resolved_source = None;
    loop {
        let mut tx = scope
            .pool
            .begin()
            .await
            .map_err(|error| error.to_string())?;
        let pending = settle_unbound_locked(
            scope,
            (&gate, epoch),
            (&turn, node, cancel.is_some()),
            resolved_source.as_ref(),
            observe,
            &mut tx,
        )
        .await;
        tx.rollback().await.map_err(|error| error.to_string())?;
        let record = match pending? {
            Unbound::Done => return Ok(false),
            Unbound::Cancelled => {
                let settle = turn.lease.settle_session(
                    scope.pool,
                    scope.token_hash,
                    Some(turn.execution),
                    None,
                );
                super::replay::guarded(&gate, epoch, settle, || Ok(()))
                    .await
                    .map_err(|error| format!("{error:?}"))??;
                return Ok(true);
            }
            Unbound::Pending(record) => record,
        };
        let source = record.source_ref.clone();
        if !turn.unadmitted(scope.root, &record).await?
            || !observe(channel).await?.is_some_and(|now| turn.same(&now))
        {
            return Ok(false);
        }
        let Some(host) = permit(channel)? else {
            return Ok(false);
        };
        let resolved =
            super::producer::recover_execution(scope.pool, *record, (&gate, epoch), host);
        if resolved.await? != HostedState::Retired {
            return Ok(false);
        }
        resolved_source = Some(source);
    }
}

async fn settle_unbound_locked<O>(
    scope: &RecoveryScope<'_>,
    (gate, epoch): (&OwnershipGate, u64),
    (turn, node, cancel): (&RecoveryTurn, &str, bool),
    resolved_source: Option<&SourceRef>,
    observe: &(impl Fn(u64) -> O + Sync),
    tx: &mut sqlx::PgConnection,
) -> Result<Unbound, String>
where
    O: Future<Output = Result<Option<RecoveryTurn>, String>> + Send,
{
    let channel = turn.lease.key.destination.get();
    let rows: Vec<Option<Value>> = sqlx::query_scalar(
        "SELECT s.hosted_execution FROM sessions s
          WHERE s.provider=$1 AND s.identity_kind='discord_channel' AND s.channel_id=$2
            AND s.discord_token_hash=$3 AND (s.instance_id IS NULL OR s.instance_id=$4)
            AND (NOT $6 AND s.active_turn_nonce IS NULL OR
                (s.provider='antigravity' AND s.active_turn_nonce=$5 AND s.instance_id=$4 AND s.closed_at IS NULL
                 AND s.status IN ('turn_active','working') AND s.active_dispatch_id IS NULL
                 AND s.active_turn_delivery_outbox_id IS NULL
                 AND NOT replay_session_held(s.current_replay_receipt_id,s.active_dispatch_id)
                 AND (s.hosted_execution IS NULL OR NOT $6 AND s.hosted_execution->>'execution_nonce'=$7)))
            AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id <> s.id
              AND other.provider=s.provider AND other.identity_kind=s.identity_kind
              AND other.channel_id=s.channel_id)
          LIMIT 2 FOR UPDATE OF s NOWAIT",
    )
    .bind(scope.provider.as_str())
    .bind(channel.to_string())
    .bind(scope.token_hash)
    .bind(node)
    .bind(turn.lease.key.nonce.to_string())
    .bind(cancel)
    .bind(turn.execution.simple().to_string())
    .fetch_all(tx)
    .await
    .map_err(|error| error.to_string())?;
    let [raw] = rows.as_slice() else {
        return Ok(Unbound::Done);
    };
    let nonce = turn.execution.simple().to_string();
    if !observe(channel).await?.is_some_and(|now| turn.same(&now)) {
        return Ok(Unbound::Done);
    }
    let unbound = match HostedRecord::decode(raw.as_ref()) {
        HostedRecord::Legacy => resolved_source.is_none() && turn.no_local_launch(scope.root)?,
        HostedRecord::Known(record)
            if resolved_source.is_none()
                && record.state == HostedState::Pending
                && scope.owns(&record, channel, Some(node))
                && record.execution_nonce == nonce
                && record.source_ref.initial_source.is_some() =>
        {
            return Ok(Unbound::Pending(record));
        }
        HostedRecord::Known(record)
            if record.state == HostedState::Retired && scope.owns(&record, channel, Some(node)) =>
        {
            if record.execution_nonce == nonce {
                resolved_source.is_none_or(|source| source == &record.source_ref)
                    && turn.unadmitted(scope.root, &record).await?
            } else {
                resolved_source.is_none() && turn.no_local_launch(scope.root)?
            }
        }
        HostedRecord::Known(_) | HostedRecord::Unknown(_) => false,
    };
    if unbound && let Some(now) = observe(channel).await?.filter(|now| turn.same(now)) {
        if cancel {
            let turns = super::pending_for(scope.root, channel, scope.provider.as_str(), false)
                .map_err(|e| format!("{e:?}"))?;
            if let [open] = turns.as_slice()
                && open.lease == turn.lease
                && open.execution == turn.execution
                && open.empty_reservation
                && super::recovery::close_turn(scope.root, gate, epoch, *open, true)
                    .map_err(|e| format!("{e:?}"))?
            {
                return Ok(Unbound::Cancelled);
            }
            return Ok(Unbound::Done);
        }
        let source = (now.lease, now.execution);
        super::recovery::seal_unbound(scope.root, gate, epoch, source, now.waiting)
            .map_err(|error| format!("{error:?}"))?;
    }
    Ok(Unbound::Done)
}
