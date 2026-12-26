use super::{
    IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission, SourceDisposition,
    TransientIntake, intake_route,
};
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::discord::queue_io;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::{cutover, cutover::intake_route::check_hold, ownership, writer::host};

mod retry {
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc, LazyLock,
        atomic::{AtomicU8, Ordering},
    };
    use std::time::Duration;

    use dashmap::{DashMap, mapref::entry::Entry};
    use serde::{Deserialize, Serialize};
    use tokio::task::AbortHandle;

    use crate::services::discord::outbound::raw_output::RequestError;
    use crate::services::discord::runtime_store::{self, AtomicWriteContext, record_lock};
    use crate::services::turn_orchestrator::{
        pending_queue_file_path,
        queued_head::{OriginalGroup, v2::sources::identity, v2_types::InputAttempt},
    };
    use poise::serenity_prelude::{self as serenity, ChannelId, Http, MessageId};
    use tokio::time::{Instant, sleep_until};

    use super::TransientIntake;
    use super::{ProviderKind, intake_route, ownership, queue_io};
    use crate::services::discord::{SharedData, task_supervisor};

    const STARTING_NOTICE_TEXT: &str = "서버를 다시 켜는 중이라 잠시 뒤에 전달할게요.";
    const NOTICE_TEXT: &str =
        "잠시 연결이 불안정해 입력을 보관했어요. 연결이 돌아오면 이어서 처리할게요.";
    pub(in crate::services::discord::router) const RECHECK: Duration = Duration::from_secs(2);
    const DISCORD_TIMEOUT: Duration = Duration::from_secs(5);
    type Source = (String, String, ChannelId, MessageId);
    const GENERAL: u8 = 0;
    const PARENT: u8 = 1;
    const NOTICE_ONLY: u8 = 2;
    type ActiveWatch = (AbortHandle, Arc<AtomicU8>);
    static WATCHING: LazyLock<DashMap<Source, ActiveWatch>> = LazyLock::new(DashMap::new);

    #[derive(Deserialize, Serialize)]
    struct Notice {
        first_held_ms: i64,
        delivery: Delivery,
    }

    #[derive(Clone, Copy, Deserialize, Serialize)]
    enum Delivery {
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

    pub(in crate::services::discord::router) fn start(
        (shared, http): (&Arc<SharedData>, &Arc<Http>),
        provider: ProviderKind,
        (channel, input): (ChannelId, MessageId),
        reason: Option<TransientIntake>,
        parent_read: bool,
    ) {
        let shared = shared.clone();
        let http = http.clone();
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
            let recovered = retry(&shared, &provider, source, http, journal, &mode).await;
            drop(watch);
            if recovered {
                queue_io::schedule_post_enqueue_idle_queue_kick(shared, provider, channel);
            }
        });
        entry.insert((task.abort_handle(), parent_mode));
    }

    #[cfg(unix)]
    async fn received(shared: &SharedData, channel: ChannelId) -> Option<Vec<OriginalGroup>> {
        let owners = shared.restart.native_channel_owners.get()?;
        let owner = owners.existing(channel.get()).await.ok()??;
        let store = owner.try_lock().ok()?;
        let attempts = store.settlement().attempts();
        Some(
            attempts
                .filter_map(|(_, attempt)| {
                    let attr = attempt.attribution.as_ref()?;
                    let rows = attempt.phase.receipts()?;
                    let complete = rows.values().any(|r| r.row < r.end);
                    complete.then(|| attr.original_group())
                })
                .collect(),
        )
    }

    async fn still_pending(
        shared: &SharedData,
        channel: ChannelId,
        input: MessageId,
    ) -> Option<bool> {
        let mailbox = shared.mailbox_peek(channel)?;
        let snapshot = mailbox.try_snapshot().await.ok()?;
        if snapshot.v2_queue.is_some() {
            #[cfg(unix)]
            let received = received(shared, channel).await.unwrap_or_default();
            #[cfg(not(unix))]
            let received: Vec<OriginalGroup> = Vec::new();
            return mailbox
                .v2_request(move |owner| {
                    let owner = owner.as_ref().ok_or("V2 owner unavailable")?;
                    let snapshot = &owner.snapshot;
                    let names = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
                        item.message_id == input.get()
                            || item.source_message_ids.contains(&input.get())
                    };
                    let delivered = |head: &InputAttempt| {
                        received.iter().any(|(key, members)| {
                            head.attempt.as_ref() == Some(&key.attempt)
                                && head.members().map(identity).eq(members.iter().cloned())
                        })
                    };
                    let head = snapshot.head_injection.as_ref();
                    let consumed = head
                        .filter(|head| delivered(head))
                        .map_or(0, |head| head.members().count());
                    Ok(snapshot.items.iter().skip(consumed).any(names)
                        || head.is_some_and(|head| !delivered(head) && head.members().any(names))
                        || (snapshot.retained_inputs.iter()).any(|entry| {
                            !delivered(&entry.input) && entry.holds_custody(input.get())
                        }))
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
                    !matches!(route, super::IntakeRoute::Hold(_))
                        || intake_route::routed_home(provider.as_str(), channel.get()).is_some()
                })
        })
        .await
        .unwrap_or(false)
    }

    async fn retry(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        (channel, input, reason): (ChannelId, MessageId, Option<TransientIntake>),
        http: Arc<Http>,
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
                    match clear_notice(path, &http, shared, channel, input).await {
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
                use crate::services::discord::session_runtime::validate_queued_channel_routing;
                let observe = async {
                    let settings = shared.settings.read().await.clone();
                    validate_queued_channel_routing(&http, provider, &settings, channel).await
                };
                if let Ok(Ok(result)) = tokio::time::timeout(RECHECK, observe).await {
                    let recovered = result.is_ok();
                    if !journal.as_deref().is_some_and(Path::exists) {
                        return recovered;
                    }
                    parent_mode.store(NOTICE_ONLY, Ordering::Release);
                    if recovered {
                        queue_io::schedule_post_enqueue_idle_queue_kick(
                            shared.clone(),
                            provider.clone(),
                            channel,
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
                queue_io::schedule_writer_ready_queue_kick(
                    shared.clone(),
                    provider.clone(),
                    channel,
                );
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
                    match deliver_notice(path, &http, shared, provider, source).await {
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
            Delivery::ReservedMarked => match find_marked_notice(http, channel, input)
                .await
                .map_err(|error| error.to_string())?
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
                let text = match reason {
                    Some(TransientIntake::WriterStarting) => STARTING_NOTICE_TEXT,
                    _ => NOTICE_TEXT,
                };
                let message = serenity::CreateMessage::new()
                    .content(text)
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
        use adk_runtime::services::discord_http::admitted;
        let bot_id = admitted(http.get_current_user()).await?.id;
        let mut cursor = input;
        loop {
            let page = serenity::GetMessages::new().after(cursor).limit(100);
            let messages = admitted(channel.messages(http, page)).await?;
            if let Some(posted) = messages.iter().find(|message| {
                message.author.id == bot_id
                    && matches!(message.content.as_str(), NOTICE_TEXT | STARTING_NOTICE_TEXT)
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

    #[cfg(test)]
    #[cfg(unix)]
    mod tests {
        use super::*;
        use crate::config::TestRuntimeRootGuard;
        use crate::domain::human_input::native_source::Source as NativeSource;
        use crate::services::discord::{
            make_shared_data_for_tests, tui_prompt_relay::relay_e2e::discord_mock,
        };
        use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
        use crate::services::turn_orchestrator::{
            ChannelMailboxHandle, PendingQueueItem,
            native_settlement::{AttemptId, Receipt, ReceiptKind},
            queued_head::v2_types::PreparedPayload,
        };
        use serde_json::json;
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;

        const FRAME: &str = "held original";

        struct Fixture {
            shared: Arc<SharedData>,
            mailbox: ChannelMailboxHandle,
            channel: ChannelId,
            input: MessageId,
            item: PendingQueueItem,
            journal: PathBuf,
            http: Arc<Http>,
            state: discord_mock::DiscordMockState,
            _server: tokio::task::JoinHandle<()>,
            _runtime: TestRuntimeRootGuard,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                self._server.abort();
            }
        }

        impl Fixture {
            async fn new(provider: ProviderKind, id: u64, thread: bool) -> Self {
                let runtime = TestRuntimeRootGuard::with_isolated_config();
                let mut shared = make_shared_data_for_tests();
                let data = Arc::get_mut(&mut shared).unwrap();
                data.provider = provider.clone();
                data.restart.current_generation = 1;
                let channel = ChannelId::new(id);
                let input = MessageId::new(940_487_400_000_000 + id % 10);
                let item: PendingQueueItem = serde_json::from_value(json!({
                    "author_id": 7, "message_id": input.get(), "channel_id": id,
                    "source_message_ids": [input.get()], "text": FRAME, "queued_generation": 1
                }))
                .unwrap();
                let persistence = crate::services::discord::queue_dispatch::persistence_context(
                    &shared, &provider, channel,
                );
                let mailbox = shared.mailbox(channel);
                mailbox
                    .v2_ensure_channel(&persistence, channel)
                    .await
                    .unwrap();
                let queued = item.clone();
                mailbox
                    .v2_request(move |slot| {
                        assert!(slot.as_mut().unwrap().enqueue(&queued)?);
                        Ok(())
                    })
                    .await
                    .unwrap();
                let journal = journal_path(&shared, &provider, channel, input).unwrap();
                update_notice(&journal, |_| false).await.unwrap();
                let state = discord_mock::DiscordMockState::new();
                if thread {
                    state.allow_guild_channel(id - 1, "parent");
                    state.add_thread(id, id - 1);
                } else {
                    state.allow_guild_channel(id, "custody");
                }
                let (proxy, _, server) = discord_mock::start(state.clone()).await;
                let http = serenity::HttpBuilder::new("test-token")
                    .proxy(proxy)
                    .ratelimiter_disabled(true)
                    .build();
                Self {
                    _runtime: runtime,
                    shared,
                    mailbox,
                    channel,
                    input,
                    item,
                    journal,
                    http: Arc::new(http),
                    state,
                    _server: server,
                }
            }

            async fn keyed(&self, retained: bool) -> (AttemptId, u64) {
                let root = self._runtime.path().canonicalize().unwrap();
                crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
                    &self.shared,
                    &root,
                );
                let transcript = root.join("receipt-fixture.jsonl");
                let row = match self.shared.provider {
                    ProviderKind::Codex => {
                        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":FRAME}]}})
                    }
                    _ => json!({"type":"user","uuid":"own","message":{"content":FRAME}}),
                };
                let row = format!("{row}\n");
                std::fs::write(&transcript, &row).unwrap();
                let meta = std::fs::metadata(&transcript).unwrap();
                let source = NativeSource {
                    target: json!({"host":"herdr","owner":"fixture-pane","root":root,"execution_nonce":"fixture-run"}),
                    provider: self.shared.provider.as_str().into(),
                    session_id: "fixture-session".into(),
                    transcript,
                    file: [meta.dev(), meta.ino()],
                    offset: 0,
                    binding_watermark: None,
                };
                let attempt = serde_json::from_value(json!({"nonce":"fixture-attempt", "provider":source.provider,
                    "target":source.target,"source":{"kind":"existing","session_id":source.session_id,
                    "transcript":source.transcript,"file":source.file,"offset":0}})).unwrap();
                let intent = Intent::Primary(Episode {
                    user_message_id: self.input.get(),
                    generation: 1,
                    turn_nonce: "fixture-turn".into(),
                    extra: Default::default(),
                });
                let key = self
                    .mailbox
                    .v2_request(move |slot| {
                        slot.as_mut().unwrap().reserve(
                            attempt,
                            PreparedPayload {
                                frame: FRAME.into(),
                                digest: format!("{:x}", Sha256::digest(FRAME.as_bytes())),
                                attribution: intent.attribution(&[]),
                                followers: Vec::new(),
                            },
                        )
                    })
                    .await
                    .unwrap();
                let owners = self.shared.restart.native_channel_owners.get().unwrap();
                let owner = owners.channel(self.channel.get()).await.unwrap();
                let mut store = owner.lock().await;
                let (id, permit) = store
                    .prepare_first_key(&self.mailbox, &key, &self.item, 10_000)
                    .await
                    .unwrap();
                drop(permit.consume(&key).unwrap());
                let end = row.len() as u64;
                drop(store);
                owners
                    .bind_source_for_tests(self.channel.get(), &id, source, 1)
                    .await
                    .unwrap();
                self.mailbox
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .unwrap()
                            .approve_native_first_key(&key, &|| 10_000)
                    })
                    .await
                    .unwrap();
                let mut store = owner.lock().await;
                store.authorize_first_key(&id).await.unwrap();
                if retained {
                    store
                        .retain_native_custody(&self.mailbox, &id)
                        .await
                        .unwrap();
                }
                (id, end)
            }

            async fn receive(&self, id: &AttemptId, end: u64) {
                let owner = self
                    .shared
                    .restart
                    .native_channel_owners
                    .get()
                    .unwrap()
                    .existing(self.channel.get())
                    .await
                    .unwrap()
                    .unwrap();
                let mut store = owner.lock().await;
                let ticket = store.native_ticket(id).unwrap();
                let bound = store
                    .settlement()
                    .attempt(id)
                    .unwrap()
                    .phase
                    .source()
                    .unwrap();
                let receipt = Receipt {
                    source: bound.source.clone(),
                    generation: bound.generation,
                    kind: ReceiptKind::User,
                    row: 0,
                    end,
                };
                assert!(
                    store
                        .record_exact_receipt(
                            id,
                            &ticket,
                            receipt,
                            "own",
                            &format!("{:x}", Sha256::digest(FRAME.as_bytes())),
                            end
                        )
                        .await
                        .unwrap()
                );
                assert!(
                    store
                        .settlement()
                        .attempt(id)
                        .unwrap()
                        .phase
                        .outcome()
                        .is_none()
                );
            }

            async fn post(&self, reason: TransientIntake) -> bool {
                deliver_notice(
                    &self.journal,
                    &self.http,
                    &self.shared,
                    &self.shared.provider,
                    (self.channel, self.input, Some(reason)),
                )
                .await
                .unwrap()
            }

            async fn clear(&self) -> bool {
                clear_notice(
                    &self.journal,
                    &self.http,
                    &self.shared,
                    self.channel,
                    self.input,
                )
                .await
                .unwrap()
            }

            fn visible(&self) -> usize {
                self.state.visible_delivery_count(NOTICE_TEXT)
                    + self.state.visible_delivery_count(STARTING_NOTICE_TEXT)
            }

            async fn restart(&mut self) {
                let mut fresh = make_shared_data_for_tests();
                let data = Arc::get_mut(&mut fresh).unwrap();
                data.provider = self.shared.provider.clone();
                data.token_hash = self.shared.token_hash.clone();
                data.restart.current_generation = 2;
                self.shared.mailboxes.remove_fixture_for_test(self.channel);
                self.mailbox = fresh.mailbox(self.channel);
                self.shared = fresh;
                let root = self._runtime.path().canonicalize().unwrap();
                crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
                    &self.shared,
                    &root,
                );
                let persistence = crate::services::discord::queue_dispatch::persistence_context(
                    &self.shared,
                    &self.shared.provider,
                    self.channel,
                );
                assert_eq!(
                    self.mailbox
                        .v2_adopt_kept_file(&persistence, self.channel)
                        .await,
                    Ok(true)
                );
            }

            async fn resumed(&self) {
                let mode = AtomicU8::new(NOTICE_ONLY);
                let source = (self.channel, self.input, None);
                assert!(
                    !tokio::time::timeout(
                        Duration::from_secs(5),
                        retry(
                            &self.shared,
                            &self.shared.provider,
                            source,
                            self.http.clone(),
                            Some(self.journal.clone()),
                            &mode
                        )
                    )
                    .await
                    .unwrap()
                );
            }
        }

        #[tokio::test]
        async fn claude_received_head_cannot_post_when_notice_is_due() {
            let f = Fixture::new(ProviderKind::Claude, 73679101, false).await;
            let (id, end) = f.keyed(false).await;
            assert_eq!(
                still_pending(&f.shared, f.channel, f.input).await,
                Some(true)
            );
            f.receive(&id, end).await;
            assert!(
                f.mailbox
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.head_injection.is_some()))
                    .await
                    .unwrap()
            );
            assert_eq!(
                still_pending(&f.shared, f.channel, f.input).await,
                Some(false)
            );
            assert!(!f.post(TransientIntake::WriterStarting).await);
            f.resumed().await;
            assert!(f.state.channel_posts.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn codex_received_retained_input_clears_the_restored_post_before_turn_end() {
            let mut f = Fixture::new(ProviderKind::Codex, 73679102, false).await;
            let (id, end) = f.keyed(true).await;
            assert!(f.post(TransientIntake::WriterStarting).await);
            assert_eq!(f.visible(), 1);
            let (notice, _) = update_notice(&f.journal, |_| false).await.unwrap();
            let Delivery::Posted(posted) = notice.delivery else {
                panic!("notice not recorded")
            };
            let mut visible =
                discord_mock::history_message_json(posted, STARTING_NOTICE_TEXT, true);
            visible["channel_id"] = json!(f.channel.to_string());
            visible["embeds"] = json!([{"footer":{"text":format!("hold-{}", f.input)}}]);
            f.state.seed_history_message(visible);
            update_notice(&f.journal, |notice| {
                notice.delivery = Delivery::ReservedMarked;
                true
            })
            .await
            .unwrap();
            f.receive(&id, end).await;
            f.restart().await;
            assert!(
                f.mailbox
                    .v2_request(|slot| Ok(!slot
                        .as_ref()
                        .unwrap()
                        .snapshot
                        .retained_inputs
                        .is_empty()))
                    .await
                    .unwrap()
            );
            f.resumed().await;
            assert_eq!(f.visible(), 0);
            assert_eq!(f.state.deleted(), vec![posted]);
        }

        #[tokio::test]
        async fn agy_writer_starting_notice_is_posted_once_and_cleared_on_handoff() {
            let f = Fixture::new(ProviderKind::Antigravity, 73679103, false).await;
            assert!(f.post(TransientIntake::WriterStarting).await);
            assert!(f.post(TransientIntake::WriterStarting).await);
            assert_eq!(
                f.state.channel_posts.lock().unwrap().as_slice(),
                &[(f.channel.get(), STARTING_NOTICE_TEXT.to_owned())]
            );
            f.mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    owner.claim_turn(front.1.message_id, &front).unwrap();
                    owner
                        .hand_off_claimed((&front, owner.claim_number()), 0)
                        .map_err(String::from)
                })
                .await
                .unwrap();
            assert!(f.clear().await);
            assert_eq!(f.visible(), 0);
        }

        #[tokio::test]
        async fn thread_without_a_receipt_still_posts_one_writer_starting_notice() {
            let f = Fixture::new(ProviderKind::Claude, 73679104, true).await;
            f.keyed(true).await;
            assert_eq!(
                still_pending(&f.shared, f.channel, f.input).await,
                Some(true)
            );
            assert!(f.post(TransientIntake::WriterStarting).await);
            assert!(f.post(TransientIntake::WriterStarting).await);
            assert!(!f.clear().await);
            assert_eq!(
                f.state.channel_posts.lock().unwrap().as_slice(),
                &[(f.channel.get(), STARTING_NOTICE_TEXT.to_owned())]
            );
            assert_eq!(f.visible(), 1);
        }
    }
}
pub(super) fn watch_transient(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    reason: TransientIntake,
) {
    let req = &submission.request;
    watch_source(
        (deps.shared, deps.http),
        submission.provider.clone(),
        (req.channel_id, req.user_msg_id),
        Some(reason),
        false,
    );
}

pub(in crate::services::discord::router) use retry::{RECHECK, start as watch_source};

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
        retry::start(transport, provider.clone(), (channel, input), None, false);
    }
}

