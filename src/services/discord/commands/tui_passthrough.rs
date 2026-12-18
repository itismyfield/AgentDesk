use crate::services::provider::ProviderKind;

#[cfg(unix)]
mod compact;
pub(super) mod herdr_settings;

use super::super::{Context, Error, SharedData, check_auth};
#[cfg(unix)]
use super::config::provider_settings::ProviderSettingsExt;
use super::config::{effective_provider_for_channel, fallback_channel_name_for_feature_toggle};

#[derive(Debug, Clone, Copy)]
enum ClaudeSlashPassthrough {
    Compact,
}

impl ClaudeSlashPassthrough {
    const fn slash_name(self) -> &'static str {
        match self {
            Self::Compact => "/compact",
        }
    }

    fn prompt(self) -> String {
        match self {
            Self::Compact => "/compact".to_string(),
        }
    }
}

/// #3305 SSOT: the slash commands AgentDesk passes through to the Claude TUI that
/// complete LOCALLY (they render in the TUI but never start a model turn). Their
/// transcript `<command-*>` echo otherwise tricks the idle relay into minting a
/// synthetic external turn (⏳ anchor + inflight) that never finalizes — stranding
/// the hourglass and FOREIGN-ABORTing the next injection (#3302 marker pollution).
///
/// The relay (`tui_prompt_relay`) consults this list to skip lifecycle (NOT the
/// guidance note) for exactly these kinds, an ALLOW-list so any unknown / future
/// command keeps full lifecycle by default (fail-safe). ONLY add a command here if
/// it is genuinely local-completing: a pass-through that DOES start a model turn
/// (e.g. anything `/loop`-shaped) MUST stay off this list or its turn loses its
/// `⏳`→`✅` lifecycle. The `local_only_whitelist_matches_passthrough_command_set`
/// anti-drift test pins this against the [`ClaudeSlashPassthrough`] variant set.
/// `/cost` and `/context` stay listed: no longer passed through, they still
/// complete locally when typed in the TUI.
#[cfg(test)]
pub(in crate::services::discord) const LOCAL_ONLY_SLASH_COMMANDS: [&str; 3] =
    crate::services::tui_prompt_control::LOCAL_ONLY_SLASH_COMMANDS;

/// #3500: local-completing slash commands that are NOT AgentDesk pass-throughs.
/// These are Claude-NATIVE commands (e.g. `/model`) the idle relay only OBSERVES
/// echoed in the pane transcript — they change local state and start NO model
/// turn, so like [`LOCAL_ONLY_SLASH_COMMANDS`] they must SKIP the turn lifecycle.
/// Otherwise the post-#3178 "SlashCommandControl == full active turn" rule mints a
/// synthetic inflight that never finalizes (no model turn to complete it),
/// stranding the mailbox so the next real message queues — the #3500 bug. They are
/// intentionally absent from the [`ClaudeSlashPassthrough`] variant set (no
/// pass-through handler), so they live here rather than in `LOCAL_ONLY_SLASH_COMMANDS`
/// (which the `local_only_whitelist_matches_passthrough_command_set` anti-drift test
/// pins to that variant set).
#[cfg(test)]
pub(in crate::services::discord) const OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS: &[&str] =
    &crate::services::tui_prompt_control::OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS;

/// #3305/#3500: whether `kind` (a canonical `slash_command_control_kind`, e.g.
/// `/compact`) is a local-completing command that SKIPS the turn lifecycle — either
/// an AgentDesk pass-through ([`LOCAL_ONLY_SLASH_COMMANDS`]) or a Claude-native
/// observation-only command ([`OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS`]).
#[cfg(test)]
pub(in crate::services::discord) fn is_local_only_slash_command_kind(kind: &str) -> bool {
    crate::services::tui_prompt_control::is_local_only_slash_command_kind(kind)
}

fn unsupported_notice(provider: &ProviderKind, command: ClaudeSlashPassthrough) -> String {
    format!(
        "{} is only available for live Claude or Codex TUI channels. Current provider: {}.",
        command.slash_name(),
        provider.display_name(),
    )
}

