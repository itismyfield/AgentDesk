use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::reaction_lifecycle::own_reactions;
use super::{SharedData, id_bridge, turn_view_reconciler};

pub(in crate::services::discord) fn cleanup_recovered_catch_up_hourglass(
    shared: &Arc<SharedData>,
    msg: &serenity::Message,
) -> Option<tokio::task::JoinHandle<()>> {
    let target = turn_view_reconciler::TurnViewTarget::intake_user_message(
        id_bridge::channel_id(msg.channel_id),
        id_bridge::message_id(msg.id),
    );
    let own = own_reactions(msg);
    let cleanup = turn_view_reconciler::recovered_reaction_cleanup(shared, target, &own)?;
    Some(super::task_supervisor::spawn_observed(
        "recovered_catch_up_hourglass",
        cleanup,
    ))
}

#[cfg(test)]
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
        let mut shared = crate::services::discord::make_shared_data_for_tests();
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
        let channel = id_bridge::channel_id(msg.channel_id);
        let message = id_bridge::message_id(msg.id);
        let target = turn_view_reconciler::TurnViewTarget::intake_user_message(channel, message);
        let prior = turn_view_reconciler::TurnViewOwner::for_message(channel, message, 1);
        assert!(
            shared
                .turn_view_reconciler
                .note_turn_started(
                    &shared,
                    target,
                    prior,
                    turn_view_reconciler::TurnViewIdentity::IntakeShared,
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
            turn_view_reconciler::recovered_reaction_cleanup(&shared, target, &own_reactions(&msg))
                .unwrap();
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
        let start = turn_view_reconciler::note_intake_turn_started_current_with_attempt(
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
