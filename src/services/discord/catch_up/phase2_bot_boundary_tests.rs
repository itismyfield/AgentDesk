//! Phase 2's newest-bot-post boundary against the live intake checkpoint, through the real sweep.

use super::*;

/// An input received but never recorded by intake (lost across a restart) is recovered even
/// when a later bot post, such as a queued placeholder for an earlier input, follows it.
#[tokio::test(flavor = "current_thread")]
async fn a_bot_post_does_not_hide_an_input_intake_never_recorded() {
    for (channel, unrecorded) in [(4_608_005, true), (4_608_006, false)] {
        let fx = Fixture::new().await;
        let channel_id = ChannelId::new(channel);
        let (checkpoint, m) = (id(1, 400), id(2, 120));
        let intake = id(3, 60);
        let missed = unrecorded.then(|| id(4, 59));
        let reply = id(if unrecorded { 5 } else { 4 }, 58);
        fx.seed_checkpoint(channel_id, checkpoint);
        fx.queue(channel_id, m).await;
        fx.shared.last_message_ids.insert(channel_id, intake.get());
        let bot_post = if unrecorded {
            discord_message(channel_id, reply, CURRENT_BOT_ID, true, "큐에 들어갔습니다")
        } else {
            own_reply(channel_id, reply)
        };
        let mut api = StrictApi::new(&fx.shared)
            .with_history(
                channel_id,
                vec![own_reply(channel_id, checkpoint), human(channel_id, m)],
            )
            .arriving_at(1, human(channel_id, intake))
            .arriving_at(1, bot_post);
        if let Some(missed) = missed {
            api = api.arriving_at(1, human(channel_id, missed));
        }

        fx.sweep(&api).await;

        let log = api.fetch_log();
        assert_eq!(log[0].2, [m.get()], "phase 1 stops at its queue barrier");
        assert_eq!(log[1].1, CatchUpFetchRequest::new(20));
        let recent: Vec<_> = [reply]
            .into_iter()
            .chain(missed)
            .chain([intake, m, checkpoint])
            .map(MessageId::get)
            .collect();
        assert_eq!(log[1].2, recent);
        let expected_enqueues: Vec<EnqueueRecord> = missed
            .into_iter()
            .map(|id| (id.get(), true, None))
            .collect();
        assert_eq!(
            api.enqueue_log(),
            expected_enqueues,
            "only a missed input is recovered"
        );
        let snapshot = discord::mailbox_snapshot(&fx.shared, channel_id).await;
        let queued_ids: Vec<_> = snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id)
            .collect();
        let expected_queue: Vec<_> = [m].into_iter().chain(missed).collect();
        assert_eq!(queued_ids, expected_queue);
    }
}