/// Checks the level against what the channel takes now, then applies it on a live Herdr pane and
/// records it, or saves it for a local TUI.
pub(super) async fn effort_save_notice(
    shared: &std::sync::Arc<SharedData>,
    token: &str,
    channel_id: poise::serenity_prelude::ChannelId,
    provider: &ProviderKind,
    level: &str,
) -> String {
    if super::super::e2e_control::is_e2e_channel(channel_id) {
        return "E2E 채널의 effort는 채널 설정 파일에서 지정합니다.".into();
    }
    let validated = super::config::validate_effort_entry(shared, provider, channel_id, level);
    let level = match validated.await {
        Ok(level) => level,
        Err(reason) => return format!("effort를 바꾸지 않았습니다: {reason}"),
    };
    // A Herdr Codex pane restarts on its own thread; a Herdr Claude pane takes the level in place.
    let herdr = super::config::herdr_now(shared, provider, channel_id).await;
    // The host is read again here, so a Codex thread that turned Herdr since the check is refused.
    let thread_codex = super::config::herdr_codex_thread_refusal(provider, channel_id, herdr);
    if let Some(reason) = thread_codex {
        return format!("effort를 바꾸지 않았습니다: {reason}");
    }
    #[cfg(unix)]
    if super::config::herdr_codex(provider, channel_id, herdr) {
        let restart = super::effort_restart::herdr_notice;
        return restart(shared, token, channel_id, provider, level).await;
    }
    if herdr && matches!(provider, ProviderKind::Claude) && level == "ultra" {
        return match super::config::update_channel_effort(
            shared, token, channel_id, provider, level,
        )
        .await
        {
            Ok(true) => {
                "effort를 `ultra`로 저장했습니다. 다음 Claude TUI 기동부터 적용합니다.".into()
            }
            Ok(false) => "effort는 이미 `ultra`로 저장돼 있습니다. 바꾼 설정이 없습니다.".into(),
            Err(error) => format!("effort 설정을 저장하지 못했습니다: {error}"),
        };
    }
    if herdr {
        return match herdr_settings::effort(shared, token, channel_id, level).await {
            // Claude Code keeps `max` for the running session only, unlike the other levels.
            Ok(()) if level == "max" => "effort를 `max`로 적용했습니다. max는 이 Claude 세션에만 유지되어 pane을 새로 띄우면 Claude 기본값으로 돌아갑니다.".into(),
            Ok(()) => format!("effort를 `{level}`로 적용했습니다."),
            Err(error) => format!("effort 적용 미확인: {error}"),
        };
    }
    match super::config::update_channel_effort(shared, token, channel_id, provider, level).await {
        Ok(true) => saved_effort_notice(shared, provider, channel_id, level).await,
        Ok(false) => format!("effort는 이미 `{level}`로 저장돼 있습니다. 바꾼 설정이 없습니다."),
        Err(error) => format!("effort 설정을 저장하지 못했습니다: {error}"),
    }
}

/// What the saved level does next where no immediate restart runs.
fn next_launch_notice(provider: &ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Codex => "다음 Codex TUI 기동부터 적용합니다.",
        _ => "다음 새 턴 시작 때 같은 세션으로 TUI를 재기동해 적용합니다(맥락 유지).",
    }
}

/// Restarts the channel's TUI on its own session for the level just saved, and says what that
/// did to the turn it was running.
#[cfg(unix)]
async fn saved_effort_notice(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: poise::serenity_prelude::ChannelId,
    level: &str,
) -> String {
    let saved = format!("effort를 `{level}`로 저장했습니다.");
    let restart = super::effort_restart::restart(shared, provider, channel_id).await;
    restart_notice(&saved, provider, restart)
}

/// What a restart after the saved level did, said after `saved`.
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
        Restart::Admitting { .. } => format!(
            "{saved} 기존 TUI를 종료했습니다. 자동 이어하기 접수를 확인한 뒤 같은 세션으로 다시 시작합니다."
        ),
        Restart::NotRunning => format!("{saved} 실행 중인 TUI가 없어 다음 기동부터 적용합니다."),
        Restart::Kept(reason) => format!(
            "{saved} 지금은 재기동하지 않았습니다: {reason}. {}",
            next_launch_notice(provider)
        ),
        Restart::Unfinished(reason) => format!(
            "{saved} TUI는 종료했지만 중단한 작업의 자동 이어하기를 접수하지 못했습니다: {reason}. 대기 중인 입력은 보존되며, 다음 입력부터 같은 세션에서 이어집니다."
        ),
    }
}

#[cfg(not(unix))]
async fn saved_effort_notice(
    _: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    _: poise::serenity_prelude::ChannelId,
    level: &str,
) -> String {
    format!(
        "effort를 `{level}`로 저장했습니다. {}",
        next_launch_notice(provider)
    )
}

