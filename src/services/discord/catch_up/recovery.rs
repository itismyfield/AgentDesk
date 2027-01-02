use super::*;
use crate::services::chat::mailbox_ops::mailbox_snapshot;
use adk_engine::services::recovery_known_ids::recovery_known_arms_and_ids;

pub(super) struct History<'a> {
    pub(super) scanned: &'a [serenity::Message],
    pub(super) delivered: HashSet<u64>,
    pub(super) consumed_retry: Option<CatchUpRetryState>,
}

#[derive(Default)]
pub(super) struct Scan {
    pub(super) scan_checkpoint: Option<u64>,
    pub(super) recovery_after: Option<u64>,
    pub(super) unanswered: Option<Unanswered>,
    pub(super) frontier: SettledFrontier,
    pub(super) retry_exhausted: bool,
    pub(super) stats: CatchUpScanStats,
    pub(super) actionable_too_old_count: usize,
    pub(super) ttl_retired: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Unanswered {
    pub(super) checkpoint: Option<u64>,
}

#[derive(PartialEq, Eq)]
enum Block {
    Capacity,
    Utility,
    Command,
    Deferred,
}

impl Scan {
    fn name(&self) -> &'static str {
        if self.unanswered.is_some() {
            "phase2"
        } else {
            "phase1"
        }
    }

    fn defer<A: CatchUpDiscordApi + ?Sized>(
        &mut self,
        context: &SweepContext<'_, A>,
        channel_id: ChannelId,
        mid: u64,
        history: &History<'_>,
        reason: Block,
    ) {
        let phase = self.name();
        let cursor = if reason == Block::Command {
            defer_unrecognized_command(&mut self.frontier, self.scan_checkpoint, mid)
        } else {
            self.frontier.seal(mid);
            self.frontier.retry_after(self.scan_checkpoint, mid)
        };
        let prior = history.consumed_retry;
        let CatchUpDeps { shared, clock, .. } = context.deps;
        if reason == Block::Capacity {
            let next =
                arm_catch_up_retry_preserving_prior(shared, channel_id, cursor, prior, clock);
            tracing::info!(target: "agentdesk::services::discord::catch_up", phase, channel_id = channel_id.get(), message_id = mid, retry_after = next, "catch-up: queue cap reached");
            return;
        }
        let next = rearm_catch_up_retry_after_defer(shared, channel_id, cursor, prior, clock);
        if reason == Block::Utility {
            tracing::warn!(target: "agentdesk::services::discord::catch_up", phase, channel_id = channel_id.get(), message_id = mid, retry_after = next, "catch-up: utility bot identity unavailable; preserving checkpoint before ambiguous message");
        }
        self.retry_exhausted |= next.is_none();
    }

