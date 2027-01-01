use super::{
    IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission, SourceDisposition,
    TransientIntake, intake_route,
};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::tui_o::{cutover, cutover::intake_route::check_hold, ownership, writer::host};

mod retry {
    #[cfg(all(test, unix))]
    mod tests;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc, LazyLock,
        atomic::{AtomicU8, Ordering},
    };
    use std::time::Duration;

    use dashmap::{DashMap, mapref::entry::Entry};
    use serde::{Deserialize, Serialize};
    use tokio::task::AbortHandle;

    use crate::domain::channel::{MarkedMessage, NoticeMark};
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::domain::outbound::intent::direct_intent;
    use crate::domain::outbound::result::delivery_message_id;
    use crate::domain::outbound::{DeliveryResult, OutboundOperationKey};
    use crate::services::chat::mailbox_ops::mailbox_custody_pending as still_pending;
    use crate::services::chat::runtime_store::{self, AtomicWriteContext, record_lock};
    use crate::services::turn_orchestrator::pending_queue_file_path;
    use tokio::time::{Instant, sleep_until};

    use super::TransientIntake;
    use super::{ProviderKind, intake_route, ownership, queue};
    use crate::services::chat::{SharedData, task_supervisor};

    const OLD_STARTING_NOTICE_TEXT: &str =
        "세션을 준비하는 중이에요. 준비되면 이 글을 바로 처리할게요.";
    const OLD_NOTICE_TEXT: &str =
        "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
    pub const STARTING_NOTICE_TEXT: &str =
        "대화 준비 중이에요. 준비되면 자동으로 전달해요. 바로 처리해요. 따로 하실 일은 없어요.";
    pub const NOTICE_TEXT: &str =
        "연결이 불안정해요. 연결되면 보관한 글을 전달해요. 따로 하실 일은 없어요.";
    pub const RECHECK: Duration = Duration::from_secs(2);
    const DISCORD_TIMEOUT: Duration = Duration::from_secs(5);
    type Source = (String, String, ChannelId, MessageId);
    const GENERAL: u8 = 0;
    const PARENT: u8 = 1;
    pub const NOTICE_ONLY: u8 = 2;
    type ActiveWatch = (AbortHandle, Arc<AtomicU8>);
    static WATCHING: LazyLock<DashMap<Source, ActiveWatch>> = LazyLock::new(DashMap::new);

    #[derive(Deserialize, Serialize)]
    pub struct Notice {
        first_held_ms: i64,
        pub delivery: Delivery,
    }

    #[derive(Clone, Copy, Deserialize, Serialize)]
    pub enum Delivery {
        Waiting,
        Reserved,
        ReservedMarked,
        Posted(u64),
        Cleared,
        DeleteUnavailable,
    }

    impl Delivery {
        fn settled(self) -> bool {
            matches!(
                self,
                Self::Reserved | Self::Cleared | Self::DeleteUnavailable
            )
        }
    }

    pub fn journal_path(
        shared: &SharedData,
        provider: &ProviderKind,
        channel: ChannelId,
        input: MessageId,
    ) -> Option<PathBuf> {
        let queue = pending_queue_file_path(provider, &shared.token_hash, channel)?;
        Some(
            queue
                .with_extension("custody-notices")
                .join(format!("{input}.json")),
        )
    }

    pub async fn update_notice(
        path: &Path,
        update: impl FnOnce(&mut Notice) -> bool + Send + 'static,
    ) -> Result<(Notice, bool), String> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let _lock = record_lock::lock_record_path(&path)?;
            let existing = match std::fs::read_to_string(&path) {
                Ok(json) => Some(serde_json::from_str(&json).map_err(|error| error.to_string())?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.to_string()),
            };
            let new = existing.is_none();
            let mut notice = existing.unwrap_or_else(|| Notice {
                first_held_ms: chrono::Utc::now().timestamp_millis(),
                delivery: Delivery::Waiting,
            });
            let changed = update(&mut notice);
            if new || changed {
                let json = serde_json::to_string(&notice).map_err(|error| error.to_string())?;
                let status = runtime_store::durable_publish::critical_publish_status(
                    &path,
                    &json,
                    AtomicWriteContext::new("discord_pending_queue"),
                )?;
                if status != runtime_store::durable_publish::FlushStatus::Flushed {
                    return Err(format!("custody notice durability unconfirmed: {status:?}"));
                }
            }
            Ok((notice, changed))
        })
        .await
        .map_err(|error| error.to_string())?
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn abort_for_test(
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
    ) -> Option<AbortHandle> {
        let key = (
            shared.token_hash.clone(),
            shared.provider.as_str().to_owned(),
            channel,
            input,
        );
        let task = WATCHING.get(&key)?.0.clone();
        task.abort();
        Some(task)
    }

    struct Watch(Source);

    impl Drop for Watch {
        fn drop(&mut self) {
            WATCHING.remove(&self.0);
        }
    }

    pub(in crate::services::chat::input) fn start(
        shared: &Arc<SharedData>,
        provider: ProviderKind,
        (channel, input): (ChannelId, MessageId),
        reason: Option<TransientIntake>,
        parent_read: bool,
    ) {
        let shared = shared.clone();
        let key = (
            shared.token_hash.clone(),
            provider.as_str().to_owned(),
            channel,
            input,
        );
        let entry = match WATCHING.entry(key.clone()) {
            Entry::Occupied(active) => {
                if parent_read {
                    active.get().1.store(PARENT, Ordering::Release);
                } else if reason.is_some() {
                    let _ = active.get().1.compare_exchange(
                        NOTICE_ONLY,
                        GENERAL,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                return;
            }
            Entry::Vacant(entry) => entry,
        };
        let journal = crate::services::tui_input::input_key::is_discord_key(input.get())
            .then(|| journal_path(&shared, &provider, channel, input))
            .flatten();
        if let Some(reason) = reason {
            tracing::info!(
                provider = provider.as_str(),
                channel_id = channel.get(),
                input_id = input.get(),
                reason_class = "transient",
                ?reason,
                "intake_hold"
            );
        } else if !parent_read && !journal.as_deref().is_some_and(Path::exists) {
            return;
        }
        let watch = Watch(key);
        let parent_mode = Arc::new(AtomicU8::new(if parent_read { PARENT } else { GENERAL }));
        let mode = parent_mode.clone();
        let task = task_supervisor::spawn_observed("transient_intake_retry", async move {
            if parent_read {
                tokio::time::sleep(RECHECK).await;
            }
            let source = (channel, input, reason);
            let recovered = retry(&shared, &provider, source, journal, &mode).await;
            drop(watch);
            if recovered {
                queue::schedule_deferred_idle_queue_kickoff_immediate(
                    shared,
                    provider,
                    channel,
                    "boot custody released",
                );
            }
        });
        entry.insert((task.abort_handle(), parent_mode));
    }

    async fn ready(shared: &SharedData, provider: &ProviderKind, channel: ChannelId) -> bool {
        if ownership::gate(provider.as_str()).current() == ownership::GatewayOwnership::Unknown {
            return false;
        }
        tokio::time::timeout(RECHECK, async {
            if let Some(pool) = &shared.pg_pool {
                match super::super::external::detached(pool, &channel.to_string()).await {
                    Ok(false) => {}
                    read => return read.is_ok(),
                }
            }
            intake_route::classify_input_placement(provider.as_str(), channel.get())
                .await
                .is_ok_and(|route| {
                    !matches!(route, super::IntakeRoute::Hold(_))
                        || intake_route::routed_home(provider.as_str(), channel.get()).is_some()
                })
        })
        .await
        .unwrap_or(false)
    }

    pub async fn retry(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        (channel, input, reason): (ChannelId, MessageId, Option<TransientIntake>),
        journal: Option<PathBuf>,
        parent_mode: &AtomicU8,
    ) -> bool {
        let mut was_ready = false;
        let mut deadline = None;
        let mut noticed = false;
        let mut failed = false;
        loop {
            match still_pending(shared, channel, input).await {
                Some(true) => {}
                None => {
                    if parent_mode.load(Ordering::Acquire) != GENERAL
                        && shared.mailbox_peek(channel).is_none()
                    {
                        return false;
                    }
                    tokio::time::sleep(RECHECK).await;
                    continue;
                }
                Some(false) => {
                    let Some(path) = journal.as_deref().filter(|path| path.exists()) else {
                        return false;
                    };
                    match clear_notice(path, shared, channel, input).await {
                        Ok(true) => return false,
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice cleanup will retry")
                        }
                    }
                    tokio::time::sleep(RECHECK).await;
                    continue;
                }
            }
            let mode = parent_mode.load(Ordering::Acquire);
            if mode == PARENT {
                use crate::services::chat::session_runtime::validate_queued_channel_routing;
                let observe = async {
                    let http = shared.turn_io(channel)?;
                    let settings = shared.settings.read().await.clone();
                    let routed =
                        validate_queued_channel_routing(&http, provider, &settings, channel);
                    routed.await.ok()
                };
                if let Ok(Some(result)) = tokio::time::timeout(RECHECK, observe).await {
                    let recovered = result.is_ok();
                    if !journal.as_deref().is_some_and(Path::exists) {
                        return recovered;
                    }
                    parent_mode.store(NOTICE_ONLY, Ordering::Release);
                    if recovered {
                        queue::schedule_deferred_idle_queue_kickoff_immediate(
                            shared.clone(),
                            provider.clone(),
                            channel,
                            "boot custody recovered",
                        );
                    }
                }
            }
            let startup_failed = intake_route::startup_failed(provider.as_str(), channel.get());
            if startup_failed && !failed {
                tracing::warn!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    input_id = input.get(),
                    reason_class = "permanent",
                    "intake_hold failed"
                );
            }
            failed = startup_failed;
            let available = mode == GENERAL && !failed && ready(shared, provider, channel).await;
            if available && !was_ready {
                tracing::info!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    input_id = input.get(),
                    reason_class = "transient",
                    "intake_hold recovered"
                );
            }
            if mode == GENERAL && (failed || available) {
                queue::schedule_writer_ready_queue_kick(shared.clone(), provider.clone(), channel);
            }
            was_ready = available;
            let now = Instant::now();
            if mode == GENERAL
                && !failed
                && !noticed
                && let Some(path) = &journal
            {
                if deadline.is_none() {
                    match update_notice(path, |_| false).await {
                        Ok((notice, _)) => {
                            let elapsed = chrono::Utc::now()
                                .timestamp_millis()
                                .saturating_sub(notice.first_held_ms)
                                .max(0) as u64;
                            deadline = Some(
                                now + super::super::custody_notice_delay::of(channel)
                                    .saturating_sub(Duration::from_millis(elapsed)),
                            );
                            noticed = notice.delivery.settled()
                                || matches!(notice.delivery, Delivery::Posted(_));
                        }
                        Err(error) => {
                            tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice journal unavailable")
                        }
                    }
                }
                if !noticed && deadline.is_some_and(|deadline| now >= deadline) {
                    let source = (channel, input, reason);
                    match deliver_notice(path, shared, provider, source).await {
                        Ok(posted) => noticed = posted,
                        Err(error) => {
                            tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice remains unsettled")
                        }
                    }
                }
            }
            let next = now + RECHECK;
            sleep_until(
                deadline
                    .filter(|deadline| !failed && !noticed && now < *deadline)
                    .map_or(next, |deadline| next.min(deadline)),
            )
            .await;
        }
    }

    async fn lock_send(
        path: &Path,
        input: MessageId,
    ) -> Result<record_lock::DeliveryRecordLock, String> {
        let send_path = path.with_file_name(format!("{input}.send.json"));
        tokio::task::spawn_blocking(move || record_lock::lock_record_path(&send_path))
            .await
            .map_err(|error| error.to_string())?
    }

    pub async fn deliver_notice(
        path: &Path,
        shared: &SharedData,
        provider: &ProviderKind,
        (channel, input, reason): (ChannelId, MessageId, Option<TransientIntake>),
    ) -> Result<bool, String> {
        let _send = lock_send(path, input).await?;
        if still_pending(shared, channel, input).await != Some(true) {
            return Ok(false);
        }
        let (notice, _) = update_notice(path, |_| false).await?;
        let marker = format!("hold-{input}");
        let delivery = match notice.delivery {
            Delivery::Reserved
            | Delivery::Posted(_)
            | Delivery::Cleared
            | Delivery::DeleteUnavailable => return Ok(true),
            Delivery::ReservedMarked => match find_marked_notice(shared, channel, input)
                .await
                .map_err(|(error, _)| error)?
            {
                Some(id) => Delivery::Posted(id.get()),
                None => Delivery::Waiting,
            },
            Delivery::Waiting => {
                update_notice(path, |notice| {
                    notice.delivery = Delivery::ReservedMarked;
                    true
                })
                .await?;
                let (title, text) = match reason {
                    Some(TransientIntake::WriterStarting) => ("대화 준비", STARTING_NOTICE_TEXT),
                    _ => ("연결 대기", NOTICE_TEXT),
                };
                let mut message = direct_intent(channel, text, false);
                message.nonce = Some(marker.clone());
                let mut embed = crate::domain::outbound::intent::notice_embed(title);
                embed["footer"] = serde_json::json!({"text":marker});
                message.embed = Some(embed);
                match shared.outbound(channel)?.deliver(message).await {
                    DeliveryResult::TransientFailure {
                        reason: error,
                        unsent: true,
                    }
                    | DeliveryResult::PermanentFailure {
                        reason: error,
                        unsent: true,
                    } => {
                        tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice rejected; will retry");
                        Delivery::Waiting
                    }
                    sent => delivery_message_id(sent)?
                        .map(|id| Delivery::Posted(id.get()))
                        .ok_or("custody notice has no message id")?,
                }
            }
        };
        update_notice(path, move |notice| {
            notice.delivery = delivery;
            true
        })
        .await?;
        if let Delivery::Posted(posted) = delivery {
            tracing::info!(
                provider = provider.as_str(),
                channel_id = channel.get(),
                input_id = input.get(),
                notice_id = posted,
                reason_class = "transient",
                notice_kind = "custody",
                "intake_notice_posted"
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn clear_notice(
        path: &Path,
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
    ) -> Result<bool, String> {
        let _send = lock_send(path, input).await?;
        if still_pending(shared, channel, input).await != Some(false) {
            return Ok(false);
        }
        let (notice, _) = update_notice(path, |_| false).await?;
        if notice.delivery.settled() {
            return Ok(true);
        }
        let delivery = match delete_notice(shared, channel, input, notice.delivery).await {
            Ok(id) => {
                if let Some(id) = id {
                    tracing::info!(
                        provider = shared.provider.as_str(),
                        channel_id = channel.get(),
                        input_id = input.get(),
                        notice_id = id.get(),
                        notice_kind = "custody",
                        "intake_notice_cleared"
                    );
                }
                Delivery::Cleared
            }
            Err((error, true)) => {
                tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice cleanup unavailable");
                Delivery::DeleteUnavailable
            }
            Err((error, false)) => return Err(error),
        };
        update_notice(path, move |notice| {
            notice.delivery = delivery;
            true
        })
        .await?;
        Ok(true)
    }

    async fn delete_notice(
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
        delivery: Delivery,
    ) -> Result<Option<MessageId>, (String, bool)> {
        let posted = match delivery {
            Delivery::Posted(id) => Some(MessageId::new(id)),
            Delivery::ReservedMarked => find_marked_notice(shared, channel, input).await?,
            _ => None,
        };
        if let Some(id) = posted {
            let outbound = shared.outbound(channel).map_err(|error| (error, false))?;
            let delete = OutboundOperationKey::Delete { message_id: id };
            let intent = direct_intent(channel, "", false).with_operation(delete);
            match tokio::time::timeout(DISCORD_TIMEOUT, outbound.deliver(intent)).await {
                Err(_) => return Err(("custody notice delete timed out".into(), false)),
                Ok(DeliveryResult::PermanentFailure { reason, .. }) => return Err((reason, true)),
                Ok(DeliveryResult::TransientFailure { reason, .. }) => return Err((reason, false)),
                Ok(_) => {}
            }
        }
        Ok(posted)
    }

    async fn find_marked_notice(
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
    ) -> Result<Option<MessageId>, (String, bool)> {
        let wanted = MarkedMessage {
            channel,
            after: input,
            mark: NoticeMark::Footer {
                texts: &[
                    NOTICE_TEXT,
                    STARTING_NOTICE_TEXT,
                    OLD_NOTICE_TEXT,
                    OLD_STARTING_NOTICE_TEXT,
                    "대화를 준비하고 있어요. 준비되면 바로 처리해요. 따로 하실 일은 없어요.",
                    "연결이 불안정해 글을 보관했어요. 연결되면 이어서 처리해요. 따로 하실 일은 없어요.",
                ],
                footer: format!("hold-{input}"),
            },
        };
        let find = (shared.messenger(channel).marked_message)(&shared.http, wanted);
        tokio::time::timeout(DISCORD_TIMEOUT, find)
            .await
            .unwrap_or_else(|_| Err(("custody notice history lookup timed out".into(), false)))
    }
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_support {
    pub use super::retry::{
        Delivery, NOTICE_ONLY, NOTICE_TEXT, STARTING_NOTICE_TEXT, clear_notice, deliver_notice,
        journal_path, retry, update_notice,
    };
}

pub(super) fn watch_transient(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: TransientIntake,
) {
    let req = &submission.request;
    watch_source(
        deps.shared,
        submission.provider.clone(),
        (req.channel_id, req.user_msg_id),
        Some(reason),
        false,
    );
}

pub use retry::RECHECK;
pub(in crate::services::chat::input) use retry::start as watch_source;

pub(super) fn watch_queued_notices(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    intervention: &crate::services::turn_orchestrator::Intervention,
) {
    watch_notice_sources(
        deps.shared,
        provider,
        channel,
        intervention.message_id,
        intervention.source_message_ids.iter().copied(),
    );
}

pub(in crate::services::chat) fn watch_notice_sources(
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    head: crate::domain::ids::MessageId,
    sources: impl IntoIterator<Item = crate::domain::ids::MessageId>,
) {
    for input in std::iter::once(head).chain(sources) {
        retry::start(shared, provider.clone(), (channel, input), None, false);
    }
}

fn priority_generation(reason: TransientIntake, channel: u64) -> Option<u64> {
    (reason == TransientIntake::WriterStarting)
        .then(|| host::process_readiness().hosted_by(channel))
        .flatten()
}

pub(in crate::services::chat) async fn writer_boot_held(
    shared: Option<&std::sync::Arc<crate::services::chat::SharedData>>,
    provider: &ProviderKind,
    channel: u64,
    input: crate::domain::ids::MessageId,
) -> bool {
    match intake_route::classify_input_placement(provider.as_str(), channel).await {
        Err(reason) => {
            if let Some(generation) = priority_generation(reason, channel) {
                host::prioritize_waiting_input(
                    provider.as_str(),
                    (channel, generation),
                    input.get(),
                );
            }
            if let Some(shared) = shared
                && queue::transport::QueueTransport::from_runtime(shared, ChannelId::new(channel))
                    .is_some()
            {
                retry::start(
                    shared,
                    provider.clone(),
                    (ChannelId::new(channel), input),
                    Some(reason),
                    false,
                );
            }
            true
        }
        Ok(IntakeRoute::Hold(detail)) => check_hold(provider.as_str(), channel, &detail).is_ok(),
        _ => false,
    }
}

enum Custody {
    Ordinary,
    Local(queue::EnqueueCustody),
    Foreign,
    Unconfirmed,
    Refused(IntakeBlockedReason),
}

async fn custody_authority(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: Option<TransientIntake>,
) -> Result<Custody, sqlx::Error> {
    use crate::services::cluster::{intake_router_hook::owner_record, node_registry};
    use crate::services::tui_o::channel_policy::Site;
    let provider = submission.provider.as_str();
    let channel = submission.request.channel_id.get();
    if intake_route::unread_writer(provider, channel).is_some() {
        return Ok(Custody::Foreign);
    }
    if matches!(
        reason,
        Some(TransientIntake::Postgres(_) | TransientIntake::ExecutionRead)
    ) && intake_route::route(provider, channel) == IntakeRoute::Unselected
    {
        return Ok(Custody::Ordinary);
    }
    let Some(snapshot) = cutover::boot_snapshot().filter(|boot| {
        intake_route::provider_kind(provider).is_some_and(|kind| boot.kind(channel) == Some(kind))
    }) else {
        return Ok(Custody::Unconfirmed);
    };
    let published = node_registry::SELF_INSTANCE_ID.get().map(String::as_str);
    let Some(local) = snapshot.configured_id().or(published) else {
        return Ok(Custody::Unconfirmed);
    };
    if published.is_some_and(|id| id != local) {
        return Ok(Custody::Unconfirmed);
    }
    let Some(pool) = deps.shared.pg_pool.as_ref() else {
        return Ok(Custody::Unconfirmed);
    };
    let id = owner_record::OwnerIdentity::new(provider, &channel.to_string());
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    owner_record::custody::lock(&mut tx, &id).await?;
    let owner = owner_record::read_latest_owner_in_tx(&mut tx, &id).await?;
    if let Some(owner) = &owner {
        if owner.status != "active" || owner.owner_instance_id.trim().is_empty() {
            return Ok(Custody::Unconfirmed);
        }
        if owner.owner_instance_id != local {
            return Ok(Custody::Foreign);
        }
    }
    if intake_route::unread_writer(provider, channel).is_some() {
        return Ok(Custody::Foreign);
    }
    let view = snapshot.execution_for(channel, provider);
    let permit = view.as_ref().and_then(|view| view.verified());
    if let Some(permit) = &permit {
        if permit.identity != id
            || permit.executor != local
            || owner
                .as_ref()
                .is_none_or(|row| row.generation != permit.generation)
        {
            return Ok(Custody::Unconfirmed);
        }
    } else if !matches!(snapshot.site(channel), Site::Home)
        || (view.is_some()
            && (owner.is_none() || !matches!(reason, Some(TransientIntake::ExecutionRead))))
    {
        return Ok(Custody::Unconfirmed);
    }
    let fence = queue::EnqueueCustody {
        transaction: tx,
        gateway: ownership::gate(provider),
        execution: permit.map(|permit| permit.gate()),
        needs_gateway: owner.is_none(),
    };
    if !fence.current() {
        return Ok(Custody::Unconfirmed);
    }
    if host::channel_startup_failure(channel).is_some() {
        fence.transaction.rollback().await?;
        return Ok(Custody::Refused(IntakeBlockedReason::WriterStartupFailed));
    }
    Ok(Custody::Local(fence))
}

pub(super) async fn retain(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    prepared: Result<PendingUploads, IntakeBlockedReason>,
) -> Result<SourceDisposition, crate::services::chat::Error> {
    let provider = submission.provider.clone();
    let channel = submission.request.channel_id;
    let result = commit_writer_custody(deps, submission, prepared, None).await?;
    if result == SourceDisposition::Checkpoint && host::channel_accepts(channel.get()) {
        queue::schedule_writer_ready_queue_kick(deps.shared.clone(), provider, channel);
    }
    Ok(result)
}

pub(super) async fn retain_transient(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    reason: TransientIntake,
) -> Result<SourceDisposition, crate::services::chat::Error> {
    use crate::services::cluster::attachment_transfer::AttachmentMessageIdentity;
    let priority = match submission.origin {
        super::IntakeOrigin::LiveMessage
        | super::IntakeOrigin::RawAttachment
        | super::IntakeOrigin::SlashSkill => {
            priority_generation(reason, submission.request.channel_id.get())
        }
        super::IntakeOrigin::QueuedDrain(_) => None,
    };
    let prepared = if submission.attachments.is_empty() {
        Ok(Vec::new())
    } else {
        let request = &submission.request;
        let identity = AttachmentMessageIdentity {
            provider: submission.provider.as_str().into(),
            channel_id: request.channel_id.to_string(),
            user_msg_id: request.user_msg_id.to_string(),
        };
        (deps.shared.runtime_ports.prepare_attachments)(None, identity, &submission.attachments)
            .await
            .map_err(super::admission::attachment_failure)
    };
    let provider = submission.provider.clone();
    let source = (
        submission.request.channel_id,
        submission.request.user_msg_id,
    );
    let result = commit_writer_custody(deps, submission, prepared, Some(reason)).await?;
    if result != SourceDisposition::Checkpoint {
        return Ok(result);
    }
    if let Some(generation) = priority {
        host::prioritize_waiting_input(
            provider.as_str(),
            (source.0.get(), generation),
            source.1.get(),
        );
    }
    retry::start(deps.shared, provider, source, Some(reason), false);
    Ok(result)
}

async fn commit_writer_custody(
    deps: &IntakeDeps<'_>,
    mut submission: IntakeSubmission,
    prepared: Result<PendingUploads, IntakeBlockedReason>,
    reason: Option<TransientIntake>,
) -> Result<SourceDisposition, crate::services::chat::Error> {
    use super::SourceDisposition::{Checkpoint, LeaveUnread};
    use crate::services::chat::input::lost_notice::notify_if_lost;
    use crate::services::turn_orchestrator::EnqueueRefusalReason;
    if matches!(submission.origin, super::IntakeOrigin::QueuedDrain(_)) {
        return Ok(LeaveUnread);
    }
    let channel = submission.request.channel_id.get();
    let custody = match custody_authority(deps, &submission, reason).await {
        Ok(Custody::Ordinary) => None,
        Ok(Custody::Local(tx)) => Some(tx),
        Ok(Custody::Foreign | Custody::Unconfirmed) => return Ok(LeaveUnread),
        Ok(Custody::Refused(reason)) => return refuse(deps, &submission, reason).await,
        Err(error) => {
            tracing::warn!(channel, %error, "writer custody unconfirmed; leaving input unread");
            return Ok(LeaveUnread);
        }
    };
    match prepared {
        Ok(uploads) => submission.preloaded_uploads.extend(uploads),
        Err(reason) => {
            if let Some(tx) = custody {
                tx.transaction.rollback().await?;
                return refuse(deps, &submission, reason).await;
            }
            return Err(format!("{reason:?}").into());
        }
    }
    submission.attachments.clear();
    let local = custody.is_some();
    let provider = submission.provider.clone();
    let request = submission.request.clone();
    let Some(outcome) = super::enqueue_live_submission(deps, submission, true, custody).await
    else {
        return Ok(LeaveUnread);
    };
    if local
        && let Some(refusal) = outcome.refusal_reason
        && refusal != EnqueueRefusalReason::SupersededByClear
    {
        return Ok(
            if refusal == EnqueueRefusalReason::SourceIdAlreadyQueued
                && outcome.persistence_error.is_none()
                && durable_original(deps.shared, &provider, &request).await
            {
                Checkpoint
            } else {
                LeaveUnread
            },
        );
    }
    if super::live_enqueue_committed(&outcome) {
        return Ok(Checkpoint);
    }
    let why = reason.map_or_else(|| "writer is held".into(), |reason| format!("{reason:?}"));
    if outcome.owner_pending {
        return if local {
            Ok(LeaveUnread)
        } else {
            Err(format!("{why}; channel {channel} awaits custody confirmation").into())
        };
    }
    let ids = (request.channel_id, request.user_msg_id);
    let lost = notify_if_lost(deps.shared, ids, &outcome, "writer_custody");
    Box::pin(lost).await;
    Err(format!("{why}; channel {channel} refused custody").into())
}

async fn durable_original(
    shared: &crate::services::chat::SharedData,
    provider: &ProviderKind,
    request: &super::super::start::IntakeRequest,
) -> bool {
    let provider = provider.clone();
    let token = shared.token_hash.clone();
    let channel = request.channel_id;
    let author = request.request_owner;
    let message = request.user_msg_id;
    let sources = request.source_message_ids.clone();
    tokio::task::spawn_blocking(move || {
        crate::services::turn_orchestrator::read_channel_queue(&provider, &token, channel)
            .is_ok_and(|queue| {
                queue.is_some_and(|queue| {
                    queue.items.iter().any(|item| {
                        let stored = |id: crate::domain::ids::MessageId| {
                            item.message_id == id.get()
                                || item.source_message_ids.contains(&id.get())
                        };
                        item.author_id == author.get()
                            && stored(message)
                            && sources.iter().copied().all(stored)
                    })
                })
            })
    })
    .await
    .unwrap_or(false)
}

async fn refuse(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: IntakeBlockedReason,
) -> Result<SourceDisposition, crate::services::chat::Error> {
    let notice = super::BlockedNotice::Refused(None);
    Ok(super::notify_blocked_intake(deps, submission, &reason, notice).await)
}

#[cfg(any(test, feature = "test-support"))]
pub use retry::abort_for_test as abort_transient_watch_for_test;
