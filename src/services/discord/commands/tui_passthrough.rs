#[cfg(unix)]
use crate::domain::provider::ProviderCompactionAdapter;
use crate::domain::provider::{SettingMethod::*, TuiSetting::*};
use crate::services::discord::text_reply;
use crate::services::provider::ProviderKind;
use crate::services::session_host::SettingError;

#[cfg(unix)]
mod compact;
pub(super) mod herdr_settings;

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
        Ok(method) => method,
        Err(reason) => return (Refused, reason.into()),
    };
    let command = match method {
        AcpOption => None,
        #[cfg(unix)]
        Hosted(RelaunchTui) => None,
        Hosted(_) => Some(herdr_settings::Command::begin(shared, channel_id).await),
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
        let restart = super::effort_restart::herdr_notice;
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
                    let why = herdr_settings::with_next_step(error);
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
    if !herdr_settings::dormant(shared, channel).await
        && !herdr_settings::started_ultra(shared, channel).await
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
    if effective_provider.compaction_adapter() == Some(ProviderCompactionAdapter::AgyRecorded) {
        ctx.defer_ephemeral().await?;
        text_reply::say(ctx, compact::agy_notice(ctx).await).await?;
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

    #[test]
    fn compact_targets_only_the_verified_claude_pane_pg() {
        compact_targets_only_the_verified_pane_pg(ProviderKind::Claude, false);
    }

    #[test]
    fn compact_waits_for_the_claude_thread_binding_without_a_cached_id_pg() {
        compact_targets_only_the_verified_pane_pg(ProviderKind::Claude, true);
    }

    #[test]
    fn compact_targets_only_the_verified_codex_pane_pg() {
        compact_targets_only_the_verified_pane_pg(ProviderKind::Codex, false);
    }

    fn compact_targets_only_the_verified_pane_pg(provider: ProviderKind, pending: bool) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
        };
        use crate::services::claude_tui::input::compact::Outcome;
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
        let channel_base = if pending {
            8_128_020
        } else if codex {
            8_128_010
        } else {
            8_128_000
        };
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
                "endpoints": {(KEY): {"mode": "user_default", "execution_node": NODE, "socket_path": rig.socket(),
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
        let registry = rig.thread_installer(NODE, KEY, SESSION);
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
        let retired_transport = ScriptedTmux::install();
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
                if !pending {
                    session.restore_provider_session(Some(native.clone()));
                }
                session.current_path = Some("/work".into());
            }
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            use crate::services::tui_prompt_dedupe::binding_context::{
                BindingContext, PreparedIncarnation,
            };
            let root = crate::config::runtime_root().unwrap();
            let source = root.join("project").join(format!("{native}.jsonl"));
            let prepared = PreparedIncarnation::create(BindingContext {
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
                provider_root: pending.then_some(root),
                first_prompt_digest: None,
                source_policy: None,
                resume_start: None,
            }).unwrap();
            let context = prepared.path;
            if codex {
                rig.provider_seen_without_children(&context);
                rig.foreground(&[crate::services::session_host::herdr_socket_rig_tests::PROVIDER]);
                let source = crate::config::runtime_root().unwrap().join(format!("{native}.jsonl"));
                let ended = ["task_started", "task_complete"].map(|kind| {
                    crate::services::session_host::herdr_socket_rig_tests::codex_turn_event(
                        kind,
                        chrono::Utc::now(),
                    )
                });
                std::fs::write(&source, ended.concat()).unwrap();
                crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                    &logical,
                    crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
                        output_path: source.display().to_string(),
                        relay_output_path: None,
                        input_fifo_path: None,
                        session_id: Some(native.clone()),
                        last_offset: 0,
                        relay_last_offset: None,
                    },
                );
            } else {
                rig.run_provider(&context, false);
                std::fs::write(
                    crate::services::session_host::session_temp_path(&logical, "spawn_nonce"),
                    &nonce,
                ).unwrap();
                if pending {
                    use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
                    readiness::initialize();
                    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
                    readiness::note_hook("claude", &HookEventKind::SessionStart, &native,
                        &json!({"source":"startup","session_id":native,"transcript_path":source}),
                        Some(&prepared.context), Some(chrono::Utc::now()), false);
                } else {
                    crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
                }
            }
            rig.show_panes(&[PANE]);
            let owner = HostedOwner {
                provider: provider.as_str().into(), discord_token_hash: shared.token_hash.clone(),
                channel_id: thread.to_string(), logical_key: logical.clone(), owner_node: NODE.into(),
                runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
            };
            let mut expected = rig.expected(&nonce);
            expected.binding_provider = provider.as_str().into();
            let record = HostedExecution { ownership: Default::default(),
                launch: None, schema: 1, state: if pending { HostedState::Pending } else { HostedState::Bound }, execution_nonce: nonce.clone(),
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
            sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,claude_session_id,hosted_execution,instance_id) VALUES ($1,$2,'idle','discord_channel',$3,$4,'/work',$5,$6,$7)")
                .bind(&key).bind(provider.as_str()).bind(&shared.token_hash).bind(thread.to_string())
                .bind((!pending).then_some(&native)).bind(serde_json::to_value(&record).unwrap()).bind(NODE)
                .execute(&pool).await.unwrap();
            std::fs::write(
                crate::services::session_host::session_temp_path(&logical, "host_kind"),
                "herdr",
            ).unwrap();
            let set_title = |title: &str| rig.answer("pane.get", json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/work","foreground_cwd":"/work","terminal_title":title}}));
            set_title("work");

            let mock = discord_mock::DiscordMockState::new();
            mock.add_thread(thread.get(), parent.get());
            mock.name_channel(parent.get(), "compact-parent");
            let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
            let ctx = discord_mock::serenity_context(proxy, gateway).await;
            let observed_parent = crate::services::discord::resolve_thread_parent(&ctx.http, thread).await;
            assert_eq!(observed_parent, Some((parent, Some("compact-parent".into()))));
            shared.http.cached_serenity_ctx.set(ctx).unwrap();

            let admit_thread = || async {
                crate::services::turn_host::for_turn(Some(&pool), &provider, thread.get(), Some(&key)).await;
                assert!(crate::services::session_host::thread_host::current_execution_cached(thread.get()).endpoint().is_some());
            };
            if !pending {
                admit_thread().await;
            }

            assert!(rig.sends().is_empty());
            if codex {
                let foreign = compact::notice(&shared, &provider, thread, "foreign-pane").await;
                assert!(foreign.starts_with("/compact를 전달하지 않았어요"), "{foreign}");
                assert!(compact::prepare(&shared, &provider, parent, &logical).await.is_err());
                assert!(rig.sends().is_empty());
                set_title("[ ! ] Action Required | work");
                let refusal = compact::notice(&shared, &provider, thread, &logical).await;
                assert_ne!(refusal, "압축을 시작했어요.");
                assert!(rig.sends().is_empty());
                assert!(retired_transport.take_calls().is_empty());
                set_title("work");
            }
            if pending {
                use crate::db::dispatched_sessions::hosted_execution::{
                    HostedCasOutcome, HostedLookup, HostedLookupKey, bind_published_source_pg, load_hosted_execution_pg,
                };
                use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
                use std::os::unix::fs::MetadataExt;

                let terminal = json!({"type":"system","subtype":"turn_duration","sessionId":native});
                std::fs::write(&source, format!("{terminal}\n")).unwrap();
                let approved = compact::prepare(&shared, &provider, thread, &logical).await.unwrap();
                let checked = std::sync::Arc::new(tokio::sync::Notify::new());
                let signal = checked.clone();
                rig.on_reply(move |call| {
                    if matches!(call.request, HerdrRequest::SessionSnapshot { .. }) {
                        signal.notify_one();
                    }
                });
                let send = approved.send(&shared, thread);
                tokio::pin!(send);
                tokio::select! {
                    outcome = &mut send => panic!("before binding: {outcome:?}"),
                    () = checked.notified() => {}
                }
                assert!(rig.sends().is_empty());
                let lookup = load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&key)).await;
                let HostedLookup::Found(row) = lookup else { panic!() };
                let file = source.metadata().unwrap();
                let proof = (native.as_str(), source.as_path(), (file.dev(), file.ino()));
                let bound = bind_published_source_pg(
                    &pool, &row, &record.owner, &record.execution_nonce, Some(proof),
                ).await.unwrap();
                assert_eq!(bound, HostedCasOutcome::Written);
                assert_eq!(send.await, Outcome::Sent);
                admit_thread().await;
            } else {
                let notice = compact::notice(&shared, &provider, thread, &logical).await;
                assert_eq!(notice, "압축을 시작했어요.");
            }
            let sends = rig.sends();
            assert!(sends.iter().all(|p| p["pane_id"] == PANE));
            let (emptied, command) = sends.split_at(sends.len() - 2);
            if codex {
                assert!(emptied.is_empty());
                assert_eq!(command[0]["text"], "\x1b[200~/compact\x1b[201~");
            } else {
                assert_eq!(emptied.len(), 1);
                assert_eq!(emptied[0]["keys"], json!(["ctrl+s"]));
                assert_eq!(command[0]["text"], "/compact");
            }
            assert_eq!(command[1]["keys"], json!(["enter"]));
            assert!(retired_transport.take_calls().is_empty());
            if !codex {
                assert_compact_relay(&shared, thread, &logical, &mock).await;
            }

            let sends = rig.sends();
            let approved = compact::prepare(&shared, &provider, thread, &logical).await.unwrap();
            rig.run_provider(&context, true);
            assert!(matches!(approved.send(&shared, thread).await, Outcome::Refused(_)));
            assert_eq!(rig.sends(), sends, "replacement receives no key");

            let name = "compact-unconfigured";
            map_channel(&shared, tmux_channel, name).await;
            let unconfigured = provider.build_tmux_session_name(name);
            let notice = compact::notice(
                &shared, &provider, tmux_channel, &unconfigured,
            ).await;
            assert!(notice.starts_with("/compact를 전달하지 않았어요"), "{notice}");
            assert!(retired_transport.take_calls().is_empty());
            assert_eq!(rig.sends(), sends);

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
        use crate::services::discord::tui_prompt_relay::relay_observed_prompt;
        use crate::services::tui_prompt_dedupe as dedupe;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        dedupe::register_tmux_channel(logical, channel.get());
        let mut observed = dedupe::subscribe_observed_prompts();

        let row = serde_json::json!({"type":"user", "uuid":uuid::Uuid::new_v4().to_string(),
            "message":{"role":"user", "content":"<local-command-stdout>Compacted (12.3k tokens)</local-command-stdout>"}});
        let (prompt, _) =
            dedupe::extract_claude_transcript_user_prompt_with_entry_id(&row).unwrap();
        dedupe::hosted_source::observe_hook_at(
            "claude",
            logical,
            &prompt,
            (None, None),
            chrono::Utc::now(),
            &serde_json::json!({}),
            None,
        );
        let observation = await_within(observed.recv(), WAIT_CAP).await.unwrap();
        assert_eq!(observation.tmux_session_name, logical);
        relay_observed_prompt(shared, observation).await;

        let delivered = mock.delivered_texts();
        assert_eq!(delivered.len(), 1, "{delivered:?}");
        assert!(delivered[0].starts_with("-# 🧹 "), "{delivered:?}");
        assert!(!delivered[0].contains('⏳'), "{delivered:?}");
    }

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
mod herdr_settings_tests;