    async fn expire<A: CatchUpDiscordApi + ?Sized>(
        &mut self,
        context: &SweepContext<'_, A>,
        (msg, text): (&serenity::Message, &str),
        channel_id: ChannelId,
        age: (i64, i64),
        notify_if_unrecorded: bool,
        retry: Option<CatchUpRetryState>,
    ) -> bool {
        let CatchUpDeps {
            api, shared, clock, ..
        } = context.deps;
        let mid = msg.id.get();
        let checkpoint = self.scan_checkpoint;
        let preserve = |frontier: &mut SettledFrontier| {
            frontier.seal(mid);
            arm_catch_up_retry_preserving_prior(
                shared,
                channel_id,
                frontier.retry_after(checkpoint, mid),
                retry,
                clock,
            );
        };
        let notify = if let Some(pool) = shared.pg_pool.as_ref().filter(|_| notify_if_unrecorded) {
            match crate::db::turns::discord_input_recorded(pool, channel_id.get(), mid).await {
                Ok(recorded) => !recorded,
                Err(error) => {
                    tracing::warn!(target: "agentdesk::services::discord::catch_up", channel_id = channel_id.get(), message_id = mid, %error, "catch-up: expiry notice evidence unread; preserving checkpoint");
                    preserve(&mut self.frontier);
                    return false;
                }
            }
        } else {
            false
        };
        let recorded = if retry.is_some_and(|s| s.hold_expired_at(context.scan_instant)) {
            if self
                .frontier
                .retained_barrier(self.scan_checkpoint, false)
                .is_some()
            {
                self.frontier.seal(mid);
                return false;
            }
            let Some(recorded) = record_exhausted_hold_expiry(api, shared, retry, msg, text).await
            else {
                self.frontier.seal(mid);
                return false;
            };
            self.ttl_retired = true;
            recorded
        } else {
            let (age_secs, max_age_secs) = age;
            let record = crate::db::relay_dead_letter::RelayDeadLetterRecord {
                kind: crate::db::relay_dead_letter::KIND_CATCH_UP_TOO_OLD.to_string(),
                channel_id: channel_id.to_string(),
                author_id: Some(msg.author.id.get().to_string()),
                message_id: Some(mid.to_string()),
                content: text.to_owned(),
                reason: format!("age_secs={age_secs} > max_age_secs={max_age_secs}"),
            };
            #[cfg(any(test, feature = "test-support"))]
            let recorded = api
                .record_too_old_dead_letter(shared.pg_pool.as_ref(), record)
                .await;
            #[cfg(not(any(test, feature = "test-support")))]
            let recorded =
                crate::db::relay_dead_letter::record_too_old(shared.pg_pool.as_ref(), record).await;
            let Some(recorded) = recorded else {
                preserve(&mut self.frontier);
                return false;
            };
            recorded
        };
        if recorded == crate::db::relay_dead_letter::TooOldRecordOutcome::Inserted {
            self.actionable_too_old_count += 1;
            if notify {
                api.reply_to_expired(msg, restart_notice::expired(1)).await;
            }
        }
        true
    }
}

