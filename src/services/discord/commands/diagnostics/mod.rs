use super::super::formatting::send_long_message_ctx;
use super::super::{Context, Error};
use crate::services::discord::id_bridge;

mod reports {
    #[cfg(test)]
    use crate::services::discord::{ChannelId, Intervention, ProviderKind, runtime_store};
    pub(in crate::services::discord) use adk_discord::services::discord::commands::diagnostics::reports::*;
    #[cfg(test)]
    use std::fs;
    #[cfg(test)]
    mod queue_report_tests {
        use super::*;
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::discord::commands::control::cancel_queued::parse_queued_message_id;
        use crate::services::discord::health::test_support::queued_at_generation;
        use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

        fn queued_intervention(message_id: u64) -> Intervention {
            Intervention {
                author_id: UserId::new(2),
                source_message_queued_generations: vec![SourceMessageQueuedGeneration::new(
                    MessageId::new(message_id),
                    1,
                )],
                text: "queued prompt".to_string(),
                ..queued_at_generation(message_id, 1)
            }
        }

        #[test]
        fn queue_report_exposes_all_primary_ids_as_cancel_queued_inputs() {
            let channel_id = ChannelId::new(7);
            let expected_ids = (1_000..1_030).collect::<Vec<_>>();
            let mut queues = std::collections::HashMap::new();
            queues.insert(
                channel_id,
                expected_ids
                    .iter()
                    .copied()
                    .map(queued_intervention)
                    .collect::<Vec<_>>(),
            );

            let report = build_queue_report_sync(
                &queues,
                &ProviderKind::Claude,
                "queue-report-test-token",
                channel_id,
                false,
            );
            let rendered_ids = report
                .split('`')
                .skip(1)
                .step_by(2)
                .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                .map(str::to_owned)
                .collect::<Vec<_>>();

            assert_eq!(rendered_ids.len(), expected_ids.len());
            assert_eq!(rendered_ids.last().map(String::as_str), Some("1029"));
            assert!(
                rendered_ids.iter().all(|id| parse_queued_message_id(id)
                    .is_some_and(|parsed| parsed.get().to_string() == *id)),
                "every rendered primary ID must be accepted by /cancel-queued"
            );
            assert!(
                report.len() <= 2_000,
                "a maximum-size queue report must fit Discord's message limit"
            );
        }

        #[tokio::test(flavor = "current_thread")]
        async fn queue_report_shows_waiting_v2_items_in_memory_and_on_disk() {
            use crate::services::turn_orchestrator::QueuePersistenceContext;
            use serde_json::json;

            let shared = crate::services::discord::make_shared_data_for_tests();
            let provider = ProviderKind::Claude;
            let channel = ChannelId::new(7_273_091);
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            let handle = shared.mailbox(channel);
            handle
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            fs::create_dir_all(
                runtime_store::discord_pending_queue_root()
                    .unwrap()
                    .join(provider.as_str())
                    .join(&shared.token_hash),
            )
            .unwrap();

            let empty = build_queue_report(&shared, &provider, channel, false).await;
            assert!(empty.contains("In-memory: (empty)"), "{empty}");
            assert!(empty.contains("Disk: (empty)"), "{empty}");

            let item: crate::services::turn_orchestrator::PendingQueueItem =
                serde_json::from_value(json!({
                    "author_id": 2, "message_id": 1234, "channel_id": channel.get(),
                    "queued_generation": 1, "text": "waiting V2 prompt"
                }))
                .unwrap();
            assert!(
                handle
                    .v2_request(move |owner| {
                        Ok(owner.as_mut().unwrap().enqueue_fixture(&item).unwrap())
                    })
                    .await
                    .unwrap()
            );
            let snapshot = handle.snapshot().await;
            assert_eq!(snapshot.queue_depth(), 1);

            let health = build_health_report(&shared, &provider, channel).await;
            let status = build_status_report(&shared, &provider, channel).await;
            assert!(health.contains("queued `1/1`"), "{health}");
            assert!(health.contains("interventions `1`"), "{health}");
            assert!(status.contains("interventions `1`"), "{status}");
            let report = build_queue_report(&shared, &provider, channel, false).await;
            assert_eq!(
                (
                    report.contains("In-memory: 1 item(s)") && report.contains("message_id `1234`"),
                    report.contains("Disk total: 1 item(s)")
                        && report.contains("`<@2>`: waiting V2 prompt"),
                ),
                (true, true),
                "{report}"
            );
            handle
                .v2_request(|slot| {
                    let snapshot = &mut slot.as_mut().unwrap().snapshot;
                    for id in 1235..=1264 {
                        let mut item = snapshot.items[0].clone();
                        item.message_id = id;
                        snapshot.items.push(item);
                    }
                    Ok(())
                })
                .await
                .unwrap();
            let full = build_queue_report(&shared, &provider, channel, false).await;
            assert!(full.contains("In-memory: 31 item(s)"), "{full}");
            assert!(
                full.contains("message_id `1234`") && full.contains("`1264`"),
                "{full}"
            );
        }
    }
}

mod status_all;

pub(in crate::services::discord) use reports::{
    build_health_report, build_queue_report, build_status_report,
};

/// /health — Show runtime health summary
#[poise::command(slash_command, rename = "health")]
pub(in crate::services::discord) async fn cmd_health(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/health");

    run_health(ctx).await
}

pub(super) async fn run_health(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text = build_health_report(
        &ctx.data().shared,
        &ctx.data().provider,
        id_bridge::channel_id(ctx.channel_id()),
    )
    .await;
    send_long_message_ctx(ctx, &text).await
}

/// /status — Show concise per-channel runtime state
#[poise::command(slash_command, rename = "status")]
pub(in crate::services::discord) async fn cmd_status(
    ctx: Context<'_>,
    #[description = "Show all visible channels"] all: Option<bool>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/status");
    if all == Some(true) {
        ctx.defer_ephemeral().await?;
        let text = status_all::report(ctx)
            .await
            .inspect_err(|error| tracing::warn!(%error, "status all could not read channels"))
            .unwrap_or_else(|_| "채널 상태를 읽지 못했습니다.".into());
        let reply = poise::CreateReply::default().content(text).ephemeral(true);
        crate::services::discord::text_reply::send(ctx, reply).await?;
        return Ok(());
    }
    run_status(ctx).await
}

pub(super) async fn run_status(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text = build_status_report(
        &ctx.data().shared,
        &ctx.data().provider,
        id_bridge::channel_id(ctx.channel_id()),
    )
    .await;
    send_long_message_ctx(ctx, &text).await
}

/// /queue — Show pending intervention queue state
#[poise::command(slash_command, rename = "queue")]
pub(in crate::services::discord) async fn cmd_queue(
    ctx: Context<'_>,
    #[description = "Show all channels (omit for current channel only)"] all: Option<bool>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/queue");

    let show_all = all.unwrap_or(false);
    let text = build_queue_report(
        &ctx.data().shared,
        &ctx.data().provider,
        id_bridge::channel_id(ctx.channel_id()),
        show_all,
    )
    .await;
    send_long_message_ctx(ctx, &text).await?;
    Ok(())
}

#[cfg(test)]
mod recovery_command_tests;
