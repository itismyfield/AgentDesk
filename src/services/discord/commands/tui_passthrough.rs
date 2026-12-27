use crate::domain::provider::{SettingMethod::*, TuiSetting::*};
use crate::services::discord::text_reply;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{SettingError, surface_policy::uses_relay};

#[cfg(unix)]
mod compact;
pub(super) mod hosted_settings;

use super::super::{Context, Error, SharedData, check_auth};
use super::channel_settings::{SettingOutcome::*, SettingResult, Target};
use super::config::feature_target;
use super::effort_capability::DEFAULT_EFFORT;

const COMPACT: &str = "/compact";

pub(super) async fn effort_save_notice(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel_id: poise::serenity_prelude::ChannelId,
    provider: &ProviderKind,
    level: &str,
) -> String {
    save_effort(shared, token, channel_id, provider, level, false)
        .await
        .1
}

impl Target<'_> {
    pub(in crate::services::discord) async fn set_effort(self, value: &str) -> SettingResult {
        let provider = &self.shared.provider;
        save_effort(self.shared, self.token, self.channel, provider, value, true).await
    }
}

async fn save_effort(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel_id: poise::serenity_prelude::ChannelId,
    provider: &ProviderKind,
    level: &str,
    remote: bool,
) -> SettingResult {
    if super::super::e2e_control::is_e2e_channel(channel_id) {
        return (
            Refused,
            "E2E 채널의 effort는 채널 설정 파일에서 지정합니다.".into(),
        );
    }
    let method = match provider.session_feature(|f| f.effort) {
        Ok(_) if uses_relay(provider, channel_id.get()) => AcpOption,
        Ok(method) => method,
        Err(reason) => return (Refused, reason.into()),
    };
    let command = match method {
        AcpOption => None,
        #[cfg(unix)]
        Hosted(RelaunchTui) => None,
        Hosted(_) => Some(hosted_settings::Command::begin(shared, channel_id).await),
    };
    let level = if remote && level.trim() == "default" {
        DEFAULT_EFFORT
    } else {
        level
    };
    let validated = super::config::validate_effort_entry(shared, provider, channel_id, level);
    let level = match validated.await {
        Ok(level) => level,
        Err(reason) => return (Refused, format!("effort를 바꾸지 않았습니다: {reason}")),
    };
    #[cfg(unix)]
    if method == Hosted(RelaunchTui) {
        let restart = super::effort_restart::hosted_notice;
        return restart(shared, token, channel_id, provider, level, remote).await;
    }
    if let Some(command) = command
        && !matches!(level, DEFAULT_EFFORT | "ultra")
    {
        return match save_dormant_effort(shared, token, channel_id, level).await {
            Some(result) => effort_saved(result, level, "다음 글부터 적용됩니다."),
            None => match command.effort(token, level).await {
                Ok(note) => (
                    Applied,
                    format!("effort 설정을 적용했습니다: `{level}`.{note}"),
                ),
                Err(error) => {
                    let (outcome, told) = match error {
                        SettingError::NotSent(_) => (Refused, "effort를 바꾸지 않았습니다"),
                        SettingError::Unconfirmed(_) => (Failed, "effort 적용 미확인"),
                    };
                    let why = hosted_settings::with_next_step(error);
                    (outcome, format!("{told}: {why}"))
                }
            },
        };
    }
    let applies = match method {
        AcpOption => "다음 턴부터 적용됩니다.",
        Hosted(_) if level == DEFAULT_EFFORT => "다음 세션부터 적용됩니다.",
        Hosted(_) => "다음 Claude TUI 기동부터 적용합니다.",
    };
    let result =
        super::config::update_channel_effort(shared, token, channel_id, provider, level).await;
    effort_saved(result, level, applies)
}

pub(super) fn effort_saved(
    result: std::io::Result<bool>,
    level: &str,
    applies: &str,
) -> SettingResult {
    match result {
        Ok(true) => (
            Deferred,
            format!("effort 설정을 저장했습니다: `{level}`. {applies}"),
        ),
        Ok(false) => (
            Unchanged,
            format!("effort 설정이 이미 `{level}`입니다. 바꾼 설정이 없습니다."),
        ),
        Err(error) => (
            Failed,
            format!("effort 설정을 저장하지 못했습니다: {error}"),
        ),
    }
}

async fn save_dormant_effort(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel: poise::serenity_prelude::ChannelId,
    level: &str,
) -> Option<std::io::Result<bool>> {
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    if !hosted_settings::dormant(shared, channel).await
        && !hosted_settings::started_ultra(shared, channel).await
    {
        return None;
    }
    let save = super::config::update_channel_effort;
    Some(save(shared, token, channel, &ProviderKind::Claude, level).await)
}

fn next_launch_notice(provider: &ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Codex => "다음 Codex TUI 기동부터 적용합니다.",
        _ => "다음 새 턴 시작 때 같은 세션으로 TUI를 재기동해 적용합니다(맥락 유지).",
    }
}

