use super::*;

pub(super) struct History<'a> {
    pub(super) scanned: &'a [serenity::Message],
    pub(super) delivered: HashSet<u64>,
    pub(super) consumed_retry: Option<CatchUpRetryState>,
}

#[derive(Default)]
pub(super) struct Checkpoint {
    pub(super) scan_checkpoint: Option<u64>,
    pub(super) recovery_after: Option<u64>,
    pub(super) frontier: SettledFrontier,
    pub(super) retry_exhausted: bool,
    pub(super) stats: CatchUpScanStats,
    pub(super) actionable_too_old_count: usize,
    pub(super) ttl_retired: bool,
}

pub(super) struct Unanswered {
    pub(super) frontier: Phase2Frontier,
    pub(super) checkpoint: Option<u64>,
    pub(super) read_through: Option<u64>,
    pub(super) checkpoint_start: Option<u64>,
    pub(super) retry_after: Option<u64>,
    pub(super) stats: Phase2RecoveryStats,
}

impl Unanswered {
    fn settle(&mut self, mid: u64) {
        self.frontier.recovered(mid);
        self.checkpoint = advance_phase2_checkpoint(self.checkpoint, mid);
    }
}

pub(super) enum Phase<'a> {
    Checkpoint(&'a mut Checkpoint),
    Unanswered(&'a mut Unanswered),
}

#[derive(PartialEq, Eq)]
enum Block {
    Capacity,
    Utility,
    Command,
    Deferred,
}

impl Phase<'_> {
    fn defer<A: CatchUpDiscordApi + ?Sized>(
        &mut self,
        context: &SweepContext<'_, A>,
        channel_id: ChannelId,
        mid: u64,
        history: &History<'_>,
        reason: Block,
    ) {
        let (cursor, prior, phase) = match self {
            Self::Checkpoint(p) => {
                let cursor = if reason == Block::Command {
                    defer_unrecognized_command(&mut p.frontier, p.scan_checkpoint, mid)
                } else {
                    p.frontier.seal(mid);
                    p.frontier.retry_after(p.scan_checkpoint, mid)
                };
                (cursor, history.consumed_retry, "phase1")
            }
            Self::Unanswered(p) => {
                p.frontier.seal(mid);
                let cursor = p.frontier.retry_cursor(p.checkpoint);
                let mut prior = history.consumed_retry;
                if reason == Block::Utility && p.read_through.is_none_or(|read| mid > read) {
                    let retry = CatchUpRetryState {
                        phase2_range: Some((mid, history.scanned[0].id.get())),
                        ..CatchUpRetryState::new_at(cursor, context.scan_instant)
                    };
                    prior = Some(retry_state::merge_catch_up_retry_state(prior, retry));
                }
                (cursor, prior, "phase2")
            }
        };
        let CatchUpDeps { shared, clock, .. } = context.deps;
        let next = if reason == Block::Capacity {
            let next =
                arm_catch_up_retry_preserving_prior(shared, channel_id, cursor, prior, clock);
            tracing::info!(target: "agentdesk::services::discord::catch_up", phase, channel_id = channel_id.get(), message_id = mid, retry_after = next, "catch-up: queue cap reached");
            Some(next)
        } else {
            let next = rearm_catch_up_retry_after_defer(shared, channel_id, cursor, prior, clock);
            if reason == Block::Utility {
                tracing::warn!(target: "agentdesk::services::discord::catch_up", phase, channel_id = channel_id.get(), message_id = mid, retry_after = next, "catch-up: utility bot identity unavailable; preserving checkpoint before ambiguous message");
            }
            next
        };
        match self {
            Self::Checkpoint(p) => p.retry_exhausted |= next.is_none(),
            Self::Unanswered(p) => {
                p.retry_after = next;
                p.stats.deferred += 1;
            }
        }
    }
}

