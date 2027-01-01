use super::*;
use crate::services::agy_acp::recorded_steering::active_for;
use crate::services::chat::agy_delivery::pending_for;
use crate::services::chat::input::start::intake_turn::replay_start::OwnedEnd;
use crate::services::imsg_reply::agy_input::{
    ClaimedInput, RestoreError, bound_row, restore_bound,
};

#[cfg(unix)]
pub(super) async fn recheck_join(
    pool: Option<&sqlx::PgPool>,
    channel: u64,
    mailbox: &ChannelMailboxHandle,
    claim: &FrontClaim,
) -> Attempt {
    let front = claim.front();
    let active = if crate::services::imsg_reply::channel_role().is_some() {
        mailbox
            .snapshot()
            .await
            .active_user_message_id
            .map(|id| id.get())
    } else {
        None
    };
    if let Ok(context) = front_context(mailbox, front).await
        && !target::exclusive(pool, channel, active, context.as_ref()).await
    {
        return Ok(());
    }
    hold(mailbox, front.clone(), Some(claim.number()), true).await
}

pub(in crate::services::chat) async fn hold(
    mailbox: &ChannelMailboxHandle,
    front: Front,
    claim: Option<u64>,
    prefer_person: bool,
) -> Attempt {
    use crate::services::chat::queue::input_owner::origin::joins_text;
    let held = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("V2 not adopted")?;
        if claim.is_none_or(|number| owner.owns_claim(&front, number)) {
            owner.end_episode_for_turn(&front)?;
            owner.hold_front(&front)?;
            if prefer_person && (owner.waits_for_turn(0) || !joins_text(&front.1.text)) {
                owner.prefer_person(&front, joins_text)?;
            }
        }
        Ok(())
    });
    held.await.map_err(Failure::before_key)?;
    let busy = NoKey::new(Cause::TurnRunning, "acp_turn_running");
    Err(Failure::veto(busy))
}

pub(super) async fn wait_for_turn(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    front: &Front,
    context: Option<&serde_json::Value>,
) -> Result<bool, Failure> {
    use crate::domain::{human_input::is_discord_key, ids::MessageId};
    use crate::services::agy_acp::recorded_steering::SteeringOffer;
    use crate::services::chat::agy_delivery::projection::save_steering;
    use crate::services::chat::input::busy_send::acp_steer;
    use crate::services::chat::runtime_store::dispatched;
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(false);
    };
    let item = &front.1;
    let id = ChannelId::new(channel);
    let hand_off = async |claim: FrontClaim| -> Attempt {
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let claimed = (claim.front(), claim.number());
                Ok(if is_discord_key(claimed.0.1.message_id) {
                    owner.transfer_claimed(claimed)
                } else {
                    owner.hand_off_claimed(claimed, 0)
                })
            })
            .await??;
        Ok(())
    };
    if let Some(seat) = active_for(channel, shared.provider.as_str())
        && crate::services::chat::queue::input_owner::origin::steerable(item)
        && acp_steer::steerable(&shared.provider, channel)
        && shared.joins_turn(channel).await
        && let Some(input) = queued_input(shared, id, item, context).await?
    {
        let claim = claim_turn(mailbox, item.message_id, front)
            .await?
            .ok_or("front changed")?;
        let target = (channel, seat.as_ref());
        let queued = match context {
            None => pending_queue_item_to_intervention(
                item.clone(),
                std::time::SystemTime::now(),
                std::time::Instant::now(),
            ),
            Some(context) => crate::services::chat::mailbox_ops::soft_input(
                item.message_id.into(),
                item.author_id.into(),
                item.text.clone(),
                context.get("metadata"),
                Some("http_start"),
                None,
            ),
        };
        let saved = save_steering(id, &input, &queued);
        let offer = acp_steer::submit(shared, target, pool, item.message_id, (input, saved)).await;
        if offer == SteeringOffer::Joined {
            hand_off(claim).await?;
            if context.is_none() {
                shared
                    .confirm_discord_injection(None, id, MessageId::new(item.message_id))
                    .await;
            }
            return Ok(true);
        }
        let held = hold(mailbox, front.clone(), Some(claim.number()), false).await;
        if offer == SteeringOffer::Held {
            use crate::services::chat::input::busy_send::UNCONFIRMED_NOTICE;
            use crate::services::chat::queue::input_owner::hold_once::{Episode, effects_repeated};
            let error = Failure::from(UNCONFIRMED_NOTICE);
            if !effects_repeated(channel, Episode::of(mailbox, channel, front, &error)) {
                let _ = shared.say(id, UNCONFIRMED_NOTICE, true).await;
            }
            return Err(error);
        }
        return held.map(|_| false);
    }
    let provider = shared.provider.clone();
    let open = match crate::config::runtime_root() {
        Some(root) => {
            tokio::task::spawn_blocking(move || {
                pending_for(&root, channel, provider.as_str(), false)
            })
            .await
        }
        None => Ok(Ok(Vec::new())),
    };
    if matches!(open, Ok(Ok(turns)) if turns.is_empty())
        && active_for(channel, shared.provider.as_str()).is_none()
        && mailbox.has_active_turn().await == Ok(false)
    {
        if dispatched::joined(&shared.provider, MessageId::new(item.message_id)) {
            let claim = claim_turn(mailbox, item.message_id, front)
                .await?
                .ok_or("front changed")?;
            if !dispatched::joined(&shared.provider, MessageId::new(item.message_id)) {
                let number = Some(claim.number());
                return hold(mailbox, front.clone(), number, false)
                    .await
                    .map(|_| false);
            }
            hand_off(claim).await?;
            return Ok(true);
        }
        return Ok(false);
    }
    hold(mailbox, front.clone(), None, false)
        .await
        .map(|_| false)
}

