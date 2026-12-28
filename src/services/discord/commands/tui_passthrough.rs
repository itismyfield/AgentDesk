use crate::domain::provider::ProviderKind;
use crate::services::discord::text_reply;
use crate::services::discord::{SharedData, id_bridge};
#[cfg(unix)]
use crate::services::session_host::surface_policy::uses_relay;

#[cfg(unix)]
pub mod compact;
mod effort;
pub mod hosted_settings;
pub use notices::{COMPACT, live_session_required_notice, prompt_ready_timeout_notice};
mod notices {
    use crate::domain::provider::ProviderKind;
    pub const COMPACT: &str = "/compact";
    pub fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
        let name = COMPACT;
        let provider = provider.display_name();
        format!(
            "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
        )
    }

    pub fn live_session_required_notice(provider: &ProviderKind) -> String {
        let provider = provider.display_name();
        let name = COMPACT;
        format!(
            "{name} needs a live {provider} session for this channel. Start or resume the {provider} session first."
        )
    }
}
pub(super) use effort::effort_save_notice;

use super::super::{Context, Error};
use super::config::feature_target;
use super::effort_capability::DEFAULT_EFFORT;

fn provider_preflight_notice(provider: &ProviderKind) -> Option<String> {
    provider
        .session_feature(|f| f.compact)
        .err()
        .map(str::to_owned)
}

#[doc = "/compact — Compact the conversation in the current provider session."]
#[poise::command(slash_command, rename = "compact")]
pub(in crate::services::discord) async fn cmd_compact(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, COMPACT);

    let (effective_provider, channel_name) = feature_target(ctx).await;
    if let Some(notice) = provider_preflight_notice(&effective_provider) {
        text_reply::say(ctx, notice).await?;
        return Ok(());
    }

    #[cfg(unix)]
    if uses_relay(&effective_provider, ctx.channel_id().get()) {
        ctx.defer_ephemeral().await?;
        let data = ctx.data();
        use crate::services::discord::router::{
            HeadlessTurnReservation, message_handler::start_reserved_headless_turn_with_owner,
        };
        let io = ctx.serenity_context().into();
        let channel = id_bridge::channel_id(ctx.channel_id());
        let result = async {
            let reservation = HeadlessTurnReservation::agy_compact(&data.shared, channel).await?;
            start_reserved_headless_turn_with_owner(
                &io,
                channel,
                "/compact",
                &ctx.author().name,
                id_bridge::user_id(ctx.author().id),
                &data.shared,
                &data.token,
                None,
                None,
                None,
                None,
                reservation,
            )
            .await
        }
        .await;
        text_reply::say(ctx, compact::relay_notice(result)).await?;
        return Ok(());
    }
    let Some(channel_name) = channel_name else {
        text_reply::say(ctx, live_session_required_notice(&effective_provider)).await?;
        return Ok(());
    };
    ctx.defer().await?;
    let logical_name = effective_provider.build_tmux_session_name(&channel_name);
    #[cfg(unix)]
    let notice = compact::notice(
        &ctx.data().shared,
        &effective_provider,
        id_bridge::channel_id(ctx.channel_id()),
        &logical_name,
    )
    .await;
    #[cfg(not(unix))]
    let notice = {
        let _ = logical_name;
        live_session_required_notice(&effective_provider)
    };
    text_reply::say(ctx, notice).await?;

    Ok(())
}

async fn autocomplete_effort(
    ctx: Context<'_>,
    partial: &str,
) -> poise::serenity_prelude::CreateAutocompleteResponse {
    if !super::autocomplete::authorized(ctx).await {
        return poise::serenity_prelude::CreateAutocompleteResponse::new();
    }
    super::autocomplete::complete(ctx, partial, async {
        let (provider, _) = feature_target(ctx).await;
        let (shared, channel) = (&ctx.data().shared, id_bridge::channel_id(ctx.channel_id()));
        let levels = super::config::effort_entry_choices(shared, &provider, channel, partial);
        let levels = levels.await.into_iter();
        levels.map(|level| (level.clone(), level)).collect()
    })
    .await
    .add_string_choice(DEFAULT_EFFORT, DEFAULT_EFFORT)
}