fn priority_generation(reason: TransientIntake, channel: u64) -> Option<u64> {
    (reason == TransientIntake::WriterStarting)
        .then(|| host::process_readiness().hosted_by(channel))
        .flatten()
}

pub(in crate::services::discord) async fn writer_boot_held(
    shared: Option<&std::sync::Arc<crate::services::discord::SharedData>>,
    provider: &ProviderKind,
    channel: u64,
    input: poise::serenity_prelude::MessageId,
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
                && let Some(transport) = queue_io::transport::QueueTransport::from_runtime(shared)
            {
                let deps = transport.intake_deps(shared);
                retry::start(
                    (deps.shared, deps.http),
                    provider.clone(),
                    (poise::serenity_prelude::ChannelId::new(channel), input),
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
    Local(queue_io::EnqueueCustody),
    Foreign,
    Unconfirmed,
    Refused(String),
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
            if reason.is_some()
                && matches!(snapshot.site(channel), Site::Home)
                && intake_route::unread_writer(provider, channel).is_none()
                && let Some(remote) =
                    ownership::execution::adopted_remote(&mut tx, &id, owner).await?
            {
                snapshot.suspend_execution_observation(channel, remote);
                return Ok(Custody::Ordinary);
            }
            return Ok(Custody::Foreign);
        }
    }
    if intake_route::unread_writer(provider, channel).is_some() {
        return Ok(Custody::Foreign);
    }
    let view = snapshot.execution(channel);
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
    let fence = queue_io::EnqueueCustody {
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
        return Ok(Custody::Refused("local writer startup failed".into()));
    }
    Ok(Custody::Local(fence))
}

