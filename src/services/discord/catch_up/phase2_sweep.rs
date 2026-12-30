use super::*;

pub(super) const RECENT_LIMIT: u8 = 20;

pub(super) async fn scan_channel<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel_id: ChannelId,
    retained: &mut Option<RetainedBarrier>,
    bots: &SweepBotIds,
    recent: Vec<serenity::Message>,
) -> usize {
    let CatchUpDeps {
        shared, provider, ..
    } = context.deps;
    let current_bot_user_id = context.current_bot_user_id;
    let Some(last_bot_idx) = recent.iter().position(|m| {
        Some(m.author.id.get()) == current_bot_user_id
            && !super::super::http::message_text(m).trim().is_empty()
    }) else {
        return 0;
    };
    if last_bot_idx == 0 {
        return 0;
    }
    let Some(mut channel_scan) = try_channel_scan(shared, channel_id, None) else {
        return 0;
    };
    let last_bot_response_id = recent[last_bot_idx].id.get();
    let unanswered_slice = &recent[..last_bot_idx];
    let scan_after = scan_progress::read(channel_id);
    let receipt_end =
        unanswered_slice.partition_point(|msg| scan_after.is_none_or(|after| msg.id.get() > after));
    let Some(shared_delivered_ids) = settled_ledger_consult::shared_delivered_ids(
        shared.pg_pool.as_ref(),
        channel_id,
        &unanswered_slice[..receipt_end],
        "phase2",
    )
    .await
    else {
        return 0;
    };
    let barrier = retained.map(|r| r.barrier);
    let live_checkpoint = shared.last_message_ids.get(&channel_id).map(|v| *v);
    let checkpoint =
        live_checkpoint.map(|checkpoint| settled_frontier::clamp_retry_cursor(checkpoint, barrier));
    let mut progress = recovery::Scan {
        scan_checkpoint: checkpoint.or(Some(last_bot_response_id)),
        unanswered: Some(recovery::Unanswered { checkpoint }),
        frontier: SettledFrontier::behind(barrier),
        stats: CatchUpScanStats {
            returned: recent.len(),
            ..Default::default()
        },
        ..Default::default()
    };
    let phase2_prior = recovery::recover_messages(
        context,
        channel_id,
        &mut channel_scan,
        bots,
        recovery::History {
            scanned: &recent,
            delivered: shared_delivered_ids,
            consumed_retry: None,
        },
        unanswered_slice.iter().rev(),
        &mut progress,
    )
    .await;
    let recovery::Scan {
        scan_checkpoint,
        frontier,
        retry_exhausted,
        stats,
        ..
    } = progress;
    let durable = frontier.newest();
    if let Some(newest) = durable {
        advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
    }
    channel_scan.settled(durable);
    if let Some(next) = frontier.retained_barrier(scan_checkpoint, retry_exhausted) {
        if let Some(open) = retained {
            if next.barrier < open.barrier {
                open.barrier = next.barrier;
                open.retry_after = open.retry_after.min(next.retry_after);
            }
            open.exhausted |= next.exhausted;
        } else {
            *retained = Some(next);
        }
    }
    finish_hold_scan(shared, channel_id, phase2_prior, durable, *retained);

    let ts = chrono::Local::now().format("%H:%M:%S");
    if stats.recovered > 0 {
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP phase2: recovered {} unanswered message(s) for channel {}",
            stats.recovered,
            channel_id
        );
    }
    tracing::info!(target: "agentdesk::services::discord::catch_up",
        "  [{ts}] 🔍 catch-up phase2 scan: channel={} unanswered={} stats={:?} checkpoint_start={:?} durable={:?} retry_exhausted={}",
        channel_id,
        unanswered_slice.len(),
        stats,
        checkpoint,
        durable,
        retry_exhausted,
    );
    stats.recovered
}
