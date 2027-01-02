use super::super::{Error, formatting::Context};
use crate::a2ui::command::reply;
use crate::services::chat::ids;

#[cfg(test)]
mod report_tests {
    pub(crate) use crate::services::chat::actions::reports::*;
    #[cfg(test)]
    use crate::services::chat::{Intervention, runtime_store};
    #[cfg(test)]
    use crate::{ChannelId, ProviderKind};
    #[cfg(test)]
    use std::fs;
    #[cfg(test)]
    mod queue_report_tests {
        use super::*;
        use crate::commands::cancel_queued::parse_queued_message_id;
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::chat::status::test_support::queued_at_generation;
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

            let items = queues.get_mut(&channel_id).unwrap();
            items[0].text =
                "운영 알림을 확인해 주세요.\n근거 (서버): /private/logs/dcserver.stdout.log".into();
            items[1].text = "루틴의 고정 지시\n[감지 내용]\n새 글 두 건".into();
            items[2].text = "사용자가 쓴 말".into();
            items[3].text = "요청 본문\n\n──────────\n📨 **회신 필수 계약**: 숨길 내용".into();
            assert!(
                queue_report(
                    &queues,
                    true,
                    Some(42),
                    crate::services::chat::messenger::post_url,
                    false
                )
                .0
                .contains("<#7>")
            );
            let (front, full) = queue_report(
                &queues,
                false,
                Some(42),
                crate::services::chat::messenger::post_url,
                false,
            );
            assert!(!front.contains("<#7>"));
            let full = full.unwrap();
            for view in [&front, &full] {
                assert!(view.contains("사용자가 쓴 말") && view.contains("요청 본문"));
                assert!(!view.contains("회신 필수 계약"));
                assert!(view.contains("운영 알림") && view.contains("새 글 두 건"));
                assert!(!view.contains("dcserver.stdout.log") && !view.contains("고정 지시"));
            }
            assert!(front.contains("외 25개") && front.encode_utf16().count() <= 2000);
            assert!(!front.contains("message_id") && !front.contains("1029"));
            for id in expected_ids {
                let link = format!("https://discord.com/channels/42/7/{id}");
                assert!(full.contains(&link));
                assert_eq!(parse_queued_message_id(&link), Some(MessageId::new(id)));
            }
        }

        #[tokio::test(flavor = "current_thread")]
        async fn queue_report_shows_waiting_v2_items_in_memory_and_on_disk() {
            use crate::services::turn_orchestrator::QueuePersistenceContext;
            use serde_json::json;

            let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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

            let (empty, _) = build_queue_report(
                &shared,
                &provider,
                channel,
                None,
                Some(42),
                crate::services::chat::messenger::post_url,
            )
            .await;
            assert!(empty.contains("대기 중인 글 없음"), "{empty}");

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

            let health = build_health_report(&shared, &provider).await;
            let (summary, status) = build_status_report(&shared, &provider, channel).await;
            assert!(summary.environment.starts_with("AI "));
            assert!(!summary.environment.contains("오토"));
            assert!(
                health.contains("대기 중인 글 1개") && !health.contains("interventions"),
                "{health}"
            );
            assert!(status.contains("interventions `1`"), "{status}");
            let (report, _) = build_queue_report(
                &shared,
                &provider,
                channel,
                None,
                Some(42),
                crate::services::chat::messenger::post_url,
            )
            .await;
            assert!(
                report.contains("<@2>")
                    && report.contains("<t:")
                    && report.contains("/42/7273091/1234)"),
                "{report}"
            );
            assert_eq!(report.matches("waiting V2 prompt").count(), 1);
            assert!(!report.contains("Disk") && !report.contains(&shared.token_hash));
            let unreadable = ChannelId::new(channel.get() + 1);
            let file = crate::services::turn_orchestrator::pending_queue_file_path(
                &provider,
                &shared.token_hash,
                unreadable,
            )
            .unwrap();
            fs::write(file, "[").unwrap();
            for ids in [vec![channel], vec![unreadable], vec![channel, unreadable]] {
                let visible = ids.iter().map(ToString::to_string).collect();
                let (all, _) = build_queue_report(
                    &shared,
                    &provider,
                    channel,
                    Some(&visible),
                    Some(42),
                    crate::services::chat::messenger::post_url,
                )
                .await;
                assert_eq!(all.contains("읽지 못"), ids.contains(&unreadable), "{all}");
                assert_eq!(
                    all.contains("waiting V2 prompt"),
                    ids.contains(&channel),
                    "{all}"
                );
                assert!(!all.contains("대기 중인 글 없음"), "{all}");
            }
        }
    }
}

