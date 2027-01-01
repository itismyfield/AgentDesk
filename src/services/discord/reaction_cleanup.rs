use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::reaction_lifecycle::own_reactions;
use super::{SharedData, ids, marks};

pub(in crate::services::chat) fn cleanup_recovered_catch_up_hourglass(
    shared: &Arc<SharedData>,
    msg: &serenity::Message,
) -> Option<tokio::task::JoinHandle<()>> {
    let target = marks::TurnViewTarget::intake_user_message(
        ids::channel_id(msg.channel_id),
        ids::message_id(msg.id),
    );
    let own = own_reactions(msg);
    let cleanup = marks::recovered_reaction_cleanup(shared, target, &own)?;
    Some(super::task_supervisor::spawn_observed(
        "recovered_catch_up_hourglass",
        cleanup,
    ))
}

#[cfg(test)]
#[path = "reaction_cleanup/tests"]
mod tests {
    use super::*;

    fn reaction(name: &str, me: bool) -> serenity::MessageReaction {
        serde_json::from_value(serde_json::json!({
            "count": 1, "count_details": {"normal": 1, "burst": 0}, "me": me, "me_burst": false,
            "emoji": {"id": null, "name": name}, "burst_colors": []
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn recovered_catch_up_message_removes_stale_hourglass() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let mut msg = serenity::Message::default();
        msg.channel_id = serenity::ChannelId::new(1514980137932000000);
        msg.id = serenity::MessageId::new(1515631448300000008);
        assert!(cleanup_recovered_catch_up_hourglass(&shared, &msg).is_none());
        msg.reactions = vec![
            reaction("⏳", false),
            reaction("✅", true),
            reaction("👀", true),
        ];
        assert!(cleanup_recovered_catch_up_hourglass(&shared, &msg).is_none());
        let channel = ids::channel_id(msg.channel_id);
        let message = ids::message_id(msg.id);
        let target = marks::TurnViewTarget::intake_user_message(channel, message);
        let prior = marks::TurnViewOwner::for_message(channel, message, 1);
        assert!(
            shared
                .turn_view_reconciler
                .note_turn_started(
                    &shared,
                    target,
                    prior,
                    marks::TurnViewIdentity::IntakeShared,
                    "old_start"
                )
                .await
        );
        let next = Arc::get_mut(&mut shared).unwrap();
        next.turn_view_reconciler = Default::default();
        next.restart.current_generation = 2;
        msg.reactions
            .extend([reaction("⏳", true), reaction("⚠", true)]);
        let cleanup =
            marks::recovered_reaction_cleanup(&shared, target, &own_reactions(&msg)).unwrap();
        tokio::pin!(cleanup);
        assert!(futures::poll!(cleanup.as_mut()).is_pending());
        assert!(futures::poll!(cleanup.as_mut()).is_pending());
        let writes = || {
            shared
                .turn_view_reconciler
                .ops()
                .into_iter()
                .map(|op| (op.emoji, op.add))
                .collect::<Vec<_>>()
        };
        assert_eq!(writes(), [('⏳', false)]);
        let start = marks::note_intake_turn_started_current_with_attempt(
            &shared,
            channel,
            message,
            "new_start",
        )
        .await;
        assert!(start.attempt().is_some());
        assert_eq!(writes(), [('⏳', false), ('⏳', true)]);
        cleanup.await;
        assert_eq!(writes(), [('⏳', false), ('⏳', true), ('⚠', false)]);
    }
}
