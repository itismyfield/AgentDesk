use super::boot_recovery::RecoveryTurn;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::recorded_steering::cancel_recovered;
use crate::services::chat::{
    SharedData,
    agy_delivery::{LatePort, autonomous, boot_recovery, projection::AgyProjection, stop_screen},
    status::relay_state::lease::{DeliveryLeaseCell, LeaseToken},
};
use crate::services::tui_o::writer::DeliveryLease;
use futures::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub use recorded::RecordedPort;

mod recorded {
    use super::super::{Evidence, LatePort, LiveTransport, Piece, Post, Transport};
    use crate::services::chat::shared_state::PortFuture;
    use crate::services::tui_o::alarm::AlarmRouter;
    use crate::services::tui_o::writer::PostedAnswer;
    use std::num::NonZeroU64;
    use std::sync::Arc;

    type DisplayAnswer = dyn for<'a> Fn(u64, Option<(i64, i64)>, &'a str) -> PortFuture<'a, Option<String>>
        + Send
        + Sync;
    type Answer = dyn Fn(u64, i64, Option<PostedAnswer>) + Send + Sync;
    type Publish = dyn for<'a> Fn(u64, &'a Piece) -> PortFuture<'a, Post> + Send + Sync;
    type Edit =
        dyn for<'a> Fn(u64, NonZeroU64, &'a Piece, &'a Piece) -> PortFuture<'a, Post> + Send + Sync;
    type History = dyn Fn(u64, Option<NonZeroU64>) -> PortFuture<'static, Result<Vec<Evidence>, String>>
        + Send
        + Sync;
    type Activity = dyn Fn(u64, NonZeroU64) -> PortFuture<'static, Result<Option<Evidence>, String>>
        + Send
        + Sync;

    #[derive(Clone)]
    pub struct RecordedPort {
        store: Option<(sqlx::PgPool, String)>,
        display: Arc<DisplayAnswer>,
        answer: Arc<Answer>,
        bot: Option<NonZeroU64>,
        alarms: Arc<dyn Fn() -> Option<AlarmRouter> + Send + Sync>,
        publish: Arc<Publish>,
        edit: Arc<Edit>,
        history: Arc<History>,
        activity: Arc<Activity>,
        access: Arc<dyn Fn(u64) -> PortFuture<'static, Result<(), String>> + Send + Sync>,
    }

    impl RecordedPort {
        pub fn bind(port: impl LatePort) -> Self {
            let port = Arc::new(port);
            let alarms = port.clone();
            let publish = port.clone();
            let edit = port.clone();
            let history = port.clone();
            let activity = port.clone();
            let answer = port.clone();
            let display = port.clone();
            Self {
                store: port
                    .channel_store()
                    .map(|(pool, p)| (pool.clone(), p.into())),
                display: Arc::new(move |ch, at, text| {
                    let port = display.clone();
                    Box::pin(async move { port.answer_display(ch, at, text).await })
                }),
                answer: Arc::new(move |ch, at, post| answer.recorded_answer(ch, at, post)),
                bot: port.bot(),
                alarms: Arc::new(move || alarms.alarm_router()),
                publish: Arc::new(move |channel, piece| {
                    let port = publish.clone();
                    Box::pin(async move { port.post(channel, piece).await })
                }),
                edit: Arc::new(move |channel, id, previous, next| {
                    let port = edit.clone();
                    Box::pin(async move { port.edit_activity(channel, id, previous, next).await })
                }),
                history: Arc::new(move |channel, before| {
                    let port = history.clone();
                    Box::pin(async move { port.history_before(channel, before).await })
                }),
                activity: Arc::new(move |channel, id| {
                    let port = activity.clone();
                    Box::pin(async move { port.activity(channel, id).await })
                }),
                access: Arc::new(move |channel| {
                    let port = port.clone();
                    Box::pin(async move { port.check_history_access(channel).await })
                }),
            }
        }
    }

    impl Transport for RecordedPort {
        fn channel_store(&self) -> Option<(&sqlx::PgPool, &str)> {
            self.store.as_ref().map(|(pool, p)| (pool, p.as_str()))
        }

        async fn answer_display(
            &self,
            channel: u64,
            turn: Option<(i64, i64)>,
            text: &str,
        ) -> Option<String> {
            (self.display)(channel, turn, text).await
        }

        fn recorded_answer(&self, channel: u64, start: i64, posted: Option<PostedAnswer>) {
            (self.answer)(channel, start, posted);
        }

        fn bot(&self) -> Option<NonZeroU64> {
            self.bot
        }
        fn alarm_router(&self) -> Option<AlarmRouter> {
            (self.alarms)()
        }
        async fn post(&self, channel: u64, piece: &Piece) -> Post {
            (self.publish)(channel, piece).await
        }
        async fn history_before(
            &self,
            channel: u64,
            before: Option<NonZeroU64>,
        ) -> Result<Vec<Evidence>, String> {
            (self.history)(channel, before).await
        }
        async fn check_history_access(&self, channel: u64) -> Result<(), String> {
            (self.access)(channel).await
        }
    }

    impl LiveTransport for RecordedPort {
        async fn activity(&self, channel: u64, id: NonZeroU64) -> Result<Option<Evidence>, String> {
            (self.activity)(channel, id).await
        }
        async fn edit_activity(
            &self,
            channel: u64,
            id: NonZeroU64,
            previous: &Piece,
            next: &Piece,
        ) -> Post {
            (self.edit)(channel, id, previous, next).await
        }
    }
}

