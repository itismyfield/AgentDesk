//! Only the existing O Hold branch retains input here; ordinary local execution is unchanged.
use super::{
    IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission, SourceDisposition,
    TransientIntake, intake_route,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::queue_io;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::{channel_policy::Site, ownership::GatewayOwnership};
use crate::services::tui_o::{cutover, ownership, writer::host};

mod retry {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, LazyLock};
    use std::time::Duration;

    use dashmap::{DashMap, mapref::entry::Entry};
    use serde::{Deserialize, Serialize};
    use tokio::task::AbortHandle;

    use crate::services::discord::outbound::raw_output::RequestError;
    use crate::services::discord::runtime_store::{self, AtomicWriteContext, record_lock};
    use crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path;
    use poise::serenity_prelude::{self as serenity, ChannelId, Http, MessageId};
    use tokio::time::{Instant, sleep_until};

    use super::TransientIntake;
    use super::{ProviderKind, intake_route, ownership, queue_io};
    use crate::services::discord::{SharedData, task_supervisor};

    const NOTICE_AFTER: Duration = Duration::from_secs(30);
    const NOTICE_TEXT: &str =
        "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
    const RECHECK: Duration = Duration::from_secs(2);
    const DISCORD_TIMEOUT: Duration = Duration::from_secs(5);
    type Source = (String, String, ChannelId, MessageId);
    static WATCHING: LazyLock<DashMap<Source, AbortHandle>> = LazyLock::new(DashMap::new);

    #[derive(Deserialize, Serialize)]
    struct Notice {
        first_held_ms: i64,
        delivery: Delivery,
    }

    #[derive(Clone, Copy, Deserialize, Serialize)]
    enum Delivery {
        Waiting,
        // The first journal format had no per-input marker on Discord. A plain
        // Reserved cannot be reconciled without risking a duplicate.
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

    fn journal_path(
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

    async fn update_notice(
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
    pub(in crate::services::discord) fn abort_for_test(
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
        let task = WATCHING.get(&key)?.clone();
        task.abort();
        Some(task)
    }

    struct Watch(Source);

    impl Drop for Watch {
        fn drop(&mut self) {
            WATCHING.remove(&self.0);
        }
    }

    pub(in crate::services::discord::router::intake_dispatch) fn start(
        (shared, http): (&Arc<SharedData>, &Arc<Http>),
        provider: ProviderKind,
        (channel, input): (ChannelId, MessageId),
        reason: Option<TransientIntake>,
    ) {
        let shared = shared.clone();
        let http = http.clone();
        let key = (
            shared.token_hash.clone(),
            provider.as_str().to_owned(),
            channel,
            input,
        );
        let Entry::Vacant(entry) = WATCHING.entry(key.clone()) else {
            return;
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
        } else if !journal.as_deref().is_some_and(Path::exists) {
            return;
        }
        let watch = Watch(key);
        let task = task_supervisor::spawn_observed("transient_intake_retry", async move {
            let _watch = watch;
            retry(shared, provider, (channel, input), http, journal).await;
        });
        entry.insert(task.abort_handle());
    }

    async fn still_pending(
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
    ) -> Option<bool> {
        let mailbox = shared.mailbox_peek(channel)?;
        let snapshot = mailbox.try_snapshot().await.ok()?;
        if snapshot.v2_queue.is_some() {
            return mailbox
                .v2_request(move |owner| {
                    let owner = owner.as_ref().ok_or("V2 owner unavailable")?;
                    let snapshot = &owner.snapshot;
                    let names = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
                        item.message_id == input.get()
                            || item.source_message_ids.contains(&input.get())
                    };
                    // Custody lasts until the owner settles the input, not only while it is queued.
                    Ok(snapshot.items.iter().any(names)
                        || (snapshot.head_injection.iter())
                            .flat_map(|head| head.members())
                            .any(names)
                        || (snapshot.retained_inputs.iter())
                            .any(|entry| entry.holds_custody(input.get())))
                })
                .await
                .ok();
        }
        Some(
            snapshot.pending_user_dispatch == Some(input)
                || snapshot.pending_user_dispatch_source_ids.contains(&input)
                || snapshot.intervention_queue.iter().any(|item| {
                    item.message_id == input || item.source_message_ids.contains(&input)
                }),
        )
    }

    async fn ready(shared: &SharedData, provider: &ProviderKind, channel: ChannelId) -> bool {
        if ownership::gate(provider.as_str()).current() == ownership::GatewayOwnership::Unknown {
            return false;
        }
        tokio::time::timeout(RECHECK, async {
            if let Some(pool) = &shared.pg_pool
                && sqlx::query("SELECT 1").execute(pool).await.is_err()
            {
                return false;
            }
            intake_route::classify_input_placement(provider.as_str(), channel.get())
                .await
                .is_ok_and(|route| {
                    matches!(
                        route,
                        super::IntakeRoute::Gateway | super::IntakeRoute::Unselected
                    )
                })
        })
        .await
        .unwrap_or(false)
    }

    async fn retry(
        shared: Arc<SharedData>,
        provider: ProviderKind,
        (channel, input): (ChannelId, MessageId),
        http: Arc<Http>,
        journal: Option<PathBuf>,
    ) {
        let mut was_ready = false;
        let mut deadline = None;
        let mut noticed = false;
        let mut failed = false;
        loop {
            match still_pending(&shared, channel, input).await {
                Some(true) => {}
                None => {
                    tokio::time::sleep(RECHECK).await;
                    continue;
                }
                Some(false) => {
                    let Some(path) = journal.as_deref().filter(|path| path.exists()) else {
                        return;
                    };
                    match clear_notice(path, &http, &shared, channel, input).await {
                        Ok(true) => return,
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice cleanup will retry")
                        }
                    }
                    tokio::time::sleep(RECHECK).await;
                    continue;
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
            let available = !failed && ready(&shared, &provider, channel).await;
            if available && !was_ready {
                tracing::info!(
                    provider = provider.as_str(),
                    channel_id = channel.get(),
                    input_id = input.get(),
                    reason_class = "transient",
                    "intake_hold recovered"
                );
            }
            // Placement readiness does not prove that the next admission read will succeed.
            if failed || available {
                queue_io::schedule_writer_ready_queue_kick(
                    shared.clone(),
                    provider.clone(),
                    channel,
                );
            }
            was_ready = available;
            let now = Instant::now();
            if !failed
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
                                now + NOTICE_AFTER.saturating_sub(Duration::from_millis(elapsed)),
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
                    match deliver_notice(path, &http, &shared, &provider, channel, input).await {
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

    async fn deliver_notice(
        path: &Path,
        http: &Http,
        shared: &SharedData,
        provider: &ProviderKind,
        channel: ChannelId,
        input: MessageId,
    ) -> Result<bool, String> {
        // Hold a separate lock through the history read and POST. Another process must not
        // infer absence while this process is still sending the same reservation.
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
            Delivery::ReservedMarked => match find_marked_notice(http, channel, input)
                .await
                .map_err(|error| error.to_string())?
            {
                Some(id) => Delivery::Posted(id.get()),
                None => Delivery::Waiting,
            },
            Delivery::Waiting => {
                // A publication with an unconfirmed directory flush returns an error here.
                // If its rename stuck, the next tick reconciles Reserved against Discord.
                update_notice(path, |notice| {
                    notice.delivery = Delivery::ReservedMarked;
                    true
                })
                .await?;
                let message = serenity::CreateMessage::new()
                    .content(NOTICE_TEXT)
                    .embed(
                        serenity::CreateEmbed::new()
                            .footer(serenity::CreateEmbedFooter::new(&marker)),
                    )
                    .nonce(serenity::model::channel::Nonce::String(marker))
                    .enforce_nonce(true);
                match crate::services::discord::http::dispatch_channel_message(
                    http, channel, message,
                )
                .await
                {
                    Ok(message) => Delivery::Posted(message.id.get()),
                    Err(error) if certainly_unsent(&error) => {
                        tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice rejected; will retry");
                        Delivery::Waiting
                    }
                    Err(error) => return Err(error.to_string()),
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

    async fn clear_notice(
        path: &Path,
        http: &Http,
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
        let delivery = match delete_notice(http, channel, input, notice.delivery).await {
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
            Err(error) if permanently_unavailable(&error) => {
                tracing::warn!(%error, channel_id = channel.get(), input_id = input.get(), "intake custody notice cleanup unavailable");
                Delivery::DeleteUnavailable
            }
            Err(error) => return Err(error.to_string()),
        };
        update_notice(path, move |notice| {
            notice.delivery = delivery;
            true
        })
        .await?;
        Ok(true)
    }

    fn permanently_unavailable(error: &serenity::Error) -> bool {
        matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
            if response.status_code.as_u16() == 403
                || (response.status_code.as_u16() == 404 && response.error.code == 10003))
    }

    async fn delete_notice(
        http: &Http,
        channel: ChannelId,
        input: MessageId,
        delivery: Delivery,
    ) -> serenity::Result<Option<MessageId>> {
        let posted = match delivery {
            Delivery::Posted(id) => Some(MessageId::new(id)),
            Delivery::ReservedMarked => find_marked_notice(http, channel, input).await?,
            _ => None,
        };
        if let Some(id) = posted {
            let result = tokio::time::timeout(
                DISCORD_TIMEOUT,
                crate::services::discord::http::delete_channel_message(http, channel, id),
            )
            .await
            .map_err(|_| serenity::Error::Other("custody notice delete timed out"))?;
            if let Err(error) = result
                && !crate::services::discord::http::is_unknown_message(&error)
            {
                return Err(error);
            }
        }
        Ok(posted)
    }

    async fn find_marked_notice(
        http: &Http,
        channel: ChannelId,
        input: MessageId,
    ) -> serenity::Result<Option<MessageId>> {
        tokio::time::timeout(
            DISCORD_TIMEOUT,
            find_notice(http, channel, input, &format!("hold-{input}")),
        )
        .await
        .map_err(|_| serenity::Error::Other("custody notice history lookup timed out"))?
    }

    fn certainly_unsent(error: &serenity::Error) -> bool {
        error.rejected()
            || matches!(error, serenity::Error::Model(_))
            || matches!(error, serenity::Error::Http(serenity::http::HttpError::Request(error))
                if error.is_connect() || error.is_builder())
    }

    async fn find_notice(
        http: &Http,
        channel: ChannelId,
        input: MessageId,
        marker: &str,
    ) -> serenity::Result<Option<MessageId>> {
        let bot_id = http.get_current_user().await?.id;
        let mut cursor = input;
        loop {
            let messages = channel
                .messages(http, serenity::GetMessages::new().after(cursor).limit(100))
                .await?;
            if let Some(posted) = messages.iter().find(|message| {
                message.author.id == bot_id
                    && message.content == NOTICE_TEXT
                    && message.embeds.iter().any(|embed| {
                        embed
                            .footer
                            .as_ref()
                            .is_some_and(|footer| footer.text == marker)
                    })
            }) {
                return Ok(Some(posted.id));
            }
            if messages.len() < 100 {
                return Ok(None);
            }
            cursor = messages
                .iter()
                .map(|message| message.id)
                .max()
                .filter(|next| *next > cursor)
                .ok_or(serenity::Error::Other(
                    "custody notice history cursor did not advance",
                ))?;
        }
    }
}
pub(super) fn watch_transient(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: TransientIntake,
) {
    let req = &submission.request;
    retry::start(
        (deps.shared, deps.http),
        submission.provider.clone(),
        (req.channel_id, req.user_msg_id),
        Some(reason),
    );
}

/// A recovered queue can drain without taking the transient branch again.
pub(super) fn watch_queued_notices(
    deps: &IntakeDeps<'_>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    intervention: &crate::services::turn_orchestrator::Intervention,
) {
    watch_notice_sources(
        (deps.shared, deps.http),
        provider,
        channel,
        intervention.message_id,
        intervention.source_message_ids.iter().copied(),
    );
}

pub(in crate::services::discord) fn watch_notice_sources(
    transport: (
        &std::sync::Arc<crate::services::discord::SharedData>,
        &std::sync::Arc<poise::serenity_prelude::Http>,
    ),
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    head: poise::serenity_prelude::MessageId,
    sources: impl IntoIterator<Item = poise::serenity_prelude::MessageId>,
) {
    for input in std::iter::once(head).chain(sources) {
        retry::start(transport, provider.clone(), (channel, input), None);
    }
}

pub(in crate::services::discord) const WRITER_HELD: &str = "NotSent(\"writer_boot_held\")";

/// Gateway custody and channel execution use independent gates on managed hosts.
pub(super) fn can_hold(provider: &str, channel: u64) -> bool {
    let gateway = ownership::gate(provider);
    if !matches!(gateway.current(), GatewayOwnership::Owned { .. })
        || host::channel_startup_failure(channel).is_some()
    {
        return false;
    }
    let Some(snapshot) = cutover::boot_snapshot() else {
        return false;
    };
    let Some(kind) = writer_kind(provider) else {
        return false;
    };
    if snapshot.kind(channel) != Some(kind) {
        return false;
    }
    let Some(permit) = snapshot
        .execution(channel)
        .and_then(|view| view.permit.ok())
    else {
        // Only an absent execution view, never a failed one, lets a prelaunch root take custody.
        return snapshot.execution(channel).is_none() && intake_route::prelaunch_reserved(channel);
    };
    permit.identity.provider() == provider
        && permit.identity.raw_channel_id() == channel.to_string()
        && permit.gate().current().epoch().is_some()
}

pub(in crate::services::discord) async fn writer_boot_held(
    shared: Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    provider: &ProviderKind,
    channel: u64,
    input: poise::serenity_prelude::MessageId,
) -> bool {
    if cutover::codex_turn_awaited(channel).is_some() {
        return false;
    }
    match intake_route::classify_input_placement(provider.as_str(), channel).await {
        Err(reason) => {
            if let Some(shared) = shared
                && let Some(transport) = queue_io::transport::QueueTransport::from_runtime(shared)
            {
                let deps = transport.intake_deps(shared);
                retry::start(
                    (deps.shared, deps.http),
                    provider.clone(),
                    (poise::serenity_prelude::ChannelId::new(channel), input),
                    Some(reason),
                );
            }
            true
        }
        Ok(IntakeRoute::Hold(detail)) => {
            !intake_route::fresh_input_refused(&detail) && can_hold(provider.as_str(), channel)
        }
        _ => false,
    }
}

type PendingUploads = crate::services::cluster::attachment_transfer::uploads::PendingUploads;

enum Custody {
    Ordinary,
    Local(queue_io::EnqueueCustody),
    Foreign(String),
    Unconfirmed,
    Refused(String),
}

fn writer_kind(provider: &str) -> Option<RuntimeHandoffKind> {
    match provider {
        "claude" => Some(RuntimeHandoffKind::ClaudeTui),
        "codex" => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

async fn custody_authority(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    writer_hold: bool,
) -> Result<Custody, sqlx::Error> {
    use crate::services::cluster::{intake_router_hook::owner_record, node_registry};
    let provider = submission.provider.as_str();
    let channel = submission.request.channel_id.get();
    if let Some(remote) = intake_route::remote_writer(provider, channel) {
        return Ok(Custody::Foreign(remote.owner));
    }
    let snapshot = cutover::boot_snapshot().filter(|snapshot| {
        writer_kind(provider).is_some_and(|kind| snapshot.kind(channel) == Some(kind))
    });
    let Some(snapshot) = snapshot else {
        return Ok(if writer_hold {
            Custody::Unconfirmed
        } else {
            Custody::Ordinary
        });
    };
    let published = node_registry::SELF_INSTANCE_ID.get().map(String::as_str);
    let local = match (snapshot.configured_id(), published) {
        (Some(configured), Some(published)) if configured != published => {
            return Ok(Custody::Unconfirmed);
        }
        (configured, published) => configured.or(published),
    };
    let (Some(pool), Some(local)) = (deps.shared.pg_pool.as_ref(), local) else {
        return Ok(Custody::Unconfirmed);
    };
    let id = owner_record::OwnerIdentity::new(provider, &channel.to_string());
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    owner_record::custody::lock(&mut tx, &id).await?;
    let owner = owner_record::read_latest_owner_in_tx(&mut tx, &id).await?;

    if let Some(owner) = owner.as_ref() {
        if owner.status != "active" || owner.owner_instance_id.trim().is_empty() {
            return Ok(Custody::Unconfirmed);
        }
        if owner.owner_instance_id != local {
            return Ok(Custody::Foreign(owner.owner_instance_id.clone()));
        }
    }
    if let Some(remote) = intake_route::remote_writer(provider, channel) {
        return Ok(Custody::Foreign(remote.owner));
    }
    let gateway = ownership::gate(provider).current();
    if gateway == GatewayOwnership::Lost {
        return Ok(Custody::Unconfirmed);
    }
    if let Some(error) = host::channel_startup_failure(channel) {
        tx.rollback().await?;
        return Ok(Custody::Refused(error.to_string()));
    }
    if let Some(permit) = snapshot.execution(channel).and_then(|view| view.verified()) {
        let current = owner.as_ref().is_some_and(|owner| {
            owner.generation == permit.generation && owner.owner_instance_id == permit.executor
        });
        if permit.identity != id || !current || permit.gate().current() == GatewayOwnership::Lost {
            return Ok(Custody::Unconfirmed);
        }
    } else if !matches!(snapshot.site(), Site::Home)
        || (owner.is_none() && !matches!(gateway, GatewayOwnership::Owned { .. }))
    {
        return Ok(Custody::Unconfirmed);
    }
    Ok(Custody::Local(tx))
}

pub(super) async fn retain(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    prepared: Result<PendingUploads, String>,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    let provider = submission.provider.clone();
    let channel = submission.request.channel_id;
    let result = commit_writer_custody(deps, submission, prepared, true, "writer is held").await?;
    if result == SourceDisposition::Checkpoint && host::channel_accepts(channel.get()) {
        queue_io::schedule_writer_ready_queue_kick(deps.shared.clone(), provider, channel);
    }
    Ok(result)
}

pub(super) async fn retain_transient(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    reason: TransientIntake,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    use crate::services::cluster::attachment_transfer::AttachmentMessageIdentity;
    let provider = submission.provider.clone();
    let source = (
        submission.request.channel_id,
        submission.request.user_msg_id,
    );
    if intake_route::remote_writer(provider.as_str(), source.0.get()).is_some() {
        return Ok(SourceDisposition::LeaveUnread);
    }
    let writer = cutover::boot_snapshot().is_some_and(|snapshot| {
        writer_kind(provider.as_str())
            .is_some_and(|kind| snapshot.kind(source.0.get()) == Some(kind))
    });
    let pool = if writer {
        let Some(pool) = deps.shared.pg_pool.as_ref() else {
            return Ok(SourceDisposition::LeaveUnread);
        };
        Some(pool)
    } else {
        None
    };
    let uploads = if submission.attachments.is_empty() {
        Ok(Vec::new())
    } else {
        let identity = AttachmentMessageIdentity {
            provider: provider.as_str().into(),
            channel_id: source.0.to_string(),
            user_msg_id: source.1.to_string(),
        };
        super::message_handler::prepare_portable_attachments(
            pool,
            identity,
            &submission.attachments,
        )
        .await
        .map_err(|error| error.to_string())
    };
    let why = format!("{reason:?}");
    let result = commit_writer_custody(deps, submission, uploads, false, &why).await?;
    if result == SourceDisposition::Checkpoint {
        retry::start((deps.shared, deps.http), provider, source, Some(reason));
    }
    Ok(result)
}

async fn commit_writer_custody(
    deps: &IntakeDeps<'_>,
    mut submission: IntakeSubmission,
    prepared: Result<PendingUploads, String>,
    writer_hold: bool,
    why: &str,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    use super::SourceDisposition::{Checkpoint, LeaveUnread};
    use crate::services::turn_orchestrator::EnqueueRefusalReason;
    if matches!(submission.origin, super::IntakeOrigin::QueuedDrain(_)) {
        return Ok(LeaveUnread);
    }
    let provider = submission.provider.clone();
    let request = submission.request.clone();
    let channel = request.channel_id.get();
    let custody = match custody_authority(deps, &submission, writer_hold).await {
        Ok(Custody::Local(custody)) => Some(custody),
        Ok(Custody::Ordinary) => None,
        Ok(Custody::Refused(detail)) => return refuse(deps, &submission, detail).await,
        Ok(Custody::Foreign(owner)) => {
            tracing::info!(channel, %owner, "O input left unread at custody commit");
            return Ok(LeaveUnread);
        }
        Ok(Custody::Unconfirmed) => {
            tracing::info!(
                channel,
                "O input left unread because custody is unconfirmed"
            );
            return Ok(LeaveUnread);
        }
        Err(error) => {
            tracing::warn!(channel, %error, "O input custody observation failed");
            return Ok(LeaveUnread);
        }
    };
    let uploads = match prepared {
        Ok(uploads) => uploads,
        Err(detail) => {
            if let Some(tx) = custody {
                if let Err(error) = tx.rollback().await {
                    tracing::warn!(channel, %error, "O input custody release failed before refusal");
                    return Ok(LeaveUnread);
                }
                return refuse(deps, &submission, detail).await;
            }
            return Err(detail.into());
        }
    };
    submission.preloaded_uploads.extend(uploads);
    submission.attachments.clear();
    let local = custody.is_some();
    let outcome = super::enqueue_submission(deps, submission, true, custody).await;
    let Some(outcome) = outcome else {
        return Ok(LeaveUnread);
    };
    let committed = if local {
        outcome.persistence_error.is_none()
            && (outcome.enqueued
                || outcome.merged
                || (outcome.refusal_reason == Some(EnqueueRefusalReason::SourceIdAlreadyQueued)
                    && durable_original(deps.shared, &provider, &request).await))
    } else {
        super::live_enqueue_committed(&outcome)
    };
    if committed {
        return Ok(Checkpoint);
    }
    if outcome.owner_pending {
        return if local {
            Ok(LeaveUnread)
        } else {
            Err(format!("{why}; channel {channel} awaits custody confirmation").into())
        };
    }
    if local
        && matches!(
            outcome.refusal_reason,
            Some(
                EnqueueRefusalReason::ActorUnreachable
                    | EnqueueRefusalReason::MailboxClosed
                    | EnqueueRefusalReason::SourceIdAlreadyQueued
                    | EnqueueRefusalReason::ClaimedSinceObservation
                    | EnqueueRefusalReason::LastItemDedup
                    | EnqueueRefusalReason::SourceIdPendingOrActive
                    | EnqueueRefusalReason::AlreadyActiveTurn
                    | EnqueueRefusalReason::AbsorbedByActiveTurn
            )
        )
    {
        return Ok(LeaveUnread);
    }
    let notice = IntakeSubmission {
        provider,
        request,
        origin: super::IntakeOrigin::LiveMessage,
        preserve_on_cancel: false,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    };
    refuse(
        deps,
        &notice,
        format!("{why}; channel {channel} refused custody"),
    )
    .await
}

async fn durable_original(
    shared: &crate::services::discord::SharedData,
    provider: &ProviderKind,
    request: &super::message_handler::IntakeRequest,
) -> bool {
    let (provider, token, request) = (provider.clone(), shared.token_hash.clone(), request.clone());
    tokio::task::spawn_blocking(move || {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &provider,
            &token,
            request.channel_id,
        )
        .is_ok_and(|(queue, _)| {
            queue.iter().any(|item| {
                let names = |id| item.message_id == id || item.source_message_ids.contains(&id);
                item.author_id == request.request_owner
                    && names(request.user_msg_id)
                    && request.source_message_ids.iter().copied().all(names)
            })
        })
    })
    .await
    .unwrap_or(false)
}

async fn refuse(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    detail: String,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    let reason = IntakeBlockedReason::RoutingDependencyFailed {
        detail: detail.clone(),
    };
    super::notify_blocked_intake(deps, submission, &reason).await;
    Err(detail.into())
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use retry::abort_for_test as abort_transient_watch_for_test;