#[doc = "이 채널의 추론 강도(effort)를 저장하거나 기본값으로 되돌립니다"]
#[poise::command(slash_command, rename = "effort")]
pub(in crate::services::discord) async fn cmd_effort(
    ctx: Context<'_>,
    #[description = "채널의 effort 단계 또는 기본값(채널 설정 해제)"]
    #[autocomplete = "autocomplete_effort"]
    level: String,
) -> Result<(), Error> {
    authorize_command!(ctx, format!("/effort {}", level.escape_debug()));
    ctx.defer().await?;
    let (provider, _) = feature_target(ctx).await;
    let (shared, token) = (&ctx.data().shared, &ctx.data().token);
    let notice = effort_save_notice(
        shared,
        token,
        id_bridge::channel_id(ctx.channel_id()),
        &provider,
        &level,
    )
    .await;
    text_reply::say(ctx, notice).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn compact_preflight_allows_codex_and_claude() {
        assert_eq!(provider_preflight_notice(&ProviderKind::Codex), None);
        assert_eq!(provider_preflight_notice(&ProviderKind::Claude), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_compact_reaches_recorded_turn_admission() {
        use crate::domain::ids::{ChannelId, UserId};
        use crate::services::discord::{
            make_shared_data_for_tests,
            router::{self, HeadlessTurnReservation},
        };
        assert_eq!(provider_preflight_notice(&ProviderKind::Antigravity), None);
        let shared = make_shared_data_for_tests();
        let channel = ChannelId::new(1090701);
        let owner = UserId::new(7);
        let compact = HeadlessTurnReservation::agy_compact(&shared, channel)
            .await
            .unwrap();
        let ordinary = router::reserve_headless_turn();
        let (guard, _token) =
            router::claim_reserved_headless_turn(&shared, channel, owner, &ordinary, None)
                .await
                .unwrap();
        drop(guard);
        assert!(
            HeadlessTurnReservation::agy_compact(&shared, channel)
                .await
                .is_err()
        );
        assert!(
            router::claim_reserved_headless_turn(&shared, channel, owner, &compact, None)
                .await
                .is_err()
        );
    }

    #[test]
    fn compact_readiness_timeout_explains_how_to_retry() {
        let notice = prompt_ready_timeout_notice(&ProviderKind::Claude);
        assert!(
            notice.contains("/compact 명령을 전달하지 않았습니다."),
            "{notice}"
        );
        assert!(notice.contains("자동 재시도하지 않으니"), "{notice}");
        assert!(
            notice.contains("현재 작업이 끝난 뒤 /compact 명령을 다시 실행해 주세요."),
            "{notice}"
        );
    }

    #[test]
    fn local_only_whitelist_matches_passthrough_command_set() {
        use crate::services::tui_prompt_control::{
            LOCAL_ONLY_SLASH_COMMANDS, OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS,
            is_local_only_slash_command_kind,
        };
        let variant_names = BTreeSet::from([COMPACT, "/cost", "/context"]);
        let whitelist: BTreeSet<&str> = LOCAL_ONLY_SLASH_COMMANDS.iter().copied().collect();
        assert_eq!(
            variant_names, whitelist,
            "LOCAL_ONLY_SLASH_COMMANDS must equal the local-completing command set; \
             a new pass-through needs an explicit local-vs-model-turn lifecycle decision",
        );
        for name in &whitelist {
            assert!(is_local_only_slash_command_kind(name));
        }
        assert!(!is_local_only_slash_command_kind("/loop"));
        for name in ["/effort", "/fast", "/model"] {
            assert!(is_local_only_slash_command_kind(name));
            assert!(OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS.contains(&name));
            assert!(!LOCAL_ONLY_SLASH_COMMANDS.contains(&name));
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod host_guard_tests {
    use super::*;
    use crate::services::discord::host_defer_gate::tests::{Case, postgres};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::channel_key;

    #[tokio::test]
    async fn passthrough_is_refused_before_probing_a_kept_session_pg() {
        use crate::domain::ids::ChannelId;
        let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts = crate::config::session_hosts::force_for_test(Some(&local), &[]);
        let scratch = tempfile::tempdir().unwrap();
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &scratch.path().join("missing.yaml"),
        );
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let provider = ProviderKind::Claude;
        for (n, case) in Case::ALL.into_iter().enumerate() {
            let channel = 1_479_671_302_756_000_000 + n as u64;
            let name = provider.build_tmux_session_name(&format!("p4c2-passthrough-{n}"));
            case.seed(&pool, &channel_key(&shared, &name), &name, channel)
                .await;
            sqlx::query("UPDATE sessions SET instance_id = $1 WHERE channel_id = $2")
                .bind(&local)
                .bind(channel.to_string())
                .execute(&pool)
                .await
                .unwrap();
            let notice = compact::notice(&shared, &provider, ChannelId::new(channel), &name).await;
            assert!(
                notice.starts_with("/compact를 전달하지 않았어요"),
                "{case:?}: {notice}"
            );
        }
        let remote_channel = 1_479_671_302_839_000_000;
        let _remote = crate::config::session_hosts::force_for_test(
            Some(&local),
            &[(remote_channel, "remote-node")],
        );
        let notice = compact::notice(
            &shared,
            &provider,
            ChannelId::new(remote_channel),
            "foreign-pane",
        )
        .await;
        assert!(
            notice.starts_with("/compact를 전달하지 않았어요"),
            "{notice}"
        );
        assert!(notice.contains("노드 `remote-node` 소유"), "{notice}");
        db.drop().await;
    }
}

#[cfg(test)]
#[path = "tui_passthrough/hosted_settings_tests.rs"]
mod hosted_settings_tests;
