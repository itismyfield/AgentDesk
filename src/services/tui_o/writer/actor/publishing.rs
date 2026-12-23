//! Runs one channel's capture and delivery phases in spool order.

use super::*;
use crate::services::tui_o::writer;

/// [`run_projecting`] that also publishes what the channel still owes, beside its count.
pub(super) async fn run_publishing<P, L, A, B>(
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    (mut stop, resumed): (watch::Receiver<bool>, watch::Sender<bool>),
    (unsettled, owing): (Unsettled, Owing),
    (utc, readers, producer_absent, native): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<ReaderConfig>,
        bool,
        Option<native_input::NativePort>,
    ),
    mut commands: Option<codex_submission::Receiver>,
) -> Option<StopCause>
where
    P: DiscordPort,
    L: DeliveryLease,
    A: AlarmSink,
    B: BindingEvents,
{
    let mut writer = writer.with_repost_stop(stop.clone());
    let mut deriver = fresh_resume::configured_writer_deriver(&mut writer, provider);
    #[cfg(unix)]
    let native_notices = native.as_ref().map(native_input::NativePort::notice_lookup);
    #[cfg(not(unix))]
    let native_notices = None;
    deriver.native_notices(native_notices.clone());
    writer.native_notices = native_notices;
    let mut sources = Sources::new(writer.channel(), provider, Arc::clone(&bindings))
        .with_suspension(writer.suspension.clone())
        .with_producer_absent(producer_absent)
        .with_native_inputs(native.is_some());
    if let Some(readers) = readers {
        sources = sources.with_readers(readers);
    }
    if let Some(anchors) = sources.reply_anchors() {
        writer.attach_reply_anchors(anchors);
    }
    let owed = VecDeque::new();
    let ready = admission::owed_delivery_ready(writer.channel());
    let verified = ready.then(|| writer::owed::OwedLog::new(writer.channel(), provider));
    let mut actor = Actor {
        replay_deferred: false,
        writer,
        deriver,
        owed,
        verified,
        sources,
        bindings,
        notice: None,
        waiting: Waiting::default(),
        scope_hold: None,
        boot_previous_nonce: None,
        clock: (
            tokio::time::Instant::now(),
            utc.unwrap_or_else(chrono::Utc::now),
        ),
    };
    let selection = actor.writer.suspension.clone();
    let restore = provider == ShadowProvider::Codex;
    if restore {
        match selection.restore_current(actor.writer.store()) {
            Ok(restored) => {
                if !restored
                    && crate::services::tui_prompt_dedupe::clear_relaunch::fresh_scope_eligible(
                        actor.writer.channel(),
                    )
                {
                    actor.boot_previous_nonce = actor
                        .writer
                        .store()
                        .fresh_selection()
                        .ok()
                        .flatten()
                        .map(|record| record.nonce);
                }
            }
            Err(error) => {
                actor.writer.stop(WriterAlarm::Halted {
                    detail: format!("fresh selection restore: {error:?}"),
                });
                return actor.writer.stop_cause().cloned();
            }
        }
    }
    let mut boot_backlog = Some(writer::restart_end::BootBacklog::new(
        actor.writer.store(),
        provider,
        actor.bindings.as_ref(),
        &selection,
    ));
    let progress = writer::progress::Publisher::new(actor.writer.channel());
    let mut sources_resumed = false;
    let mut observed_first_drain = false;
    let mut hold = Some("boot");
    let mut unsettled_cache = UnsettledCache::default();
    let mut tick = idle::Tick::new(&actor);
    let mut restart_notices = writer::restart_notice::Delivery::default();
    let mut next: Option<Duration> = None;
    while !actor.writer.is_stopped() && !*stop.borrow() {
        actor.writer.retry_cycle = None;
        let wake = match next.take() {
            Some(delay) => {
                let delay = actor.card_deadline().map_or(delay, |deadline| {
                    delay.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
                });
                match tick
                    .wait(&mut actor, &owing.demand, &mut commands, &mut stop, delay)
                    .await
                {
                    idle::Wake::Stop => break,
                    wake => wake,
                }
            }
            None => idle::Wake::Timer,
        };
        if actor.writer.is_stopped() || *stop.borrow() {
            break;
        }
        next = Some(POLL_INTERVAL);
        // Producers' wakes (new output, clear, cancel, restart witness) and bindings reach re-post
        // here; a timer wake with unchanged inputs keeps its quiet turn off PostgreSQL.
        if matches!(wake, idle::Wake::Signal) {
            actor.writer.wake_repost();
        }
        actor.writer.retry_cycle = Some(writer::local_retry::RetryCycle::default());
        match actor.rescope() {
            fresh_resume::Rescope::Changed => {
                tick.rescoped();
                unsettled_cache = UnsettledCache::default();
                actor.writer.wake_repost();
                hold = Some("rescoped");
                sources_resumed = false;
                resumed.send_replace(false);
            }
            fresh_resume::Rescope::Busy => {
                hold = Some("scope_busy");
                next = None;
                actor.writer.retry_cycle = None;
                // Later source reads can take the same lock, so defer the whole poll.
                tokio::select! {
                    () = tokio::time::sleep(POLL_INTERVAL) => {},
                    changed = stop.changed() => if changed.is_err() { break },
                }
                continue;
            }
            fresh_resume::Rescope::Unchanged => {}
        }
        if actor.writer.is_stopped() {
            break;
        }
        let retention_now = utc.map_or_else(std::time::SystemTime::now, |_| actor.utc_now().into());
        let blocked = if hold.is_some() {
            hold
        } else if actor
            .card_deadline()
            .is_some_and(|deadline| deadline <= tokio::time::Instant::now())
        {
            Some("card_deadline")
        } else if !actor.debt_waits() {
            Some("debt")
        } else if restart_notices.pending() {
            Some("restart_notices")
        } else if owing.demand.wanted() {
            Some("owing")
        } else if actor.sources.take_spool_retention_due(retention_now) {
            Some("spool_retention")
        } else if actor.sources.reader_maintenance_due(actor.writer.store()) {
            Some("reader_maint")
        } else {
            None
        };
        #[cfg(unix)]
        let before_sources = actor.sources.native_state();
        #[cfg(unix)]
        let native_work = native.as_ref().map(|port| (port, before_sources));
        #[cfg(not(unix))]
        let native_work = None;
        let (needs_work, _offer) =
            tick.needs_work(actor.writer.store(), provider, blocked, native_work);
        if !needs_work {
            let serial = actor.writer.store().ledger().next_serial();
            actor.repost_if_ready(sources_resumed).await;
            if actor.writer.store().ledger().next_serial() != serial {
                hold = Some("reposted");
                progress.publish(actor.progress());
            }
            // Retention health advances on the observation even when output waits for input.
            if !actor.writer.is_stopped() && actor.sources_allowed() {
                actor.sources.publish_reader_count(&mut actor.writer);
            }
            actor.publish_unsettled(&unsettled, &mut unsettled_cache);
            continue;
        }
        let restart_ready = match writer::restart_end::refresh(
            &mut actor.writer,
            &mut actor.deriver,
            actor.bindings.as_ref(),
            provider,
        )
        .await
        {
            Ok(()) => true,
            Err(alarm) => {
                if !sources_resumed {
                    resumed.send_replace(false);
                }
                tracing::warn!(?alarm, "[tui_o] restart witness remains unreadable");
                false
            }
        };
        if restart_ready && sources_resumed {
            resumed.send_replace(true);
        }
        let mut fresh = Vec::new();
        if !sources_resumed
            && restart_ready
            && actor.sources_allowed()
            && actor.start_notice_migration()
        {
            let phase = actor.writer.boot.phase("resume");
            let (writer, deriver) = (&mut actor.writer, &mut actor.deriver);
            deriver.boot_backlog = boot_backlog.take();
            let restored = match &mut actor.verified {
                Some(log) => actor.sources.resume(writer, deriver, log),
                None => actor.sources.resume(writer, deriver, &mut actor.owed),
            };
            boot_backlog = deriver.boot_backlog.take();
            if let Err(alarm @ WriterAlarm::BindingLogUnavailable { .. }) = restored {
                actor.writer.alarm(alarm);
                phase.finish_resume("waiting", actor.writer.store().ledger(), &actor.deriver);
                continue;
            }
            let restored = restored.and_then(|()| actor.sources.follow(&mut actor.writer));
            if let Err(alarm) = restored {
                actor.writer.stop(alarm);
            }
            actor.replay_deferred = actor.verified.is_none() && actor.sources.replayed.deferred;
            actor.stage_tool_cards(false);
            phase.finish_resume(
                if actor.writer.is_stopped() {
                    "stopped"
                } else {
                    "ok"
                },
                actor.writer.store().ledger(),
                &actor.deriver,
            );
            sources_resumed = true;
            if !actor.writer.is_stopped() {
                if let Some(boot) = boot_backlog.take() {
                    actor.writer.stale_backlog =
                        Some(boot.finish(actor.writer.store(), selection.clone()));
                }
                actor.boot_previous_nonce = None;
                actor.project_operator_resumes();
                fresh = actor.persist_notice_evidence();
                if !actor.writer.is_stopped() {
                    actor.writer.halt_cleared();
                    resumed.send_replace(true);
                }
            }
        }
        if sources_resumed {
            actor.expire_sources(retention_now).await;
        }
        actor.prepare_notices(&fresh, native.as_ref()).await;
        actor.observe_waiting(false);
        let drain = actor.writer.boot.first_drain();
        let serial_before = drain
            .as_ref()
            .map(|_| actor.writer.store().ledger().next_serial());
        let now = actor.utc_now();
        if actor.delivery_allowed() {
            actor
                .writer
                .retry_local_with_boot_hold(now, boot_backlog.is_some())
                .await;
            actor.refilter_after_open();
        }
        let observe_drain = sources_resumed && !actor.owed.is_empty() && !observed_first_drain;
        observed_first_drain |= observe_drain;
        if boot_backlog.is_none() && !actor.writer.has_local_retry() {
            actor.deliver_owed(&progress, observe_drain).await;
        } else if observe_drain {
            for piece in actor.owed.iter().filter_map(writer::diagnostics::piece) {
                writer::diagnostics::drain_piece(piece, "local_retry", None);
            }
        }
        // A restart-cut episode's one notice goes after this poll's owed pieces.
        let notice_ready =
            sources_resumed && actor.delivery_allowed() && !actor.writer.has_local_retry();
        actor
            .writer
            .deliver_restart_notices(&mut restart_notices, notice_ready)
            .await;
        let notice_pending = notice_ready
            && actor.writer.boot_capture_ready()
            && !actor.owes_boot_progress()
            && actor
                .deriver
                .cards
                .as_ref()
                .is_none_or(|cards| cards.post_deadline().is_none());
        if notice_pending && actor.writer.deliver_stale_notice(provider).await {
            actor.writer.stale_backlog = None;
        }
        if let Some(drain) = drain {
            let prepared = actor
                .writer
                .store()
                .ledger()
                .next_serial()
                .saturating_sub(serial_before.unwrap_or(0));
            drain.finish_with(
                if actor.writer.is_stopped() {
                    "stopped"
                } else {
                    "ok"
                },
                writer::boot::Details {
                    done: actor.writer.boot.done(),
                    prepared,
                    ..writer::boot::Details::default()
                },
            );
        }
        actor.repost_if_ready(sources_resumed).await;
        if sources_resumed && restart_ready {
            actor.collect_settled(retention_now, native.is_none());
        }
        let fresh = if restart_ready {
            actor.read_sources()
        } else {
            Vec::new()
        };
        let card_staged = restart_ready && actor.stage_tool_cards(true);
        if card_staged {
            next = Some(Duration::ZERO);
        }
        #[cfg(unix)]
        let native_checked = {
            let (source_revision, _) = actor.sources.native_state();
            if _offer.permits(source_revision != before_sources.0)
                && !actor.writer.is_stopped()
                && let Some(port) = &native
            {
                let retry = tick.retry_input(_offer, source_revision, actor.writer.store());
                actor.sources.offer_native_since(port, retry).await;
                tick.native_observed(source_revision);
                true
            } else {
                _offer == idle::Offer::Unchanged
            }
        };
        #[cfg(not(unix))]
        let native_checked = false;
        actor.prepare_notices(&fresh, native.as_ref()).await;
        if sources_resumed && restart_ready && native.is_some() {
            actor.collect_settled(retention_now, native_checked);
        }
        if !card_staged {
            actor.edit_tool_cards().await;
        }
        actor.observe_waiting(sources_resumed);
        let position = actor.progress();
        // A held input notice can survive without replay once its evidence is durable.
        if sources_resumed
            && restart_ready
            && !position.unsealed
            && !actor.replay_deferred
            && !actor.writer.is_stopped()
            && !actor.writer.has_local_retry()
            && actor.writer.store().ledger().unresolved().is_none()
            && actor.writer.store().ledger().violation().is_none()
            && actor
                .verified
                .as_ref()
                .is_none_or(|log| log.work.is_empty())
            && actor.notice_raw_independent()
            && let Err(alarm) = actor
                .sources
                .record_settled_parked(&mut actor.writer, &actor.deriver)
        {
            actor.writer.stop(alarm);
        }
        progress.publish(position);
        #[cfg(any(test, feature = "test-support"))]
        fresh_resume::note_work(actor.owed.len(), actor.deriver.has_unsealed());
        // A writer that stopped in this poll ends now, so its readiness drops before the next poll.
        if actor.writer.is_stopped() {
            break;
        }
        let channel = actor.writer.channel();
        let herdr = actor.publish_unsettled(&unsettled, &mut unsettled_cache);
        // A turn-mode carried turn closes on this read too, and a thread child's store retires on
        // it. Read only while a reader waits on it, so a channel nobody asks about adds no reads.
        if herdr
            || crate::services::tui_o::turn_mode::transcript_turns(channel)
            || crate::services::tui_o::cutover::thread_child(channel)
        {
            let asked = owing.demand.asked();
            if owing.demand.wanted() {
                owing.published.send_replace(actor.undelivered(asked));
            }
        }
        // Explicit signals drain new work promptly. A timer keeps the stop boundary before delivery.
        if matches!(wake, idle::Wake::Signal) && hold.is_none() && position.debt != 0 {
            next = Some(Duration::ZERO);
        }
        // Buffered projections stay in the deriver until a new record or restart witness arrives.
        hold = if !sources_resumed {
            Some("resume")
        } else if !restart_ready {
            Some("restart_witness")
        } else if !actor.debt_waits() {
            Some("debt")
        } else if position.unsealed {
            Some("unsealed")
        } else if notice_pending && actor.writer.stale_backlog.is_some() {
            Some("stale_notice")
        } else if actor.replay_deferred {
            Some("replay_deferred")
        } else if actor.scope_hold.is_some() {
            Some("scope_hold")
        } else if !actor.sources.quiescent_for_stamp() {
            Some("sources")
        } else {
            None
        };
    }
    actor.writer.stop_cause().cloned()
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    fn owes_boot_progress(&self) -> bool {
        let Some(boot) = &self.writer.stale_backlog else {
            return false;
        };
        self.owed.iter().any(|item| matches!(item, Derived::Piece(p)
            if boot.is_stale(p, self.deriver.owed_coord(item).as_ref())))
            || self.verified.as_ref().is_some_and(|log| log.work.iter().any(|w| {
                matches!(&w.derived, Derived::Piece(p) if boot.is_stale(p,
                    Some(&crate::services::tui_o::store::ledger::SettledCoord::new(w.source.clone(), w.range.clone()))))
            }))
    }

    fn publish_unsettled(&mut self, unsettled: &Unsettled, cache: &mut UnsettledCache) -> bool {
        // Herdr clear uses this projection even when no transcript bytes changed.
        let herdr = crate::services::session_host::thread_host::runs_herdr(self.writer.channel());
        if herdr {
            unsettled.send_replace(self.unsettled_with_cache(cache));
        }
        herdr
    }

    /// No debt, or only input notices each waiting on its retry or an unchanged dependency, so
    /// an unchanged stamp may stand in for the poll that would re-judge them.
    pub(super) fn debt_waits(&mut self) -> bool {
        let notices = self.notice_debt_open();
        let debt = self.progress().debt;
        if debt == 0 || debt != notices {
            return debt == 0;
        }
        let (cache, owners) = (
            std::mem::take(&mut self.writer.notice_cache),
            std::mem::take(&mut self.writer.notice_owners),
        );
        let waiting = cache.waiting(self.writer.store(), &owners);
        (self.writer.notice_cache, self.writer.notice_owners) = (cache, owners);
        waiting
    }

    async fn repost_if_ready(&mut self, resumed: bool) {
        // Re-post holds no exact permit, so a verified channel never runs it.
        if resumed
            && (self.writer.stale_backlog.is_none() || self.writer.boot_capture_ready())
            && self.verified.is_none()
            && self.notice_only_owed()
            && !self.writer.has_local_retry()
            && self.delivery_allowed()
        {
            self.writer.repost_turn().await;
        }
    }
}