mod status_all;

use crate::services::chat::actions::reports::{
    build_health_report, build_queue_report, build_status_report,
};

#[doc = "서버 전체 상태를 확인합니다"]
#[poise::command(slash_command, rename = "health")]
pub(crate) async fn cmd_health(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/health");

    run_health(ctx).await
}

pub(super) async fn run_health(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text = build_health_report(&ctx.data().shared, &ctx.data().provider).await;
    reply(ctx, &text, None, vec![]).await.map(drop)
}

#[doc = "이 채널의 실행 컴퓨터와 현재 상태를 확인합니다"]
#[poise::command(slash_command, rename = "status")]
pub(crate) async fn cmd_status(
    ctx: Context<'_>,
    #[description = "볼 수 있는 채널 전체 보기"] all: Option<bool>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/status");
    if all == Some(true) {
        ctx.defer_ephemeral().await?;
        let (text, details) = status_all::report(ctx)
            .await
            .inspect_err(|error| tracing::warn!(%error, "status all could not read channels"))
            .unwrap_or_else(|_| ("채널 상태를 읽지 못했어요.".into(), None));
        reply(ctx, &text, details, vec![]).await?;
        return Ok(());
    }
    run_status(ctx).await
}

pub(super) async fn run_status(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let channel = ids::channel_id(ctx.channel_id());
    let (user, name) = (ids::user_id(ctx.author().id), &ctx.author().name);
    let selected = ctx.data().selected_for_command(channel, user, name).await?;
    let data = selected.as_ref().unwrap_or(ctx.data());
    let (mut text, details) = build_status_report(&data.shared, &data.provider, channel).await;
    if let Some(pool) = &ctx.data().shared.pg_pool
        && let Some((next, Some(old))) =
            crate::db::agents::channel_selection(pool, ctx.channel_id().get()).await?
    {
        text.state = format!(
            "현재 답변은 {}, 다음 글부터는 {}입니다.\n{}",
            old.display_name(),
            next.display_name(),
            text.state
        );
    }
    crate::a2ui::command::report(
        ctx,
        &text.state,
        Some(&text.environment),
        Some(details),
        vec![],
    )
    .await
    .map(drop)
}

#[doc = "처리를 기다리는 글을 확인합니다"]
#[poise::command(slash_command, rename = "queue")]
pub(crate) async fn cmd_queue(
    ctx: Context<'_>,
    #[description = "모든 채널 보기"] all: Option<bool>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/queue");

    let visible = if all == Some(true) {
        ctx.defer_ephemeral().await?;
        let Some(gid) = ctx.guild_id() else {
            return reply(ctx, "서버에서만 전체 대기열을 볼 수 있어요.", None, vec![])
                .await
                .map(drop);
        };
        let Ok(channels) = status_all::visible_channels(
            [ctx.serenity_context().http.clone()],
            gid,
            ctx.author().id,
        )
        .await
        else {
            return reply(ctx, "읽을 수 있는 채널을 확인하지 못했어요.", None, vec![])
                .await
                .map(drop);
        };
        Some(
            channels
                .into_iter()
                .filter_map(|(id, p)| p.read_message_history().then_some(id))
                .collect(),
        )
    } else {
        ctx.defer().await?;
        None
    };
    let guild = ctx.guild_id().map(|g| g.get());
    let (text, details) = build_queue_report(
        &ctx.data().shared,
        &ctx.data().provider,
        ids::channel_id(ctx.channel_id()),
        visible.as_ref(),
        guild,
        crate::services::chat::messenger::post_url,
    )
    .await;
    reply(ctx, &text, details, vec![]).await?;
    Ok(())
}

#[cfg(test)]
mod recovery_command_tests;