pub async fn recover_channels<P: LatePort>(
    shared: &Arc<SharedData>,
    only: Option<u64>,
    connect: impl Future<Output = Option<P>> + Send,
) -> Vec<autonomous::Relay> {
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return Vec::new();
    };
    let scope = boot_recovery::RecoveryScope {
        root: &root,
        pool,
        provider: &shared.provider,
        token_hash: &shared.token_hash,
    };
    let leases = || ChannelLeases::from_shared(shared.clone());
    let ports = || (leases(), AgyProjection(shared.clone()));
    #[cfg(unix)]
    let connect = {
        use futures::FutureExt;
        let port = connect.map(|p| p.map(Arc::new)).shared();
        if shared.provider == ProviderKind::Antigravity {
            let _ = autonomous::screens::restore(&scope, ports, only, port.clone()).await;
        }
        async move { port.await.map(|p| p.late_port()) }
    };
    let (lease, projection) = ports();
    Box::pin(boot_recovery::recover_pending(
        scope,
        only,
        connect,
        &lease,
        &projection,
        (
            |channel| observe_turn(shared, channel),
            |channel| shared.has_active_recorded_mailbox(channel),
        ),
        |channel| shared.try_agy_boot_host(channel).map(Some),
    ))
    .await
}

impl SharedData {
    #[cfg(unix)]
    pub(in crate::services::chat) async fn settle_deleted_agy(
        self: &Arc<Self>,
        channel: ChannelId,
        limit: Duration,
    ) -> Result<(), String> {
        use super::{
            Effect::{ReleaseLease, SettleSession},
            Projection, recovery,
        };
        use crate::services::chat::shared_state::channel::ReadMode;
        use crate::services::tui_o::cutover::{
            intake_route::deleted_relay_fence, with_boot_channels,
        };
        let root = crate::config::runtime_root().ok_or("runtime root is missing")?;
        let id = channel.get();
        let problem = |error| format!("{error:?}");
        if super::has_clear_work(&root, id, self.provider.as_str()).map_err(problem)?
            && let Some(io) = self.turn_io()
            && let Ok(Err(error)) =
                tokio::time::timeout(limit, (io.read)(channel, ReadMode::Direct)).await
            && error.missing
        {
            let (gate, epoch) =
                with_boot_channels(|boot| deleted_relay_fence(boot?, self.provider.as_str(), id))
                    .ok_or("agy release authority unavailable")?;
            for turn in
                super::pending_for(&root, id, self.provider.as_str(), true).map_err(problem)?
            {
                recovery::close_turn(&root, &gate, epoch, turn, false).map_err(problem)?;
            }
            let projection = AgyProjection(self.clone());
            for (lease, execution) in
                recovery::cleared_turns(&root, id, self.provider.as_str()).map_err(problem)?
            {
                for effect in [SettleSession(Some(execution), None), ReleaseLease] {
                    let apply = projection.apply(lease, effect);
                    super::replay::guarded(&gate, epoch, apply, || Ok(()))
                        .await
                        .map_err(|e| format!("{e:?}"))??;
                }
            }
        }
        Ok(())
    }