pub(super) async fn retain(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    prepared: Result<PendingUploads, String>,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    let provider = submission.provider.clone();
    let channel = submission.request.channel_id;
    let result = commit_writer_custody(deps, submission, prepared, None).await?;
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
        super::message_handler::prepare_portable_attachments(
            None,
            identity,
            &submission.attachments,
        )
        .await
        .map_err(|error| error.to_string())
    };
    let provider = submission.provider.clone();
    let source = (
        submission.request.channel_id,
        submission.request.user_msg_id,
    );
    let result = commit_writer_custody(deps, submission, prepared, Some(reason)).await?;
    if result == SourceDisposition::LeaveUnread {
        return Ok(result);
    }
    if let Some(generation) = priority {
        host::prioritize_waiting_input(
            provider.as_str(),
            (source.0.get(), generation),
            source.1.get(),
        );
    }
    retry::start(
        (deps.shared, deps.http),
        provider,
        source,
        Some(reason),
        false,
    );
    Ok(result)
}

async fn commit_writer_custody(
    deps: &IntakeDeps<'_>,
    mut submission: IntakeSubmission,
    prepared: Result<PendingUploads, String>,
    reason: Option<TransientIntake>,
) -> Result<SourceDisposition, crate::services::discord::Error> {
    use super::SourceDisposition::{Checkpoint, LeaveUnread};
    use crate::services::discord::router::enqueue_loss::notify_if_lost;
    use crate::services::turn_orchestrator::EnqueueRefusalReason;
    if matches!(submission.origin, super::IntakeOrigin::QueuedDrain(_)) {
        return Ok(LeaveUnread);
    }
    let channel = submission.request.channel_id.get();
    let custody = match custody_authority(deps, &submission, reason).await {
        Ok(Custody::Ordinary) => None,
        Ok(Custody::Local(tx)) => Some(tx),
        Ok(Custody::Foreign | Custody::Unconfirmed) => return Ok(LeaveUnread),
        Ok(Custody::Refused(detail)) => return refuse(deps, &submission, detail).await,
        Err(error) => {
            tracing::warn!(channel, %error, "writer custody unconfirmed; leaving input unread");
            return Ok(LeaveUnread);
        }
    };
    match prepared {
        Ok(uploads) => submission.preloaded_uploads.extend(uploads),
        Err(detail) => {
            if let Some(tx) = custody {
                tx.transaction.rollback().await?;
                return refuse(deps, &submission, detail).await;
            }
            return Err(detail.into());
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
    let lost = notify_if_lost(deps.http, deps.shared, ids, &outcome, "writer_custody");
    Box::pin(lost).await;
    Err(format!("{why}; channel {channel} refused custody").into())
}

async fn durable_original(
    shared: &crate::services::discord::SharedData,
    provider: &ProviderKind,
    request: &super::message_handler::IntakeRequest,
) -> bool {
    let provider = provider.clone();
    let token = shared.token_hash.clone();
    let channel = request.channel_id;
    let author = request.request_owner;
    let message = request.user_msg_id;
    let sources = request.source_message_ids.clone();
    tokio::task::spawn_blocking(move || {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &provider, &token, channel,
        )
        .is_ok_and(|(queue, _)| {
            queue.iter().any(|item| {
                let stored = |id| item.message_id == id || item.source_message_ids.contains(&id);
                item.author_id == author && stored(message) && sources.iter().copied().all(stored)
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
    let notice = super::BlockedNotice::Refused(None);
    super::notify_blocked_intake(deps, submission, &reason, notice).await;
    Err(detail.into())
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use retry::abort_for_test as abort_transient_watch_for_test;