#[cfg(unix)]
pub(super) fn restart_notice(
    saved: &str,
    provider: &ProviderKind,
    restart: super::effort_restart::Restart,
) -> String {
    use super::effort_restart::Restart;
    match restart {
        Restart::Restarted {
            continues: true,
            told: true,
        } => format!("{saved} 같은 세션으로 TUI를 지금 다시 시작합니다(맥락 유지)."),
        Restart::Restarted {
            continues: true,
            told: false,
        } => format!(
            "{saved} 같은 세션으로 TUI를 지금 다시 시작합니다(맥락 유지). 진행 중이던 작업은 중단했고, 재기동 뒤 자동으로 이어갑니다."
        ),
        Restart::Restarted {
            continues: false, ..
        } => format!(
            "{saved} 실행 중이던 TUI를 종료했고, 다음 입력부터 같은 세션에서 이 값으로 이어집니다(맥락 유지)."
        ),
        Restart::Admitting => format!(
            "{saved} 기존 TUI를 종료했습니다. 자동 이어하기 접수를 확인한 뒤 같은 세션으로 다시 시작합니다."
        ),
        Restart::Kept(reason) => format!(
            "{saved} 지금은 재기동하지 않았습니다: {reason}. {}",
            next_launch_notice(provider)
        ),
        Restart::Unfinished(reason) => format!(
            "{saved} TUI는 종료했지만 중단한 작업의 자동 이어하기를 접수하지 못했습니다: {reason}. 대기 중인 입력은 보존되며, 다음 입력부터 같은 세션에서 이어집니다."
        ),
    }
}

#[cfg(any(unix, test))]
fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
    let name = COMPACT;
    let provider = provider.display_name();
    format!(
        "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
    )
}

fn live_session_required_notice(provider: &ProviderKind) -> String {
    let provider = provider.display_name();
    let name = COMPACT;
    format!(
        "{name} needs a live {provider} session for this channel. Start or resume the {provider} session first."
    )
}

fn provider_preflight_notice(provider: &ProviderKind) -> Option<String> {
    provider
        .session_feature(|f| f.compact)
        .err()
        .map(str::to_owned)
}

#[doc = "/compact — Compact the conversation in the current provider session."]
#[poise::command(slash_command, rename = "compact")]
pub(in crate::services::discord) async fn cmd_compact(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, COMPACT);

    let (effective_provider, channel_name) = feature_target(ctx).await;
    if let Some(notice) = provider_preflight_notice(&effective_provider) {
        text_reply::say(ctx, notice).await?;
        return Ok(());
    }

    #[cfg(unix)]
    if uses_relay(&effective_provider, ctx.channel_id().get()) {
        ctx.defer_ephemeral().await?;
        text_reply::say(ctx, compact::relay_notice(ctx).await).await?;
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
        ctx.channel_id(),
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
        let (shared, channel) = (&ctx.data().shared, ctx.channel_id());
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
    let user_name = &ctx.author().name;
    if !check_auth(
        ctx.author().id,
        user_name,
        &ctx.data().shared,
        &ctx.data().token,
    )
    .await
    {
        return Ok(());
    }
    log_command_received!(
        ctx.channel_id().get(),
        user_name,
        format!("/effort {}", level.escape_debug())
    );
    ctx.defer().await?;
    let (provider, _) = feature_target(ctx).await;
    let (shared, token) = (&ctx.data().shared, &ctx.data().token);
    let notice = effort_save_notice(shared, token, ctx.channel_id(), &provider, &level).await;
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
        use crate::services::discord::{
            make_shared_data_for_tests,
            router::{self, HeadlessTurnReservation},
        };
        use poise::serenity_prelude::{ChannelId, UserId};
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
    use crate::services::discord::host_defer_gate::tests::{Case, ScriptedTmux, postgres};
    use crate::services::discord::host_teardown_fixture_test_host::shared_on;
    use crate::services::discord::host_teardown_gate::test_support::channel_key;

    #[tokio::test]
    async fn passthrough_is_refused_before_probing_a_kept_session_pg() {
        use poise::serenity_prelude::ChannelId;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts = crate::config::session_hosts::force_for_test(Some(&local), &[]);
        let scratch = tempfile::tempdir().unwrap();
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &scratch.path().join("missing.yaml"),
        );
        let tmux = ScriptedTmux::install();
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
            tmux.take_calls();
            let notice = compact::notice(&shared, &provider, ChannelId::new(channel), &name).await;
            let probes = tmux.take_calls();
            assert!(
                notice.starts_with("/compact를 전달하지 않았어요"),
                "{case:?}: {notice}"
            );
            assert!(probes.is_empty(), "{case:?}: no tmux probe");
        }
        let remote_channel = 1_479_671_302_839_000_000;
        let _remote = crate::config::session_hosts::force_for_test(
            Some(&local),
            &[(remote_channel, "remote-node")],
        );
        tmux.take_calls();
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
        assert!(tmux.take_calls().is_empty());
        db.drop().await;
    }
}

#[cfg(test)]
mod hosted_settings_tests;
