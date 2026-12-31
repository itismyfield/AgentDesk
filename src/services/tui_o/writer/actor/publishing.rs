use super::*;
use crate::services::tui_o::writer;

pub(super) async fn run_publishing<P, L, A, B>(
    writer: ChannelWriter<P, L, A>,
    provider: ShadowProvider,
    bindings: Arc<B>,
    (mut stop, resumed): (watch::Receiver<bool>, watch::Sender<bool>),
    owing: Owing,
    (utc, readers, producer_absent, native): (
        Option<chrono::DateTime<chrono::Utc>>,
        Option<ReaderConfig>,
        bool,
        Option<native_input::NativePort>,
    ),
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
    writer.judge_stale_with(Arc::clone(&bindings));
    let owed = VecDeque::new();
    let mut actor = Actor {
        replay_deferred: false,
        writer,
        deriver,
        owed,
        sources,
        bindings,
        notice: None,
        waiting: Waiting::default(),
        clock: (
            tokio::time::Instant::now(),
            utc.unwrap_or_else(chrono::Utc::now),
        ),
    };
    actor.deriver.track_owed_coords();
    let selection = actor.writer.suspension.clone();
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
    let mut tick = idle::Tick::new(&actor);
    let mut next: Option<Duration> = None;
    while !actor.writer.is_stopped() && !*stop.borrow() {
        actor.writer.retry_cycle = None;
        let wake = match next.take() {
            Some(delay) => {
                let delay = actor.card_deadline().map_or(delay, |deadline| {
                    delay.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
                });
                match tick.wait(&owing.demand, &mut stop, delay).await {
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
        if matches!(wake, idle::Wake::Signal) {
            actor.writer.wake_repost();
        }
        actor.writer.retry_cycle = Some(writer::local_retry::RetryCycle::default());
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
        let native_work = native
            .as_ref()
            .map(|port| (port, before_sources, actor.sources.unsettled_source()));
        #[cfg(not(unix))]
        let native_work = None;
        let (needs_work, _offer) =
            tick.needs_work(actor.writer.store(), provider, blocked, native_work);
        if !needs_work {
            let serial = actor.writer.store().ledger().next_serial();
            actor.repost_if_ready(sources_resumed).await;
            if actor.writer.store().ledger().next_serial() != serial
                || actor.writer.stale_backlog.is_some()
            {
                hold = Some("reposted");
                progress.publish(actor.progress());
            }
            if !actor.writer.is_stopped() {
                actor.sources.publish_reader_count(&mut actor.writer);
            }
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
            Ok(()) => {
                if hold == Some("restart_witness") {
                    actor.writer.halt_cleared();
                }
                let openers = actor.deriver.restart_projection().failed_openers();
                actor.sources.install_failures(openers);
                true
            }
            Err(alarm) => {
                if !sources_resumed {
                    resumed.send_replace(false);
                }
                actor.writer.alarm(alarm);
                false
            }
        };
        if !sources_resumed && restart_ready && actor.start_notice_migration() {
            let phase = actor.writer.boot.phase("resume");
            let (writer, deriver) = (&mut actor.writer, &mut actor.deriver);
            deriver.boot_backlog = boot_backlog.take();
            let restored = tokio::select! {
                biased;
                _ = stop.wait_for(|stopped| *stopped) => break,
                result = actor.sources.resume_with_clock(writer, deriver, &mut actor.owed, std::time::SystemTime::now(), &std::time::SystemTime::now) => result,
            };
            boot_backlog = deriver.boot_backlog.take();
            if let Err(alarm @ WriterAlarm::BindingLogUnavailable { .. }) = restored {
                actor.writer.alarm(alarm);
                phase.finish_resume("waiting", actor.writer.store().ledger(), &actor.deriver);
                continue;
            }
            let restored = match restored {
                Ok(()) => actor.sources.follow_async(&mut actor.writer).await,
                error => error,
            };
            if let Err(alarm) = restored {
                actor.writer.stop(alarm);
            }
            actor.replay_deferred = actor.sources.replayed.deferred;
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
                actor.project_operator_resumes();
                actor.persist_notice_evidence();
                if !actor.writer.is_stopped() {
                    actor.writer.halt_cleared();
                }
            }
        }
        let can_resume = restart_ready && sources_resumed && !actor.writer.is_stopped();
        let recovering = can_resume && actor.writer.store().ledger().awaiting_origin();
        if can_resume && !recovering {
            resumed.send_replace(true);
        }
        if sources_resumed {
            actor.expire_sources(retention_now).await;
        }
        actor.prepare_notices().await;
        actor.observe_waiting(false);
        let drain = actor.writer.boot.first_drain();
        let serial_before = drain
            .as_ref()
            .map(|_| actor.writer.store().ledger().next_serial());
        let now = actor.utc_now();
        actor
            .writer
            .retry_local_with_boot_hold(now, boot_backlog.is_some())
            .await;
        if recovering
            && !actor.writer.is_stopped()
            && !actor.writer.store().ledger().awaiting_origin()
        {
            resumed.send_replace(true);
        }
        if sources_resumed {
            actor.exclude_released_backlog().await;
        }
        actor.refilter_after_open();
        if can_resume && let Some(run) = &mut actor.deriver.summary {
            actor.writer.answers(run.starting.take(), &mut run.finished);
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
        let backlog_settled = sources_resumed
            && !actor.writer.has_local_retry()
            && actor.writer.boot_capture_ready()
            && !actor.owes_boot_progress()
            && actor
                .deriver
                .cards
                .as_ref()
                .is_none_or(|cards| cards.post_deadline().is_none());
        if backlog_settled && let Some(boot) = actor.writer.stale_backlog.take() {
            actor.writer.boot.stale_backlog(boot.excluded);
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
        if restart_ready {
            if owing.demand.wanted()
                && let Some(observe) = &owing.producer_absent
            {
                actor.sources.observe_pending_producer(observe).await;
            }
            tokio::select! {
                biased;
                _ = stop.wait_for(|stopped| *stopped) => break,
                _ = actor.read_sources() => {}
            }
        }
        let card_staged = restart_ready && actor.stage_tool_cards(true);
        if card_staged {
            next = Some(Duration::ZERO);
        }
        #[cfg(unix)]
        let native_checked = {
            let (source_revision, _) = actor.sources.native_state();
            let port = native.as_ref().filter(|_| {
                _offer.permits(source_revision != before_sources.0) && !actor.writer.is_stopped()
            });
            if port.is_some()
                && (!actor.notice_only_owed()
                    || actor.writer.has_local_retry()
                    || actor.writer.store().ledger().unresolved().is_some())
                && crate::services::tui_o::cutover::project_execution(actor.writer.channel())
            {
                tick.native_changed();
                false
            } else if let Some(port) = port {
                let retry = tick.retry_input(_offer, source_revision, actor.writer.store());
                tokio::select! {
                    biased;
                    _ = stop.wait_for(|stopped| *stopped) => break,
                    _ = actor.sources.offer_native_since(port, retry) => {}
                }
                tick.native_observed(source_revision);
                true
            } else {
                _offer == idle::Offer::Unchanged
            }
        };
        #[cfg(not(unix))]
        let native_checked = false;
        actor.prepare_notices().await;
        if sources_resumed && restart_ready && native.is_some() {
            actor.collect_settled(retention_now, native_checked);
        }
        if !card_staged {
            actor.edit_tool_cards().await;
        }
        if restart_ready
            && sources_resumed
            && let Some(summary) = &mut actor.deriver.summary
        {
            for thoughts in summary.thoughts() {
                actor.writer.advance_thoughts(thoughts).await;
            }
        }
        actor.observe_waiting(sources_resumed);
        let position = actor.progress();
        if sources_resumed
            && restart_ready
            && !position.unsealed
            && !actor.replay_deferred
            && !actor.writer.is_stopped()
            && !actor.writer.has_local_retry()
            && actor.writer.store().ledger().unresolved().is_none()
            && actor.writer.store().ledger().violation().is_none()
            && actor.notice_raw_independent()
            && let Err(alarm) = actor
                .sources
                .record_settled_parked(&mut actor.writer, &actor.deriver)
        {
            actor.writer.stop(alarm);
        }
        progress.publish(position);
        if actor.writer.is_stopped() {
            break;
        }
        let channel = actor.writer.channel();
        let hosted = crate::services::session_host::thread_host::current_execution_cached(channel)
            .endpoint()
            .is_some();
        if hosted
            || crate::services::tui_o::turn_mode::confirmed(channel)
            || crate::services::tui_o::cutover::thread_child(channel)
        {
            let asked = owing.demand.asked();
            if owing.demand.wanted() {
                owing.published.send_replace(actor.undelivered(asked));
            }
        }
        if matches!(wake, idle::Wake::Signal) && hold.is_none() && position.debt != 0 {
            next = Some(Duration::ZERO);
        }
        hold = if !sources_resumed {
            Some("resume")
        } else if !restart_ready {
            Some("restart_witness")
        } else if !actor.debt_waits() {
            Some("debt")
        } else if position.unsealed {
            Some("unsealed")
        } else if actor.writer.stale_backlog.is_some() {
            Some("stale_backlog")
        } else if actor.replay_deferred {
            Some("replay_deferred")
        } else if !actor.sources.quiescent_for_stamp() {
            Some("sources")
        } else {
            None
        };
    }
    actor.writer.stop_cause().cloned()
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) async fn exclude_released_backlog(&mut self) {
        if !std::mem::take(&mut self.writer.confirmation_released) || self.writer.is_stopped() {
            return;
        }
        if let Err(alarm) = self.sources.follow_async(&mut self.writer).await {
            self.writer.stop(alarm);
            return;
        }
        let owed = self
            .owed
            .iter()
            .filter_map(|item| self.deriver.owed_coord(item));
        let owed: std::collections::HashSet<_> = owed.map(|coord| coord.source).collect();
        let provider = self.deriver.provider();
        let released = self
            .writer
            .released_backlog(provider, &|source| owed.contains(source));
        if let Some(mut released) = released {
            if let Some(prior) = self.writer.stale_backlog.take() {
                released.absorb(prior);
            }
            self.writer.stale_backlog = Some(released);
        }
    }

    fn owes_boot_progress(&self) -> bool {
        let Some(boot) = &self.writer.stale_backlog else {
            return false;
        };
        self.owed.iter().any(|item| {
            matches!(item, Derived::Piece(p)
            if boot.is_stale(p, self.deriver.owed_coord(item).as_ref()))
        })
    }

    pub(super) fn debt_waits(&mut self) -> bool {
        let notices = self.notice_debt_open();
        let debt = self.progress().debt;
        if debt == 0 || debt != notices {
            return debt == 0;
        }
        let cache = std::mem::take(&mut self.writer.notice_cache);
        let waiting = cache.waiting(self.writer.store());
        self.writer.notice_cache = cache;
        waiting
    }

    async fn repost_if_ready(&mut self, resumed: bool) {
        if resumed
            && (self.writer.stale_backlog.is_none() || self.writer.boot_capture_ready())
            && self.notice_only_owed()
            && !self.writer.has_local_retry()
        {
            self.writer.repost_turn().await;
        }
        if resumed {
            self.exclude_released_backlog().await;
        }
    }
}