pub(super) async fn recover_messages<'m, A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel_id: ChannelId,
    scan: &mut retry_state::CatchUpChannelScan<'_>,
    bots: &SweepBotIds,
    history: History<'_>,
    messages: impl Iterator<Item = &'m serenity::Message> + Clone,
    pass: &mut Scan,
) -> Option<CatchUpRetryState> {
    let CatchUpDeps {
        api,
        shared,
        provider,
        ..
    } = context.deps;
    let name = pass.name();
    use crate::db::agents::{
        channel_history_floor, channel_snapshot, resolve_channel_ai, selection_from,
    };
    let mut floor = None;
    let select = async {
        if let Some(pool) = &shared.pg_pool {
            let id = channel_id.get();
            let state = channel_snapshot(pool, id).await?;
            floor = channel_history_floor(&state);
            let known = session_runtime::known_thread_parent(channel_id);
            let saved = selection_from(&state)?;
            if saved.is_none() && known.is_none() {
                return Ok(None);
            }
            let parent = known.unwrap_or_else(|| o_threads::policy_channel(provider, id));
            let p = crate::db::agents::channel_ai(pool, id, parent, provider, None).await?;
            if saved.is_some_and(|(selected, prior)| selected == p && prior.is_some()) {
                shared.transfer_waiting(channel_id).await?;
            }
            if p != *provider {
                return shared.channel_runtime(channel_id, &p).await.map(Some);
            }
        }
        Ok(None)
    }
    .await;
    let Ok(target) = select else {
        pass.defer(
            context,
            channel_id,
            messages.clone().next()?.id.get(),
            &history,
            Block::Deferred,
        );
        return history.consumed_retry;
    };
    let current_bot = context.current_bot_user_id;
    let mut noticed = classification::noticed_messages(history.scanned, current_bot);
    let mut arms = HashMap::new();
    let mut known = HashSet::new();
    let mut settled = HashSet::new();
    let mut observed = None;
    let selected = target.as_ref().map(|t| (&t.shared, &t.provider));
    for (runtime, p) in std::iter::once((shared, provider)).chain(selected) {
        let snapshot = mailbox_snapshot(runtime, channel_id).await;
        observed = Some(snapshot.claim_observation);
        let (extra, ids) = recovery_known_arms_and_ids(&snapshot);
        arms.extend(extra);
        known.extend(ids);
        queue::held_sources::merge_v2_held_sources(runtime, channel_id, &mut arms, &mut known)
            .await;
        let ledger = settled_ledger_consult::read(p, channel_id);
        settled.extend(ledger.settle(&snapshot, &mut arms, &mut known));
        if let Some(ctx) = crate::services::chat::outbound::bot_http::context(&runtime.http) {
            let bot = ctx.cache.current_user().id.get();
            noticed.extend(classification::noticed_messages(history.scanned, Some(bot)));
        }
    }
    settled.extend(&history.delivered);
    scan.merge_dispatched(&mut arms, &mut known);
    let consumed = consumed_commands::read(provider, channel_id).await;
    let retry = if let Some(unanswered) = &mut pass.unanswered {
        let prior = catch_up_retry_prior(shared, channel_id, history.consumed_retry);
        if let Some(hold) = prior.filter(|s| s.is_exhausted_hold()) {
            unanswered.checkpoint = Some(hold.checkpoint);
            pass.scan_checkpoint = unanswered.checkpoint;
        }
        prior
    } else {
        history.consumed_retry
    };
    let unanswered = pass.unanswered;
    let parent = session_runtime::known_thread_parent(channel_id)
        .unwrap_or_else(|| o_threads::policy_channel(provider, channel_id.get()));
    let owned = adk_runtime::services::remote_agent_mailbox::historical_messages(
        shared.pg_pool.as_ref(),
        messages
            .clone()
            .filter_map(crate::services::chat::ids::candidate_message_id)
            .collect(),
    )
    .await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let planned = target.as_ref().map_or(provider, |target| &target.provider);
    let reference =
        catch_up_message_age_reference_time(context.scan_wall_time, context.scan_instant, retry);
    let hold_expired = retry.is_some_and(|s| s.hold_expired_at(context.scan_instant));
    for msg in messages {
        let mid = msg.id.get();
        if unanswered.is_some() && scan_progress::read(channel_id).is_some_and(|after| mid <= after)
        {
            continue;
        }
        match &owned {
            Ok(ids) if ids.contains(&mid) => {
                pass.stats.record(CatchUpClassification::Duplicate);
                pass.frontier.settle(mid);
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: "agentdesk::services::discord::catch_up", phase = name, channel_id = channel_id.get(), message_id = mid, %error, "remote mailbox custody lookup deferred");
                pass.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
        }
        use super::super::http::{Handoff, handoff_token, original_handoff};
        if !hold_expired
            && bots.command == status::UtilityBotUserIdResolution::Unavailable
            && handoff_token(msg).is_some()
        {
            pass.defer(context, channel_id, mid, &history, Block::Utility);
            break;
        }
        let handoff = original_handoff(shared.pg_pool.as_ref(), msg, bots.command.user_id()).await;
        let msg = match &handoff {
            Ok(Handoff::Ordinary) => msg,
            Ok(Handoff::Received(message)) => message.as_ref(),
            Ok(Handoff::Duplicate) => {
                pass.stats.record(CatchUpClassification::Duplicate);
                pass.frontier.settle(mid);
                continue;
            }
            Err(_) => {
                pass.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
        };
        let received = (api.reader().receive)(msg);
        let (rejection, deferred_human_rejection) = classification::catch_up_turn_rejection(
            &received.turn,
            current_bot,
            shared.known_slash_commands.get(),
            &bots.allowed,
            bots.command,
            bots.notify,
        );
        if let Some(reason) = rejection {
            use crate::services::chat::turn_admission::TurnMessageRejection::*;
            let outcome = match reason {
                SystemKind => CatchUpClassification::SystemKind,
                SelfAuthored => CatchUpClassification::SelfAuthored,
                HumanMention { .. } | RegisteredSlash => CatchUpClassification::NotAllowed,
            };
            if unanswered.is_none() || outcome == CatchUpClassification::NotAllowed {
                pass.frontier.settle(mid);
            }
            pass.stats.record(outcome);
            continue;
        }
        if crate::services::chat::turn_admission::should_skip_for_missing_required_mention(
            &shared.settings.read().await.require_mention_channel_ids,
            ChannelId::new(parent),
            current_bot.is_some_and(|id| {
                ids::content_has_explicit_user_mention(&msg.content, serenity::UserId::new(id))
            }),
        ) {
            if current_bot.is_none() {
                pass.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
            pass.frontier.settle(mid);
            pass.stats.record(CatchUpClassification::NotAllowed);
            continue;
        }
        let age_reference =
            tenure_gate::credited_reference(shared, reference, *msg.id.created_at());
        let (age_secs, max_age_secs, notify_if_unrecorded) = match unanswered {
            None => {
                let author = msg.author.id.get();
                let human = !msg.author.bot
                    && msg.webhook_id.is_none()
                    && !bots.allowed.contains(&author)
                    && bots.command.user_id() != Some(author)
                    && bots.notify.user_id() != Some(author);
                let held = (human || provider == &ProviderKind::Antigravity)
                    && pass.recovery_after.is_some_and(|after| mid > after);
                let limit = if held {
                    phase1_sweep::RECOVERY_WINDOW
                } else {
                    context.max_age
                };
                (
                    age_reference
                        .signed_duration_since(*msg.id.created_at())
                        .num_seconds(),
                    limit.as_secs() as i64,
                    held && human,
                )
            }
            Some(Unanswered { checkpoint }) => {
                let age = match phase2_pre_gate(&received, &known, checkpoint, age_reference) {
                    Phase2PreGate::Skip => continue,
                    Phase2PreGate::Duplicate => {
                        let duplicate = CatchUpClassification::Duplicate;
                        pass.stats.record(duplicate);
                        if checkpoint.is_none_or(|saved| mid > saved) {
                            pass.frontier
                                .record_skipped(mid, duplicate, arms.get(&mid).copied());
                        }
                        continue;
                    }
                    Phase2PreGate::TooOld { age_secs } if !history.delivered.contains(&mid) => {
                        log_catch_up_phase2_age_out(channel_id, ids::message_id(msg.id), age_secs);
                        if !hold_expired {
                            pass.stats.record(CatchUpClassification::TooOld);
                            continue;
                        }
                        age_secs
                    }
                    Phase2PreGate::TooOld { age_secs } | Phase2PreGate::Proceed { age_secs } => {
                        age_secs
                    }
                };
                (age, phase2::MAX_AGE_SECS, false)
            }
        };
        let text = received.text.trim();
        let view = CatchUpMessageView {
            message_id: mid,
            author_id: msg.author.id.get(),
            author_is_bot: msg.author.bot,
            deferred_human_rejection,
            age_secs,
            trimmed_text: o_threads::classification_text(text, &received),
        };
        let expired = hold_expired && age_secs > max_age_secs;
        let decision = classify_catch_up_message_with_utility_resolution(
            &view,
            &known,
            &settled,
            max_age_secs,
            &bots.allowed,
            hold_utility_resolution(
                expired,
                bots.command,
                (view.author_is_bot && view.trimmed_text.starts_with("DISPATCH:"))
                    .then_some(view.author_id),
            ),
            hold_utility_resolution(expired, bots.notify, None),
            settings::author_authorized(shared, msg.author.id.get()).await,
        );
        let CatchUpClassificationDecision::Determinate(mut outcome) = decision else {
            pass.defer(context, channel_id, mid, &history, Block::Utility);
            break;
        };
        let intervention = catch_up_intervention_text(text);
        let command = consumed.evidence(
            &intervention,
            ids::message_id(msg.id),
            history.scanned,
            current_bot,
        );
        if command == TextCommandEvidence::Consumed
            && (outcome == CatchUpClassification::Recover
                || (unanswered.is_none() && outcome == CatchUpClassification::TooOld))
        {
            outcome = CatchUpClassification::Settled;
        } else if outcome == CatchUpClassification::Recover
            && command == TextCommandEvidence::ReplierUnknown
        {
            pass.defer(context, channel_id, mid, &history, Block::Command);
            break;
        }
        if matches!(
            outcome,
            CatchUpClassification::Recover | CatchUpClassification::TooOld
        ) && let Some(pool) = &shared.pg_pool
        {
            use crate::services::chat::input::dispatch::replay_admission::discord_input;
            use crate::services::cluster::intake_router_hook::owner_record::input_start;
            use crate::services::tui_o::cutover::intake_route::input_writer;

            let input = discord_input(
                planned.as_str(),
                channel_id.get(),
                msg.id.get(),
                [],
                &intervention,
            );
            match input_start::peer_holds_source(pool, &input, &local, input_writer).await {
                Ok(true) => {
                    pass.stats.record(CatchUpClassification::Duplicate);
                    pass.frontier.settle(mid);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, message_id = mid, "routed custody lookup deferred");
                    pass.defer(context, channel_id, mid, &history, Block::Deferred);
                    break;
                }
                Ok(false) => {}
            }
        }
        if outcome != CatchUpClassification::Recover {
            let too_old = outcome == CatchUpClassification::TooOld;
            if unanswered.is_some() {
                pass.stats.record(outcome);
                if too_old {
                    if pass.frontier.can_settle(mid)
                        && record_exhausted_hold_expiry(api, shared, retry, msg, text)
                            .await
                            .is_some()
                    {
                        pass.frontier.settle(mid);
                    } else {
                        pass.frontier.seal(mid);
                    }
                    break;
                }
                if (outcome == CatchUpClassification::NotAllowed
                    && deferred_human_rejection != classification::DeferredHumanRejection::None)
                    || (outcome == CatchUpClassification::Settled
                        && history.delivered.contains(&mid))
                {
                    pass.frontier.settle(mid);
                }
                continue;
            }
            if too_old
                && !pass
                    .expire(
                        context,
                        (msg, text),
                        channel_id,
                        (age_secs, max_age_secs),
                        notify_if_unrecorded && command != TextCommandEvidence::ReplierUnknown,
                        retry,
                    )
                    .await
            {
                break;
            }
            pass.frontier
                .record_skipped(mid, outcome, arms.get(&mid).copied());
            pass.stats.record(outcome);
            if pass.ttl_retired {
                break;
            }
            continue;
        }
        if let Some(pool) = &shared.pg_pool {
            let assigned = crate::db::agents::auto_channel_assignment(pool, channel_id.get()).await;
            if !assigned.is_ok_and(|saved| saved.is_none_or(|a| &a.provider == planned)) {
                pass.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
        }
        if floor.is_none_or(|f| mid <= f)
            && let Some(pool) = &shared.pg_pool
        {
            let current =
                resolve_channel_ai(pool, channel_id.get(), parent, provider, None, Some(mid)).await;
            if !current.is_ok_and(|p| &p == planned) {
                pass.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
            floor = Some(mid.saturating_sub(1));
        }
        let enqueue = o_threads::enqueue_recovered_message(
            context,
            (channel_id, observed?, target.as_ref()),
            msg,
            &received,
            &intervention,
            noticed.contains(&mid),
            &consumed,
        )
        .await;
        let commit = classify_phase2_enqueue_commit(&enqueue);
        let safe_commit = match commit {
            Phase2EnqueueCommit::Capacity => {
                pass.defer(context, channel_id, mid, &history, Block::Capacity);
                break;
            }
            Phase2EnqueueCommit::Deferred => false,
            Phase2EnqueueCommit::Accepted
            | Phase2EnqueueCommit::DuplicateQueued
            | Phase2EnqueueCommit::NotYetEvidenced => true,
        };
        if !safe_commit {
            log_catch_up_enqueue_not_accepted(name, channel_id, ids::message_id(msg.id), &enqueue);
            pass.defer(context, channel_id, mid, &history, Block::Deferred);
            break;
        }
        if commit == Phase2EnqueueCommit::Accepted {
            pass.stats.record(CatchUpClassification::Recover);
            if unanswered.is_none() {
                api.cleanup_recovered_catch_up_hourglass(shared, msg);
            }
        } else {
            pass.stats.record(CatchUpClassification::Duplicate);
        }
        pass.frontier.record_duplicate_commit(mid, commit);
    }
    retry
}