impl Checkpoint {
    async fn expire<A: CatchUpDiscordApi + ?Sized>(
        &mut self,
        context: &SweepContext<'_, A>,
        msg: &serenity::Message,
        channel_id: ChannelId,
        age: (i64, i64),
        notify_if_unrecorded: bool,
        retry: Option<CatchUpRetryState>,
    ) -> bool {
        let CatchUpDeps {
            api,
            shared,
            provider,
            clock,
            ..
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
            let Some(recorded) = record_exhausted_hold_expiry(api, shared, retry, msg).await else {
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
                content: msg.content.trim().to_owned(),
                reason: format!("age_secs={age_secs} > max_age_secs={max_age_secs}"),
            };
            let Some(recorded) = api
                .record_too_old_dead_letter(shared.pg_pool.as_ref(), record)
                .await
            else {
                preserve(&mut self.frontier);
                return false;
            };
            recorded
        };
        if recorded == crate::db::relay_dead_letter::TooOldRecordOutcome::Inserted {
            self.actionable_too_old_count += 1;
            if notify {
                api.reply_to_expired(
                    msg,
                    restart_notice::expired(provider == &ProviderKind::Antigravity, 1),
                )
                .await;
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
    mut phase: Phase<'_>,
) -> Option<CatchUpRetryState> {
    let CatchUpDeps {
        api,
        shared,
        provider,
        ..
    } = context.deps;
    let name = match &phase {
        Phase::Checkpoint(_) => "phase1",
        Phase::Unanswered(_) => "phase2",
    };
    let mailbox = mailbox_snapshot(shared, channel_id).await;
    let (mut arms, mut known) = recovery_known_arms_and_ids(&mailbox);
    super::super::queue_io::held_sources::merge_v2_held_sources(
        shared, channel_id, &mut arms, &mut known,
    )
    .await;
    #[cfg(unix)]
    if matches!(phase, Phase::Unanswered(_)) {
        super::super::outbound::completed_turn_ledger::o_pending::project(
            shared,
            provider,
            channel_id.get(),
        )
        .await;
    }
    let mut settled =
        settled_ledger_consult::read(provider, channel_id).settle(&mailbox, &mut arms, &mut known);
    settled.extend(&history.delivered);
    let injected = inject_disposition::scan_view(provider);
    injected.merge(&mut arms, &mut known);
    scan.merge_dispatched(&mut arms, &mut known);
    injected.log_hits(name, channel_id, messages.clone().map(|m| m.id.get()));
    let consumed = consumed_commands::read(provider, channel_id);
    let retry = match &mut phase {
        Phase::Checkpoint(_) => history.consumed_retry,
        Phase::Unanswered(p) => {
            let prior = catch_up_retry_prior(shared, channel_id, history.consumed_retry);
            if let Some(hold) = prior.filter(|s| s.is_exhausted_hold()) {
                p.checkpoint = Some(hold.checkpoint);
            }
            p.checkpoint_start = p.checkpoint;
            prior
        }
    };
    let capacity = catch_up_remaining_queue_capacity(match phase {
        Phase::Checkpoint(_) => mailbox_snapshot(shared, channel_id)
            .await
            .intervention_queue
            .len(),
        Phase::Unanswered(_) => mailbox.intervention_queue.len(),
    });
    let current_bot = context.current_bot_user_id;
    let noticed = classification::noticed_messages(history.scanned, current_bot);
    let owned = adk_runtime::services::remote_agent_mailbox::historical_messages(
        shared.pg_pool.as_ref(),
        messages.clone().map(|m| m.id.get()).collect(),
    )
    .await;
    let reference =
        catch_up_message_age_reference_time(context.scan_wall_time, context.scan_instant, retry);
    let hold_expired = retry.is_some_and(|s| s.hold_expired_at(context.scan_instant));
    for msg in messages {
        let mid = msg.id.get();
        if let Phase::Unanswered(p) = &mut phase
            && scan_progress::read(provider, channel_id).is_some_and(|after| mid <= after)
        {
            p.stats.skipped += 1;
            continue;
        }
        match &owned {
            Ok(ids) if ids.contains(&mid) => {
                match &mut phase {
                    Phase::Checkpoint(p) => {
                        p.stats.record(CatchUpClassification::Duplicate);
                        p.frontier.settle(mid);
                    }
                    Phase::Unanswered(p) => {
                        p.stats.duplicate += 1;
                        p.settle(mid);
                    }
                }
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: "agentdesk::services::discord::catch_up", phase = name, channel_id = channel_id.get(), message_id = mid, %error, "remote mailbox custody lookup deferred");
                phase.defer(context, channel_id, mid, &history, Block::Deferred);
                break;
            }
        }
        let (rejection, deferred_human_rejection) = classification::catch_up_turn_rejection(
            msg,
            current_bot,
            shared.known_slash_commands.get(),
            &bots.allowed,
            bots.command,
            bots.notify,
        );
        if let Some(reason) = rejection {
            use router::TurnMessageRejection::*;
            let outcome = match reason {
                SystemKind => CatchUpClassification::SystemKind,
                SelfAuthored => CatchUpClassification::SelfAuthored,
                HumanMention { .. } | RegisteredSlash => CatchUpClassification::NotAllowed,
            };
            match &mut phase {
                Phase::Checkpoint(p) => {
                    p.frontier.record_skipped(mid, outcome, None);
                    p.stats.record(outcome);
                }
                Phase::Unanswered(p) => {
                    if outcome == CatchUpClassification::NotAllowed {
                        p.settle(mid);
                    }
                    p.stats.skipped += 1;
                }
            }
            continue;
        }
        let age_reference =
            tenure_gate::credited_reference(shared, reference, *msg.id.created_at());
        let (age_secs, max_age_secs, notify_if_unrecorded) = match &mut phase {
            Phase::Checkpoint(p) => {
                let author = msg.author.id.get();
                let human = !msg.author.bot
                    && msg.webhook_id.is_none()
                    && !bots.allowed.contains(&author)
                    && bots.command.user_id() != Some(author)
                    && bots.notify.user_id() != Some(author);
                let held = (human || provider == &ProviderKind::Antigravity)
                    && p.recovery_after.is_some_and(|after| mid > after);
                let limit = if held {
                    phase1_sweep::RECOVERY_WINDOW
                } else if retry
                    .and_then(|s| s.phase2_range)
                    .is_some_and(|(a, b)| (a..=b).contains(&mid))
                {
                    context
                        .max_age
                        .max(Duration::from_secs(phase2::MAX_AGE_SECS as u64))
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
            Phase::Unanswered(p) => {
                let age = match phase2_pre_gate(msg, &known, p.checkpoint, age_reference) {
                    Phase2PreGate::Skip => {
                        p.stats.skipped += 1;
                        continue;
                    }
                    Phase2PreGate::Duplicate => {
                        p.stats.duplicate += 1;
                        p.checkpoint = p.frontier.after_membership_skip(p.checkpoint, &arms, mid);
                        continue;
                    }
                    Phase2PreGate::TooOld { age_secs } if !history.delivered.contains(&mid) => {
                        p.stats.skipped += 1;
                        log_catch_up_phase2_age_out(channel_id, msg.id, age_secs);
                        if !hold_expired {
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
        let text = msg.content.trim();
        let view = CatchUpMessageView {
            message_id: mid,
            author_id: msg.author.id.get(),
            author_is_bot: msg.author.bot,
            deferred_human_rejection,
            age_secs,
            trimmed_text: o_threads::classification_text(text, msg),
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
            discord_io::author_authorized(shared, msg.author.id.get()).await,
        );
        let CatchUpClassificationDecision::Determinate(mut outcome) = decision else {
            phase.defer(context, channel_id, mid, &history, Block::Utility);
            break;
        };
        let intervention = catch_up_intervention_text(text);
        let command = consumed.evidence(&intervention, msg.id, history.scanned, current_bot);
        if command == TextCommandEvidence::Consumed
            && (outcome == CatchUpClassification::Recover
                || (matches!(phase, Phase::Checkpoint(_))
                    && outcome == CatchUpClassification::TooOld))
        {
            outcome = CatchUpClassification::Settled;
        } else if outcome == CatchUpClassification::Recover
            && command == TextCommandEvidence::ReplierUnknown
        {
            phase.defer(context, channel_id, mid, &history, Block::Command);
            break;
        }
        if outcome != CatchUpClassification::Recover {
            match &mut phase {
                Phase::Checkpoint(p) => {
                    if outcome == CatchUpClassification::TooOld
                        && !p
                            .expire(
                                context,
                                msg,
                                channel_id,
                                (age_secs, max_age_secs),
                                notify_if_unrecorded
                                    && command != TextCommandEvidence::ReplierUnknown,
                                retry,
                            )
                            .await
                    {
                        break;
                    }
                    p.frontier
                        .record_skipped(mid, outcome, arms.get(&mid).copied());
                    p.stats.record(outcome);
                    if p.ttl_retired {
                        break;
                    }
                }
                Phase::Unanswered(p) => {
                    if outcome == CatchUpClassification::TooOld {
                        if p.frontier.can_durably_settle(mid)
                            && record_exhausted_hold_expiry(api, shared, retry, msg)
                                .await
                                .is_some()
                        {
                            p.settle(mid);
                        } else {
                            p.frontier.seal(mid);
                        }
                        break;
                    }
                    if (outcome == CatchUpClassification::NotAllowed
                        && deferred_human_rejection != classification::DeferredHumanRejection::None)
                        || (outcome == CatchUpClassification::Settled
                            && history.delivered.contains(&mid))
                    {
                        p.settle(mid);
                    }
                    p.stats.skipped += 1;
                }
            }
            continue;
        }
        let count = match &mut phase {
            Phase::Checkpoint(p) => p.stats.recovered,
            Phase::Unanswered(p) => {
                p.stats.eligible += 1;
                debug_assert!(should_phase2_recover_message(mid, p.checkpoint, &known));
                p.stats.enqueued
            }
        };
        if count >= capacity {
            phase.defer(context, channel_id, mid, &history, Block::Capacity);
            break;
        }
        let enqueue = o_threads::enqueue_recovered_message(
            context,
            (channel_id, mailbox.claim_observation),
            msg,
            &intervention,
            noticed.contains(&mid),
            &consumed,
        )
        .await;
        let commit = classify_phase2_enqueue_commit(&enqueue);
        let safe_commit = match commit {
            Phase2EnqueueCommit::Deferred => false,
            Phase2EnqueueCommit::LastItemDedup => catch_up_last_item_dedup_is_checkpoint_safe(
                mailbox_snapshot(shared, channel_id)
                    .await
                    .intervention_queue
                    .last(),
                msg.id,
            ),
            Phase2EnqueueCommit::Accepted
            | Phase2EnqueueCommit::DuplicateActiveTurn
            | Phase2EnqueueCommit::DuplicateQueued
            | Phase2EnqueueCommit::NotYetEvidenced => true,
        };
        if !safe_commit {
            log_catch_up_enqueue_not_accepted(name, channel_id, msg.id, &enqueue);
            phase.defer(context, channel_id, mid, &history, Block::Deferred);
            break;
        }
        match &mut phase {
            Phase::Checkpoint(p) => {
                if commit == Phase2EnqueueCommit::Accepted {
                    p.stats.record(CatchUpClassification::Recover);
                    api.cleanup_recovered_catch_up_hourglass(shared, msg);
                    p.frontier.settle(mid);
                } else {
                    p.stats.record(CatchUpClassification::Duplicate);
                    if commit == Phase2EnqueueCommit::LastItemDedup {
                        p.frontier.settle(mid);
                    } else {
                        p.frontier.record_duplicate_commit(mid, commit);
                    }
                }
            }
            Phase::Unanswered(p) => {
                known.insert(mid);
                if commit == Phase2EnqueueCommit::Accepted {
                    p.stats.enqueued += 1;
                    p.settle(mid);
                } else {
                    p.stats.duplicate += 1;
                    p.checkpoint = if commit == Phase2EnqueueCommit::LastItemDedup {
                        advance_phase2_checkpoint(p.checkpoint, mid)
                    } else {
                        p.frontier.after_duplicate_commit(commit, p.checkpoint, mid)
                    };
                }
            }
        }
    }
    retry
}