async fn queued_input(
    shared: &Shared,
    channel: ChannelId,
    item: &PendingQueueItem,
    context: Option<&serde_json::Value>,
) -> Result<Option<String>, Failure> {
    use crate::domain::ids::UserId;
    use crate::services::chat::{input::input_payload, queue_dispatch::kickoff::queued_owner_name};
    if shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .is_some_and(|session| session.cleared || !session.pending_uploads.is_empty())
    {
        return Ok(None);
    }
    match (InputOrigin::from_context(context), context) {
        (InputOrigin::Discord, None) => {
            let name = queued_owner_name(shared, channel, UserId::new(item.author_id)).await;
            let body =
                input_payload::busy_body(channel.get(), item, shared.pg_pool.as_ref()).await?;
            Ok(Some(input_payload::steering_frame(
                "discord",
                item.author_id,
                &name,
                &body,
            )))
        }
        (InputOrigin::Imessage, Some(source)) => {
            if imessage_claim(shared, channel, item, context)
                .await
                .is_err()
            {
                return Ok(None);
            }
            let source = source["source"].as_str().ok_or("input source missing")?;
            let name = format!("{source}:{}", item.author_id);
            let author = item.author_id;
            Ok(Some(input_payload::steering_frame(
                source, author, &name, &item.text,
            )))
        }
        _ => Ok(None),
    }
}

#[cfg(windows)]
pub(super) async fn dispatch(
    shared: &Shared,
    mailbox: &ChannelMailboxHandle,
    channel: u64,
    front: &Front,
    idle: Handoff,
) -> Attempt {
    use crate::services::chat::queue::input_owner::restart_gate;
    use crate::services::tui_o::cutover;
    let provider = &shared.provider;
    if !uses_relay(provider, channel)
        || ingress::restart_held(shared, ChannelId::new(channel))
        || restart_gate::inflight(provider.as_str(), &shared.token_hash, channel)
        || shared.pg_pool.is_none()
        || cutover::claimed_child_input(channel).is_err()
        || front_context(mailbox, front).await?.is_some()
    {
        return Err(Failure::veto(NoKey::new(
            Cause::RestartRecovery,
            "recorded input held",
        )));
    }
    if wait_for_turn(shared, mailbox, channel, front, None).await? {
        return Ok(());
    }
    prefer_idle_imessage(mailbox, front).await?;
    idle(front.clone()).await
}

#[cfg(windows)]
pub(super) async fn settle_recorded(
    channel: ChannelId,
    root: &std::path::Path,
    front: &Front,
) -> Result<Option<OwnedEnd>, Failure> {
    use crate::services::chat::agy_delivery::{SettledInput, settled_input};
    let channel = channel.get();
    let id = std::num::NonZeroU64::new(front.1.message_id).ok_or("invalid input")?;
    let root = root.to_owned();
    let settled = tokio::task::spawn_blocking(move || settled_input(&root, channel, id))
        .await
        .map_err(|error| Failure::before_key(error.to_string()))?
        .map_err(|error| Failure::before_key(format!("{error:?}")))?;
    match settled {
        Some(SettledInput::Reported) => Ok(Some(OwnedEnd::HandOff)),
        Some(SettledInput::Cleared) => Ok(Some(OwnedEnd::Cancelled)),
        None => Ok(None),
    }
}

impl OwnerTurn {
    pub(super) async fn reject_input(
        self,
        channel: ChannelId,
        error: RestoreError,
        answer: tokio::sync::oneshot::Receiver<Attempt>,
    ) -> Attempt {
        match error {
            RestoreError::Retry(reason) => {
                hold_start(&self.mailbox, channel, self.claim.front()).await;
                Err(Failure::before_key(reason))
            }
            RestoreError::Mismatch(origin) => {
                self.finish_claim(move |queue, claim, _| queue.reject_bound(claim, origin))
                    .await;
                answer
                    .await
                    .map_err(|_| Failure::before_key("binding settlement unavailable"))??;
                Err(Failure::before_key("agy input binding mismatch"))
            }
        }
    }