    pub(in crate::services::chat) async fn cancel_restarted_agy(
        &self,
        channel: u64,
    ) -> Result<Option<bool>, String> {
        let Some(turn) = observe_turn(self, channel).await? else {
            let (Some(pool), Some(root)) = (self.pg_pool.as_ref(), crate::config::runtime_root())
            else {
                return Ok(None);
            };
            if self.provider == ProviderKind::Antigravity {
                return Ok(None);
            }
            let scope = boot_recovery::RecoveryScope {
                root: &root,
                pool,
                provider: &self.provider,
                token_hash: &self.token_hash,
            };
            return boot_recovery::stop_autonomous(&scope, channel).await;
        };
        if !turn.restarted {
            return Ok(Some(false));
        }
        if cancel_recovered(turn.lease.key, turn.execution) {
            return Ok(Some(true));
        }
        let (Some(pool), Some(node), Some(root)) = (
            self.pg_pool.as_ref(),
            crate::config::session_hosts::local_node(),
            crate::config::runtime_root(),
        ) else {
            return Err("agy recorded cancellation owner unavailable".into());
        };
        let stopped = stop_screen(pool, &self.token_hash, channel, turn.execution).await;
        if stopped.is_some() {
            return Ok(stopped);
        }
        if self.provider == ProviderKind::Antigravity
            && super::idle_scan_complete(&root)
            && let Some(snapshot) = crate::services::tui_o::cutover::boot_snapshot()
        {
            let scope = boot_recovery::RecoveryScope {
                root: &root,
                pool,
                provider: &self.provider,
                token_hash: &self.token_hash,
            };
            if boot_recovery::finish_unbound(
                &scope,
                &snapshot,
                (channel, &node),
                (&|id| observe_turn(self, id), &|id| {
                    self.try_agy_boot_host(id).map(Some)
                }),
                Some(&turn),
            )
            .await?
            {
                return Ok(Some(true));
            }
        }
        adk_runtime::services::session_forwarding::acp_cancel::cancel_recovered_local(
            pool,
            (&self.token_hash, &node, &root),
            turn.lease.key.destination,
            (turn.execution, turn.lease.key.nonce),
            crate::services::queue::cancel_recorded_acp_mailbox,
        )
        .await
        .map(Some)
        .map_err(|error| error.to_string())
    }
}

impl RecoveryTurn {
    pub(super) fn same(&self, current: &Self) -> bool {
        current.restarted && current.lease == self.lease && current.execution == self.execution
    }