/// A refusal for the legacy adapter, before it probes tmux by name.
#[cfg(unix)]
async fn passthrough_block(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
    tmux_name: &str,
    command: ClaudeSlashPassthrough,
) -> Option<String> {
    if let Err(error) = shared
        .check_settings_owner(
            provider,
            poise::serenity_prelude::ChannelId::new(channel_id),
        )
        .await
    {
        return Some(error.to_string());
    }
    let refusal = super::super::admin_host_guard::channel_refusal;
    if let Some(reason) = refusal(shared, provider, channel_id, tmux_name).await {
        return Some(reason);
    }
    if crate::services::session_backend::process_session_pid(tmux_name).is_some() {
        return Some(format!(
            "현재 실행은 {} TUI pane이 아닙니다",
            provider.display_name()
        ));
    }
    let live = crate::services::tmux_diagnostics::tmux_session_has_live_pane(tmux_name);
    (!live).then(|| live_session_required_notice(provider, command))
}

#[cfg(any(unix, test))]
fn prompt_ready_timeout_notice(provider: &ProviderKind, command: ClaudeSlashPassthrough) -> String {
    let name = command.slash_name();
    let provider = provider.display_name();
    format!(
        "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
    )
}

fn live_session_required_notice(
    provider: &ProviderKind,
    command: ClaudeSlashPassthrough,
) -> String {
    let provider = provider.display_name();
    let name = command.slash_name();
    format!(
        "{name} needs a live {provider} session for this channel. Start or resume the {provider} session first."
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactAdapter {
    Claude,
    Codex,
}

impl CompactAdapter {
    fn for_provider(provider: &ProviderKind) -> Option<Self> {
        use crate::domain::provider::ProviderCompactionAdapter::*;
        match provider.compaction_adapter()? {
            ClaudeEnvironment => Some(Self::Claude),
            CodexCli => Some(Self::Codex),
            StreamJsonDisabled(_) => None,
        }
    }
}

fn provider_preflight_notice(
    provider: &ProviderKind,
    command: ClaudeSlashPassthrough,
) -> Option<String> {
    CompactAdapter::for_provider(provider)
        .is_none()
        .then(|| unsupported_notice(provider, command))
}

async fn resolve_effective_provider_and_tmux_name(
    ctx: Context<'_>,
) -> (ProviderKind, Option<String>) {
    let channel_id = ctx.channel_id();
    let channel_name_hint = fallback_channel_name_for_feature_toggle(ctx, channel_id).await;
    let effective_provider = effective_provider_for_channel(
        &ctx.data().shared,
        channel_id,
        &ctx.data().provider,
        channel_name_hint.as_deref(),
    )
    .await;
    let session_channel_name = {
        let data = ctx.data().shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let tmux_name = session_channel_name
        .as_deref()
        .or(channel_name_hint.as_deref())
        .map(|channel_name| effective_provider.build_tmux_session_name(channel_name));
    (effective_provider, tmux_name)
}

async fn run_passthrough(ctx: Context<'_>, command: ClaudeSlashPassthrough) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, command.prompt());

    let (effective_provider, logical_name) = resolve_effective_provider_and_tmux_name(ctx).await;
    if let Some(notice) = provider_preflight_notice(&effective_provider, command) {
        ctx.say(notice).await?;
        return Ok(());
    }

    let Some(logical_name) = logical_name else {
        ctx.say(live_session_required_notice(&effective_provider, command))
            .await?;
        return Ok(());
    };
    ctx.defer().await?;
    #[cfg(unix)]
    let notice = compact::notice(
        &ctx.data().shared,
        &effective_provider,
        ctx.channel_id(),
        &logical_name,
        command,
    )
    .await;
    #[cfg(not(unix))]
    let notice = {
        let _ = logical_name;
        live_session_required_notice(&effective_provider, command)
    };
    ctx.say(notice).await?;

    Ok(())
}

/// The levels this channel's provider and model take that start with what was typed.
async fn autocomplete_effort(
    ctx: Context<'_>,
    partial: &str,
) -> poise::serenity_prelude::CreateAutocompleteResponse {
    if !super::autocomplete::authorized(ctx).await {
        return poise::serenity_prelude::CreateAutocompleteResponse::new();
    }
    super::autocomplete::complete(ctx, partial, async {
        let (provider, _) = resolve_effective_provider_and_tmux_name(ctx).await;
        let (shared, channel) = (&ctx.data().shared, ctx.channel_id());
        let levels = super::config::effort_entry_choices(shared, &provider, channel, partial);
        let levels = levels.await.into_iter();
        levels.map(|level| (level.clone(), level)).collect()
    })
    .await
}

/// /effort <level> — apply live Herdr effort or save it for a local TUI launch.
#[poise::command(slash_command, rename = "effort")]
pub(in crate::services::discord) async fn cmd_effort(
    ctx: Context<'_>,
    #[description = "Level this channel's model supports (ultra where available)"]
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
    let (provider, _) = resolve_effective_provider_and_tmux_name(ctx).await;
    let (shared, token) = (&ctx.data().shared, &ctx.data().token);
    ctx.defer().await?;
    let notice = effort_save_notice(shared, token, ctx.channel_id(), &provider, &level).await;
    ctx.say(notice).await?;
    Ok(())
}

#[doc = "/compact — pass through the native /compact command to the live TUI."]
#[poise::command(slash_command, rename = "compact")]
pub(in crate::services::discord) async fn cmd_compact(ctx: Context<'_>) -> Result<(), Error> {
    run_passthrough(ctx, ClaudeSlashPassthrough::Compact).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn compact_preflight_allows_codex_and_claude_but_not_antigravity() {
        let command = ClaudeSlashPassthrough::Compact;
        assert_eq!(
            provider_preflight_notice(&ProviderKind::Codex, command),
            None
        );
        assert_eq!(
            provider_preflight_notice(&ProviderKind::Claude, command),
            None
        );
        let provider = ProviderKind::Antigravity;
        assert_eq!(
            provider_preflight_notice(&provider, command),
            Some(unsupported_notice(&provider, command))
        );
    }

    #[test]
    fn compact_readiness_timeout_explains_how_to_retry() {
        let notice =
            prompt_ready_timeout_notice(&ProviderKind::Claude, ClaudeSlashPassthrough::Compact);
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

    /// Every `ClaudeSlashPassthrough` variant in this file is a LOCAL-completing
    /// command (none of them start a model turn), so the relay's lifecycle-skip
    /// allow-list MUST equal the variant set exactly. This anti-drift guard fails
    /// the build whenever a new pass-through is added without a deliberate decision
    /// about its lifecycle: add it to `LOCAL_ONLY_SLASH_COMMANDS` only if it is
    /// genuinely local-completing, otherwise this test stays RED until the author
    /// confirms the lifecycle classification (see the const doc on `/loop`-shaped
    /// commands, #3305).
    #[test]
    fn local_only_whitelist_matches_passthrough_command_set() {
        // The full ClaudeSlashPassthrough surface.
        let variants = [ClaudeSlashPassthrough::Compact];
        let mut variant_names: BTreeSet<&str> =
            variants.iter().map(|cmd| cmd.slash_name()).collect();
        // Retired pass-throughs that still complete locally when typed in the TUI.
        variant_names.extend(["/cost", "/context"]);
        let whitelist: BTreeSet<&str> = LOCAL_ONLY_SLASH_COMMANDS.iter().copied().collect();
        assert_eq!(
            variant_names, whitelist,
            "LOCAL_ONLY_SLASH_COMMANDS must equal the ClaudeSlashPassthrough variant set; \
             a new pass-through needs an explicit local-vs-model-turn lifecycle decision",
        );
        // Sanity: the kind predicate agrees with the const for both members and
        // a non-member (e.g. /loop is a model-turn command and must be excluded).
        for name in &whitelist {
            assert!(is_local_only_slash_command_kind(name));
        }
        assert!(!is_local_only_slash_command_kind("/loop"));
        // Claude-native /model skips the turn lifecycle, so it cannot strand
        // a synthetic inflight turn. Native settings also complete locally on Herdr.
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

    #[test]
    fn compact_targets_only_the_verified_claude_pane_pg() {
        compact_targets_only_the_verified_pane_pg(ProviderKind::Claude);
    }

    #[test]
    fn compact_targets_only_the_verified_codex_pane_pg() {
        compact_targets_only_the_verified_pane_pg(ProviderKind::Codex);
    }

    fn compact_targets_only_the_verified_pane_pg(provider: ProviderKind) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
        };
        use crate::services::claude_tui::{
            input::compact::Outcome,
            input::submission::tests::{ScriptedTmux, view},
            readiness::tests::Rig,
        };
        use crate::services::discord::host_defer_gate::tests::map_channel;
        use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
        use crate::services::session_host::herdr_socket_rig_tests::{
            HerdrRig, KEY, NODE, PANE, SESSION,
        };
        use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use poise::serenity_prelude::ChannelId;
        use serde_json::json;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let _node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            std::ffi::OsStr::new(NODE),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &crate::config::runtime_root().unwrap().join("missing.yaml"),
        );
        let codex = provider == ProviderKind::Codex;
        let channel_base = if codex { 8_128_010 } else { 8_128_000 };
        let thread = ChannelId::new(channel_base + 1);
        let tmux_channel = ChannelId::new(channel_base + 2);
        let parent = ChannelId::new(channel_base + 3);
        let relation = Relation::Child {
            parent: parent.get(),
        };
        let rig = HerdrRig::start();
        let config = serde_json::from_value(json!({
            "server": {}, "cluster": {"instance_id": NODE},
            "agents": [{"id": "compact-parent", "name": "Compact Parent", "channels": {
                (provider.as_str()): {"id": parent.to_string(), "runtime": "tui"}
            }}],
            "session_hosts": {"herdr": {
                "endpoints": {(KEY): {"execution_node": NODE, "socket_path": rig.socket(),
                    "herdr_home": "/adk/herdr", "herdr_session": SESSION}},
                "channels": {(parent.to_string()): KEY}
            }}
        }))
        .unwrap();
        let _current_registry = rig.registry_on_this_thread();
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _relation = force_relation_for_test(thread.get(), relation);
        let _tmux_relation = force_relation_for_test(tmux_channel.get(), Relation::NotChild);
        let admission = || {
            crate::services::herdr_admission::force_for_test(
                crate::services::herdr_admission::Admission::new(
                    true,
                    Some(std::env::temp_dir().join("adk-i8128-no-stop")),
                ),
            )
        };
        let _admission = admission();
        let registry = rig.thread_installer(NODE, KEY, rig.socket(), SESSION);
        let install = move || {
            registry();
            std::mem::forget(crate::config::session_hosts::force_config_for_test(&config));
            std::mem::forget(force_relation_for_test(thread.get(), relation));
            std::mem::forget(force_relation_for_test(
                tmux_channel.get(),
                Relation::NotChild,
            ));
            std::mem::forget(admission());
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap();
        let codex_ready = "› \n\n  gpt-5.4 · Fast off · Context 100% left";
        let codex_staged = concat!(
            "› /compact        summarize conversation to prevent hitting the context limit",
            "\n\n› /compact\n\n  gpt-5.4 · Fast off · Context 100% left",
        );
        let ready = view("", false);
        let tmux = ScriptedTmux::new(&ready);
        tmux.set_dead(false);
        tmux.enable_pinned_input();
        runtime.block_on(await_within(async {
            let (db, pool) = postgres().await;
            let shared = shared_on(&pool).await;
            shared.settings.write().await.provider = provider.clone();
            let thread_name = crate::services::discord::synthetic_thread_channel_name("compact-parent", thread);
            map_channel(&shared, thread, &thread_name).await;
            let logical = provider.build_tmux_session_name(&thread_name);
            let native = uuid::Uuid::new_v4().to_string();
            {
                let mut core = shared.core.lock().await;
                let session = core.sessions.get_mut(&thread).unwrap();
                session.session_id = Some(native.clone());
                session.current_path = Some("/work".into());
            }
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let context = if codex {
                use crate::services::tui_prompt_dedupe::binding_context::{
                    BindingContext, PreparedIncarnation,
                };
                let context = PreparedIncarnation::create(BindingContext {
                    schema: 1,
                    provider: provider.as_str().into(),
                    created_at: chrono::Utc::now(),
                    execution_nonce: nonce.clone(),
                    tmux_session: logical.clone(),
                    channel_id: Some(thread.get()),
                    owner_runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
                    host: None,
                    expected_native_session_id: None,
                    launch_mode: "fresh".into(),
                    provider_root: None,
                    first_prompt_digest: None,
                    source_policy: None,
                    resume_start: None,
                }).unwrap();
                rig.provider_seen_without_children(&context.path);
                rig.foreground(&[crate::services::session_host::herdr_socket_rig_tests::PROVIDER]);
                context.path
            } else {
                let context = rig.context(&nonce);
                rig.run_provider(&context, false);
                context
            };
            rig.show_panes(&[PANE]);
            let owner = HostedOwner {
                provider: provider.as_str().into(), discord_token_hash: shared.token_hash.clone(),
                channel_id: thread.to_string(), logical_key: logical.clone(), owner_node: NODE.into(),
                runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
            };
            let mut expected = rig.expected(&nonce);
            expected.binding_provider = provider.as_str().into();
            let record = HostedExecution {
                schema: 1, state: HostedState::Bound, execution_nonce: nonce.clone(),
                expected: Some(expected),
                location: Some(HostedLocation {
                    host: "herdr".into(), execution_node: NODE.into(), endpoint_config_key: KEY.into(),
                    socket_addr: rig.socket().display().to_string(), named_session: SESSION.into(), pane_id: PANE.into(),
                }),
                source_ref: SourceRef {
                    runtime_root: owner.runtime_root.clone(), channel: thread.to_string(), provider: provider.as_str().into(),
                    logical_key: logical.clone(), execution_nonce: nonce, initial_source: None, baseline_event_seq: None,
                },
                owner,
            };
            let key = crate::services::discord::adk_session::build_namespaced_session_key(
                &shared.token_hash, &provider, &logical,
            );
            sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,claude_session_id,hosted_execution,instance_id,raw_provider_session_id) VALUES ($1,$2,'idle','discord_channel',$3,$4,'/work',$5,$6,$7,$8)")
                .bind(&key).bind(provider.as_str()).bind(&shared.token_hash).bind(thread.to_string())
                .bind((!codex).then_some(native.as_str())).bind(serde_json::to_value(&record).unwrap()).bind(NODE)
                .bind(codex.then_some(native.as_str()))
                .execute(&pool).await.unwrap();
            std::fs::write(
                crate::services::session_host::session_temp_path(&logical, "host_kind"),
                "herdr",
            ).unwrap();
            rig.answer("pane.get", json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/work","foreground_cwd":"/work"}}));
            let screen_reply = |screen: &str| {
                json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1",
                    "source":"recent_unwrapped",
                    "format":if codex { "ansi" } else { "text" },
                    "text":screen,"revision":1,"truncated":false}})
            };
            let set_screen = |screen: &str| rig.answer("pane.read", screen_reply(screen));
            set_screen(if codex { codex_ready } else { &ready });

            let mock = discord_mock::DiscordMockState::new();
            mock.add_thread(thread.get(), parent.get());
            mock.name_channel(parent.get(), "compact-parent");
            mock.park_first_placeholder.store(false, std::sync::atomic::Ordering::SeqCst);
            let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
            let ctx = discord_mock::serenity_context(proxy, gateway).await;
            let observed_parent = crate::services::discord::resolve_thread_parent(&ctx.http, thread).await;
            assert_eq!(observed_parent, Some((parent, Some("compact-parent".into()))));
            shared.http.cached_serenity_ctx.set(ctx).unwrap();

            // The idle relay uses the turn host's judgment when a Herdr thread has no watcher.
            crate::services::turn_host::for_turn(Some(&pool), &provider, thread.get(), Some(&key)).await;
            assert!(crate::services::session_host::thread_host::runs_herdr(thread.get()));

            let legacy = passthrough_block(&shared, &provider, thread.get(), &logical, ClaudeSlashPassthrough::Compact).await;
            assert!(legacy.is_some(), "the old path refuses this Herdr execution");
            assert!(rig.sends().is_empty());
            if codex {
                let command = ClaudeSlashPassthrough::Compact;
                let foreign = compact::notice(&shared, &provider, thread, "foreign-pane", command).await;
                assert!(foreign.starts_with("/compact를 전달하지 않았어요"), "{foreign}");
                assert!(compact::prepare(&shared, &provider, parent, &logical).await.is_err());
                assert!(rig.sends().is_empty());
                for screen in [
                    "\n› my unsent draft\ngpt-5.4 xhigh · /work",
                    "╭──────────╮\n│ ▌        │\n╰──────────╯\n  gpt-5.4 · Fast off · Context 100% left",
                    "› Ask Codex to do anything\n\n  ? for shortcuts                   100% context left  ",
                    "Approval required\n› 1. Yes\ngpt-5.4 xhigh · /work",
                ] {
                    set_screen(screen);
                    let refusal = compact::notice(&shared, &provider, thread, &logical, command).await;
                    assert!(!refusal.contains("전달했습니다"), "{refusal}");
                    assert!(rig.sends().is_empty());
                    assert!(tmux.sends().is_empty());
                }
                set_screen(codex_ready);
                rig.answer_after_send(
                    "pane.read",
                    screen_reply(codex_staged),
                );
                rig.answer_after_key("enter", "pane.read", screen_reply(codex_ready));
            }
            let notice = compact::notice(&shared, &provider, thread, &logical, ClaudeSlashPassthrough::Compact).await;
            assert!(notice.contains("전달했습니다"), "{notice}");
            let sends = rig.sends();
            assert_eq!(sends.len(), 2);
            assert!(sends.iter().all(|p| p["pane_id"] == PANE));
            assert_eq!(
                sends[0]["text"],
                if codex { "\x1b[200~/compact\x1b[201~" } else { "/compact" }
            );
            assert_eq!(sends[1]["keys"], json!(["enter"]));
            assert!(tmux.sends().is_empty());
            if !codex {
                assert_compact_relay(&shared, thread, &logical, &mock).await;
            }

            if codex {
                for staged in [
                    "› /compact\n\n  gpt-5.4 · Fast off · Context 100% left",
                    concat!(
                        "› /model          choose what model and reasoning effort to use",
                        "\n\n› /compact\n\n  gpt-5.4 · Fast off · Context 100% left",
                    ),
                    concat!(
                        "  /compact (disabled)  summarize conversation to prevent hitting the context limit",
                        " (disabled: not available in a side conversation)",
                        "\n\n› /compact\n\n  gpt-5.4 · Fast off · Context 100% left",
                    ),
                    "Approval required\n› 1. Yes\n\n  gpt-5.4 · Fast off · Context 100% left",
                ] {
                    set_screen(codex_ready);
                    rig.answer_after_send("pane.read", screen_reply(staged));
                    let before = rig.sends().len();
                    let approved = compact::prepare(&shared, &provider, thread, &logical).await.unwrap();
                    assert!(matches!(approved.send(&shared, thread).await, Outcome::Indeterminate(_)));
                    let sent = rig.sends();
                    assert_eq!(sent.len(), before + 1);
                    assert_eq!(sent[before]["text"], "\x1b[200~/compact\x1b[201~");
                }
                set_screen(codex_ready);
            }
            let sends = rig.sends();
            let approved = compact::prepare(&shared, &provider, thread, &logical).await.unwrap();
            rig.run_provider(&context, true);
            assert!(matches!(approved.send(&shared, thread).await, Outcome::Refused(_)));
            assert_eq!(rig.sends(), sends, "replacement receives no key");

            if codex {
                let name = "compact-codex-tmux";
                map_channel(&shared, tmux_channel, name).await;
                let tmux_logical = provider.build_tmux_session_name(name);
                let tmux_native = uuid::Uuid::new_v4().to_string();
                {
                    let mut core = shared.core.lock().await;
                    let session = core.sessions.get_mut(&tmux_channel).unwrap();
                    session.session_id = Some(tmux_native.clone());
                    session.current_path = Some("/work".into());
                }
                let tmux_key = crate::services::discord::adk_session::build_namespaced_session_key(
                    &shared.token_hash, &provider, &tmux_logical,
                );
                sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,raw_provider_session_id,instance_id) VALUES ($1,'codex','idle','discord_channel',$2,$3,'/work',$4,$5)")
                    .bind(&tmux_key).bind(&shared.token_hash).bind(tmux_channel.to_string())
                    .bind(&tmux_native).bind(NODE).execute(&pool).await.unwrap();
                let nonce_path = crate::services::session_host::session_temp_path(
                    &tmux_logical, "spawn_nonce",
                );
                let bind_pane = |owner: ChannelId| {
                    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
                    let prepared = PreparedIncarnation::prepare(
                        "codex", &tmux_logical, Some(owner.get()), Some(tmux_native.as_str()), true,
                    ).unwrap();
                    std::fs::write(&nonce_path, &prepared.context.execution_nonce).unwrap();
                };
                tmux.enable_guarded_input();
                let tmux_ready = concat!(
                    "\n› \x1b[2mAsk Codex to do anything\x1b[0m\n\n\n\n\n\n\n\n",
                    "  ? for shortcuts                   100% context left  ",
                );
                let tmux_staged = concat!(
                    "› /compact        summarize conversation to prevent hitting\n",
                    "                  the context limit",
                    "\n\n› /compact\n\n\n\n\n\n\n  100% context left  ",
                );
                let root = tmux.directory();
                std::fs::write(
                    root.join("staged"),
                    tmux_staged,
                ).unwrap();
                std::fs::write(
                    root.join("on_key"),
                    "if [ \"$1\" = paste ]; then d=$(dirname \"$0\"); cp \"$d/staged\" \"$d/screen\"; fi\n",
                ).unwrap();
                let command = ClaudeSlashPassthrough::Compact;
                tmux.show(tmux_ready);
                bind_pane(parent);
                let refusal = compact::notice(&shared, &provider, tmux_channel, &tmux_logical, command).await;
                assert!(refusal.starts_with("/compact를 전달하지 않았어요"), "{refusal}");
                assert!(tmux.sends().is_empty(), "another channel owns the same named pane");
                bind_pane(tmux_channel);
                tmux.show("› my unsent draft\n\n  gpt-5.4 · Fast off · Context 100% left");
                let refusal = compact::notice(&shared, &provider, tmux_channel, &tmux_logical, command).await;
                assert!(refusal.starts_with("/compact를 전달하지 않았어요"), "{refusal}");
                assert!(
                    tmux.sends().iter().all(|key| key == "load"),
                    "draft must receive neither paste nor Enter",
                );
                tmux.clear();
                tmux.show(tmux_ready);
                let notice = compact::notice(&shared, &provider, tmux_channel, &tmux_logical, command).await;
                assert!(notice.contains("전달했습니다"), "{notice}");
                assert_eq!(tmux.body(), "/compact");
                assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
                assert_eq!(rig.sends(), sends);
            } else {
                let source = Rig::new();
                source.assistant("previous turn finished");
                source.terminal();
                assert!(source.ready(), "the tmux fixture has a ready transcript");
                let notice = compact::notice(&shared, &provider, tmux_channel, &source.session, ClaudeSlashPassthrough::Compact).await;
                assert!(notice.contains("전달했습니다"), "{notice}");
                assert_eq!(tmux.body(), "/compact");
                assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
                assert_eq!(rig.sends(), sends);
            }

            server.abort();
            pool.close().await;
            db.drop().await;
        }, WAIT_CAP));
    }

    async fn assert_compact_relay(
        shared: &std::sync::Arc<SharedData>,
        channel: poise::serenity_prelude::ChannelId,
        logical: &str,
        mock: &crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::DiscordMockState,
    ) {
        use crate::services::discord::{inflight, tui_prompt_relay::relay_observed_prompt};
        use crate::services::tui_prompt_dedupe as dedupe;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        dedupe::register_tmux_channel(logical, channel.get());
        let mut observed = dedupe::subscribe_observed_prompts();

        let row = serde_json::json!({"type":"user", "uuid":uuid::Uuid::new_v4().to_string(),
            "message":{"role":"user", "content":"<local-command-stdout>Compacted (12.3k tokens)</local-command-stdout>"}});
        let (prompt, entry_id) =
            dedupe::extract_claude_transcript_user_prompt_with_entry_id(&row).unwrap();
        dedupe::hosted_source::observe_claude_record_at(
            logical,
            &prompt,
            (entry_id.as_deref(), None),
            chrono::Utc::now(),
            None,
        );
        let observation = await_within(observed.recv(), WAIT_CAP).await.unwrap();
        assert_eq!(observation.tmux_session_name, logical);
        relay_observed_prompt(shared, observation).await;

        let delivered = mock.delivered_texts();
        assert_eq!(delivered.len(), 1, "{delivered:?}");
        assert!(delivered[0].starts_with("-# 🧹 "), "{delivered:?}");
        assert!(!delivered[0].contains('⏳'), "{delivered:?}");
        assert!(!dedupe::external_input_relay_lease_present(
            "claude",
            logical,
            channel.get()
        ));
        assert!(!inflight::inflight_state_file_exists(
            &ProviderKind::Claude,
            channel.get()
        ));
    }

    // A passthrough to a kept session is refused before any tmux probe by its name; a
    // legacy row, or no row yet, probes the pane as in main.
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
            let channel = 1_479_671_302_387_063_000 + n as u64;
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
            let command = ClaudeSlashPassthrough::Compact;
            let notice =
                compact::notice(&shared, &provider, ChannelId::new(channel), &name, command).await;
            let probes = tmux.take_calls();
            if case.admitted() {
                assert!(
                    notice.contains(&live_session_required_notice(
                        &ProviderKind::Claude,
                        command
                    )),
                    "{case:?}: {notice}"
                );
                assert!(!probes.is_empty(), "{case:?}: main probes the pane");
            } else {
                assert!(
                    notice.starts_with("/compact를 전달하지 않았어요"),
                    "{case:?}: {notice}"
                );
                assert_eq!(probes, Vec::<String>::new(), "{case:?}: no tmux probe");
            }
        }
        let remote_channel = 1_479_671_302_387_063_999;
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
            ClaudeSlashPassthrough::Compact,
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
mod herdr_settings_tests;