    pub async fn settle(self, end: OwnedEnd) {
        let (front, number) = (self.claim.front().clone(), self.claim.number());
        let result = match end {
            OwnedEnd::NextTurn => hold(&self.mailbox, front, Some(number), false).await,
            OwnedEnd::Deferred(reason) => Err(Failure::before_key(reason)),
            OwnedEnd::HandOff => return self.finish_claim(QueueOwner::hand_off_claimed).await,
            OwnedEnd::Cancelled => {
                return self.finish_claim(QueueOwner::cancel_claimed_locally).await;
            }
        };
        let _ = self.settled.send(result);
    }

    pub async fn setup_failed(self, reason: String) -> Option<&'static str> {
        use crate::services::agy_acp::{MISSING_ADAPTER, NODE_REQUIRED};
        let (front, number) = (self.claim.front().clone(), self.claim.number());
        let problem = match reason.as_str() {
            why if why.contains("provider auth profile resolution failed") => Some("auth_profile"),
            MISSING_ADAPTER | "고정 버전 통신 프로그램을 설치하고 초기화를 확인하세요." => {
                Some("adapter_missing")
            }
            crate::services::agy_acp::RESTRICTED_TOOLS => Some("restricted_tools"),
            NODE_REQUIRED | "Node.js 22 이상이 필요해요." => Some("node_required"),
            "agy recorded placement has another provider"
            | "this provider has no recorded ACP launch"
            | "no official protocol" => Some("unsupported_provider"),
            why if why.contains("CLI not found") => Some("cli_missing"),
            why if why.contains(" CLI ") && why.contains("이상이 필요해요") => {
                Some("cli_version")
            }
            _ => None,
        };
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let entered = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.retry_setup_claimed((&front, number), now, problem)
        });
        let first = entered.await.unwrap_or_else(|error| {
            tracing::warn!(
                message_id = self.claim.front().1.message_id, %error, "agy setup retry not recorded"
            );
            false
        });
        let _ = self
            .settled
            .send(Err(Failure::veto(NoKey::new(Cause::AcpSetup, reason))));
        if !first || !matches!(self.origin, InputOrigin::Discord) {
            return None;
        }
        Some(match problem {
            Some("auth_profile") => {
                "선택한 AI의 계정 설정을 확인할 수 없어 글을 대기열에 두었어요. 설정을 확인해 주세요. 자동으로 다시 시도합니다."
            }
            Some("adapter_missing") => {
                "공식 통신 프로그램을 찾지 못했어요. 설치 상태를 확인해 주세요. 자동으로 다시 시도합니다."
            }
            Some("restricted_tools") => {
                "읽기 전용 설정 때문에 AI를 시작하지 못했어요. 실행 설정을 확인해 주세요. 자동으로 다시 시도합니다."
            }
            Some("node_required") => {
                "AI를 시작하려면 Node.js 22 이상이 필요해요. 자동으로 다시 시도합니다."
            }
            Some("unsupported_provider") => {
                "선택한 AI가 공식 통신을 지원하지 않아요. AI 설정을 확인해 주세요. 자동으로 다시 시도합니다."
            }
            Some("cli_missing" | "cli_version") => {
                "AI 실행 프로그램의 설치 상태와 버전을 확인해 주세요. 자동으로 다시 시도합니다."
            }
            _ => {
                "AI가 대화를 시작할 준비를 마치지 못해 글을 대기열에 두었어요. 자동으로 다시 시도합니다."
            }
        })
    }
}

pub(super) async fn imessage_claim(
    shared: &Shared,
    channel: ChannelId,
    original: &PendingQueueItem,
    context: Option<&serde_json::Value>,
) -> Result<Option<ClaimedInput>, RestoreError> {
    let (channel, message) = (channel.get(), original.message_id);
    let row = bound_row(
        shared.pg_pool.as_ref(),
        &shared.provider,
        channel,
        message,
        true,
    )
    .await
    .map_err(|_| RestoreError::Retry("origin lookup failed"))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let author = context
        .and_then(|context| context["request_owner"].as_u64())
        .unwrap_or(original.author_id);
    let source = context
        .and_then(|context| context["source"].as_str())
        .unwrap_or_default();
    restore_bound(
        &row,
        &shared.provider,
        (channel, message),
        (author, source),
        &original.text,
    )
    .map(Some)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
impl OwnerTurn {
    pub async fn claimed_for_test(
        shared: &Shared,
        channel: ChannelId,
    ) -> (Self, tokio::sync::oneshot::Receiver<Attempt>) {
        let mailbox = shared.mailbox(channel);
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let front = owner.front().ok_or("no front")?;
                owner.grant_front(&front)?;
                Ok(front)
            })
            .await
            .unwrap();
        let claim = claim_turn(&mailbox, front.1.message_id, &front);
        let claim = claim.await.ok().flatten().unwrap();
        let (settled, result) = tokio::sync::oneshot::channel();
        let turn = Self {
            mailbox,
            runtime: Some(shared.clone()),
            claim,
            settled,
            origin: InputOrigin::Discord,
            late: Default::default(),
            recovery: Default::default(),
            refusal: Default::default(),
        };
        (turn, result)
    }
}