    pub(super) async fn unadmitted(
        &self,
        root: &Path,
        record: &HostedExecution,
    ) -> Result<bool, String> {
        if record.source_ref.initial_source.is_none() {
            return self.no_local_launch(root);
        }
        if crate::services::hosted_launch::unplaced::launch_in_flight(&record.execution_nonce) {
            return Ok(false);
        }
        let (record, key) = (record.clone(), self.lease.key);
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

    pub(super) fn no_local_launch(&self, root: &Path) -> Result<bool, String> {
        let execution = self.execution;
        let nonce = execution.simple().to_string();
        if execution.is_nil() || crate::services::hosted_launch::unplaced::launch_in_flight(&nonce)
        {
            return Ok(false);
        }
        let mut dir = root.to_owned();
        for part in ["ar", &nonce] {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
                Err(error) => return Err(error.to_string()),
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Ok(false),
            }
        }
        for entry in ["process.json", "relay"] {
            match std::fs::symlink_metadata(dir.join(entry)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
                Ok(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    pub async fn recorded_end(
        &self,
        scope: &boot_recovery::RecoveryScope<'_>,
        record: HostedExecution,
        raw: serde_json::Value,
    ) -> bool {
        use crate::services::agy_acp::relay::output::RecordedPrompt;
        use crate::services::session_host::HostRecovery;
        let (key, execution) = (self.lease.key, self.execution);
        let read_host = (*scope.provider == ProviderKind::Antigravity)
            .then(|| boot_recovery::host_read(&record));
        let Ok(Some(record)) = tokio::task::spawn_blocking(move || {
            let (dir, header) = boot_recovery::verified_relay(&record, execution)?;
            let check_exit = read_host.is_none_or(|read| read(&record) == Some(HostRecovery::Gone));
            let prompt = RecordedPrompt::read_for_recovery(&dir, &header, key, check_exit)
                .ok()?
                .0?;
            (prompt.ownership() == (key, execution) && prompt.terminal.is_some()).then_some(record)
        })
        .await
        else {
            return false;
        };
        let channel = key.destination.get();
        let settle = async {
            let snapshot = crate::services::tui_o::cutover::boot_snapshot()?;
            let (gate, epoch) =
                boot_recovery::recovery_fence(&snapshot, scope.provider, channel).await?;
            let (pool, hash) = (scope.pool, scope.token_hash);
            let apply = async {
                let owned = boot_recovery::check_owner(pool, &record, &raw, None);
                owned.await.ok()?.then_some(())?;
                let close = self.lease.settle_session(pool, hash, Some(execution), None);
                close.await.ok()
            };
            let held = super::replay::guarded(&gate, epoch, apply, || Ok(()));
            held.await.ok()?
        };
        if settle.await.is_none() {
            tracing::warn!(channel, "agy session settlement held for replay");
        }
        true
    }
}

pub async fn observe_turn(
    shared: &SharedData,
    channel: u64,
) -> Result<Option<RecoveryTurn>, String> {
    use crate::services::chat::agy_delivery::pending_for;
    use crate::services::turn_orchestrator::{
        queued_head::v2_types::InputLocation, read_channel_queue,
    };
    use uuid::Uuid;

    let root = crate::config::runtime_root().ok_or("agy runtime root is unavailable")?;
    let read = || async {
        let root = root.clone();
        let provider = shared.provider.clone();
        tokio::task::spawn_blocking(move || pending_for(&root, channel, provider.as_str(), false))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("agy recorded custody unreadable: {error:?}"))
    };
    let before = read().await?;
    let snapshot = shared.active_recorded_mailbox(channel).await?;
    let open = read().await?;
    let parse = |value: Option<&str>| {
        value
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|value| !value.is_nil())
    };
    let (turn, cancel) = if let Some(snapshot) = snapshot {
        let (id, nonce, token) = (|| {
            let token = snapshot.cancel_token?;
            let nonce = parse(snapshot.active_turn_nonce.as_deref())?;
            (parse(token.turn_nonce()) == Some(nonce)).then_some((
                snapshot.active_user_message_id?.get(),
                nonce,
                token,
            ))
        })()
        .ok_or("agy recorded mailbox turn changed")?;
        let turn = open
            .into_iter()
            .find(|turn| turn.lease.key.id.get() == id && turn.lease.key.nonce == nonce)
            .ok_or("agy active mailbox has no recorded custody")?;
        (turn, Some(token))
    } else {
        let mut unsealed = open
            .into_iter()
            .filter(|turn| !turn.sealed && before.contains(turn));
        let Some(turn) = unsealed.next() else {
            return Ok(None);
        };
        if unsealed.next().is_some() {
            return Err("agy recorded custody names more than one unsealed turn".into());
        }
        (turn, None)
    };
    let input = turn.lease.key.id.get();
    let channel = ChannelId::new(channel);
    let location = match shared.mailbox_peek(channel) {
        Some(mailbox) => mailbox.v2_input_location(input).await,
        None => Ok(InputLocation::Unobserved),
    };
    let waiting = match location {
        Ok(InputLocation::Queued) => true,
        Ok(InputLocation::Unobserved) => {
            read_channel_queue(&shared.provider, &shared.token_hash, channel)
                .ok()
                .flatten()
                .is_some_and(|queue| {
                    queue.items.iter().any(|item| {
                        item.message_id == input || item.source_message_ids.contains(&input)
                    })
                })
        }
        Ok(InputLocation::Held | InputLocation::Left) | Err(_) => false,
    };
    Ok(Some(RecoveryTurn {
        lease: turn.lease,
        execution: turn.execution,
        restarted: cancel.is_none(),
        cancel,
        waiting,
    }))
}

pub const O_LEASE_TTL: Duration = Duration::from_secs(180);

pub struct ChannelLeases {
    pub(crate) cell_for: Box<dyn Fn(ChannelId) -> Arc<DeliveryLeaseCell> + Send + Sync>,
}

impl ChannelLeases {
    pub fn from_shared(shared: Arc<SharedData>) -> Self {
        Self {
            cell_for: Box::new(move |channel| shared.delivery_lease(channel)),
        }
    }
}

pub struct OLeaseHold {
    cell: Arc<DeliveryLeaseCell>,
    token: LeaseToken,
}

impl Drop for OLeaseHold {
    fn drop(&mut self) {
        self.cell.release(self.token);
    }
}

impl DeliveryLease for ChannelLeases {
    type Held = OLeaseHold;

    fn try_acquire(&self, channel: u64, _serial: u64) -> Option<OLeaseHold> {
        let cell = (self.cell_for)(ChannelId::new(channel));
        let token = cell.acquire(O_LEASE_TTL)?;
        Some(OLeaseHold { cell, token })
    }
}
