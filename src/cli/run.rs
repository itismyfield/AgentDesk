use anyhow::Result;

use super::args::*;

fn semantic_event_id(delivery_id: Option<String>) -> Result<String, String> {
    let event = delivery_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if event.trim().is_empty() {
        return Err("--delivery-id must not be blank".into());
    }
    Ok(event)
}

fn routine_body(
    action: RoutineAction,
    mut ask: impl FnMut(&str, &str) -> Result<String, String>,
) -> Result<serde_json::Value, String> {
    let RoutineAction::Add {
        script_ref,
        schedule,
        agent_id,
        requester_channel_id,
        execution_mode,
        provider,
        model,
        name,
        description,
        test,
    } = action;
    let mut line = |flag: &str, prompt: &str, input: Option<String>| {
        let value = match input {
            Some(value) => value,
            None => ask(flag, prompt)?,
        };
        let value = value.trim();
        if value.contains(['\r', '\n', '\u{2028}', '\u{2029}']) || value.is_empty() {
            return Err(format!("{flag} 값을 한 줄로 입력해 주세요."));
        }
        Ok(value.to_owned())
    };
    let name = line("--name", "이름", name)?;
    let description = line("--description", "언제 무엇을 해 주나요?", description)?;
    Ok(serde_json::json!({
        "name": name,
        "description": description,
        "is_test": test,
        "script_ref": script_ref,
        "schedule": schedule,
        "agent_id": agent_id,
        "requester_channel_id": requester_channel_id,
        "execution_mode": execution_mode,
        "provider": provider,
        "model": model
    }))
}

fn add_routine(action: RoutineAction) -> Result<(), String> {
    use std::io::{IsTerminal, Write};
    let body = routine_body(action, |flag, prompt| {
        if !std::io::stdin().is_terminal() {
            return Err(format!(
                "{flag} 옵션이 필요합니다. --name과 --description을 지정해 주세요."
            ));
        }
        eprint!("{prompt} ");
        std::io::stderr().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        Ok(answer)
    })?;
    super::client::cmd_api("POST", "/api/routines", Some(&body.to_string()), None)
}

fn send(args: SendArgs) -> Result<(), String> {
    use crate::domain::bot_role::UtilityBotRole;
    let event = semantic_event_id(args.delivery_id)?;
    let body = serde_json::json!({
        "target": args.target,
        "semantic_event_id": event,
        "correlation_id": "cli:send",
        "content": args.content,
        "source": args.source.as_deref().unwrap_or("system"),
        "bot": args.bot.as_deref().unwrap_or(UtilityBotRole::Command.alias()),
    });
    super::client::post_full("/api/discord/send", body, "send")
}

fn exit_for_cli(result: std::result::Result<(), String>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
    }
}

fn exit_for_json_cli(result: std::result::Result<(), String>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            eprintln!("{}", json_cli_error_line(&error));
            std::process::exit(1);
        }
    }
}

fn json_cli_error_line(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

fn command_supports_json(command: &Commands) -> bool {
    match command {
        Commands::Send(_)
        | Commands::DiscordSendcard(_)
        | Commands::SendToAgent(_)
        | Commands::AskExternal(_)
        | Commands::ScreenHandoff(_)
        | Commands::Guide(_)
        | Commands::Decision(_)
        | Commands::Project(_)
        | Commands::Discord { .. }
        | Commands::Config { .. }
        | Commands::Routine { .. }
        | Commands::Api(_)
        | Commands::Onboarding { .. }
        | Commands::Doctor(_)
        | Commands::BuildInfo => true,

        Commands::Dcserver(_)
        | Commands::DevInstance(_)
        | Commands::Cluster { .. }
        | Commands::EmitLaunchdPlist(..)
        | Commands::RestartDcserver(_)
        | Commands::DiscordSendfile(_)
        | Commands::DiscordSendmessage(_)
        | Commands::ClaudeHookRelay(_)
        | Commands::CodexHookRelay(_)
        | Commands::ReleaseMigratePostgres
        | Commands::Bind { .. }
        | Commands::Unbind { .. }
        | Commands::Bindings
        | Commands::Dashboard => false,
    }
}

use super::client::cmd_api;
const ADOPT_ROUTE: &str = "/api/sessions/adopt-external";

pub(crate) fn execute(command: Commands, json: bool) -> Result<()> {
    if json && !command_supports_json(&command) {
        return exit_for_json_cli(Err(
            "--json is not supported by this command: it has no JSON output path. \
             Re-run without --json."
                .to_string(),
        ));
    }
    match command {
        Commands::DevInstance(args) => {
            super::dev_instance::execute(args).map_err(anyhow::Error::msg)
        }
        Commands::Dcserver(args) if args.check_schema => exit_for_cli(super::direct::run_async(
            super::dcserver_pg_bootstrap::check_schema(),
        )),
        boot @ (Commands::Dcserver(_) | Commands::Cluster { .. }) => {
            let fake_fixture = super::dcserver::decision_boot::prepare_fake_fixture()
                .map_err(anyhow::Error::msg)?;
            if fake_fixture
                && !matches!(&boot, Commands::Dcserver(DcserverArgs { token: None, .. }))
            {
                anyhow::bail!("fake decision fixture isolation rejected");
            }
            let decision_keys = if fake_fixture {
                [None, None]
            } else {
                // SAFETY: Initial CLI dispatch precedes runtime threads, census and child creation.
                unsafe { crate::services::decision_gate::capture_initial_keys() }
            };
            super::dcserver::decision_boot::stage(decision_keys);
            let local_token = || std::env::var("AGENTDESK_TOKEN").ok();
            let (token, fresh) = match boot {
                Commands::Dcserver(DcserverArgs { token, .. }) => {
                    (token.or_else(local_token), false)
                }
                Commands::Cluster { action } => {
                    match super::direct::prepare_runner(
                        action,
                        local_token(),
                        super::dcserver::instance_agentdesk_config_path(),
                    ) {
                        Ok(token) => (token, true),
                        Err(error) => return exit_for_cli(Err(error)),
                    }
                }
                _ => unreachable!(),
            };
            let start = || super::handle_dcserver(token);
            if fresh {
                super::dcserver::with_fresh_runner_start(start);
            } else {
                start();
            }
            Ok(())
        }
        Commands::Onboarding { input } => super::init::onboarding(input.as_deref()),
        Commands::EmitLaunchdPlist(args) => {
            exit_for_cli(super::init::handle_emit_launchd_plist(&args))
        }
        Commands::RestartDcserver(RestartDcserverArgs {
            report_channel_id,
            report_provider,
            report_message_id,
        }) => exit_for_cli(
            build_restart_report_context(report_channel_id, report_provider, report_message_id)
                .and_then(super::handle_restart_dcserver),
        ),
        Commands::DiscordSendfile(DiscordSendfileArgs { path, channel, key }) => {
            super::handle_discord_sendfile(&path, channel, &key);
            Ok(())
        }
        Commands::DiscordSendmessage(DiscordSendmessageArgs {
            channel,
            message,
            key,
        }) => {
            super::handle_discord_sendmessage(&message, channel, key.as_deref());
            Ok(())
        }
        Commands::DiscordSendcard(args) => exit_for_cli(send_card(args)),
        Commands::Send(args) => exit_for_cli(send(args)),
        Commands::SendToAgent(args) => {
            let id = super::utils::encode_url_component(&args.to_agent_id);
            let mut body = serde_json::json!({
                "from_agent_id": args.from_agent_id,
                "channel_kind": args.channel_kind,
                "prefix": !args.no_prefix,
                "expect_reply": args.expect_reply,
            });
            use crate::services::chat::restart_report::restart_report_context_from_env;
            use adk_runtime::services::tui_prompt_dedupe::binding_context::{
                CapturedContext, HookBindingEnvelope,
            };
            let session =
                |name| HookBindingEnvelope::capture_from_env(name, |k| std::env::var_os(k));
            let bound =
                ["claude", "codex", "antigravity"]
                    .into_iter()
                    .find_map(|p| match session(p).context {
                        CapturedContext::Captured(c) => c.channel_id,
                        _ => None,
                    });
            if let Some(id) =
                bound.or_else(|| restart_report_context_from_env().map(|c| c.channel_id))
            {
                body["from_channel_id"] = id.into();
            }
            let auto = args.to_agent_id.trim() == "auto";
            if auto || !args.start_turn {
                let event = match semantic_event_id(args.delivery_id) {
                    Ok(event) => event,
                    Err(error) => return exit_for_cli(Err(error)),
                };
                body[if auto {
                    "origin_id"
                } else {
                    "semantic_event_id"
                }] = event.into();
            }
            let endpoint = if args.start_turn || auto {
                body["source"] = "cli:send-to-agent".into();
                body["delegation"] = true.into();
                body["prompt"] = args.message.into();
                "handoff"
            } else {
                body["message"] = args.message.into();
                body["correlation_id"] = "cli:send-to-agent".into();
                "message"
            };
            exit_for_cli(super::client::post_full(
                &format!("/api/agents/{id}/{endpoint}"),
                body,
                "send-to-agent",
            ))
        }
        Commands::ScreenHandoff(args) => exit_for_cli(super::screen_handoff::run(args)),
        Commands::AskExternal(args) => exit_for_cli(super::ask_external::run(args)),
        Commands::Guide(args) => {
            let result = super::guide::run(args.topic.as_deref(), json);
            if json {
                exit_for_json_cli(result)
            } else {
                exit_for_cli(result)
            }
        }
        Commands::Discord { action } => exit_for_cli(match action {
            super::args::DiscordAction::Read {
                channel_id,
                limit,
                before,
                after,
            } => super::direct::run_async(super::direct::cmd_discord_read(
                &channel_id,
                limit,
                before.as_deref(),
                after.as_deref(),
            )),
            super::args::DiscordAction::CategoryCreate { name, guild_id } => {
                super::direct::run_async(super::direct::cmd_discord_category_create(
                    &name,
                    guild_id.as_deref(),
                ))
            }
            super::args::DiscordAction::ChannelCreate {
                name,
                kind,
                category_id,
                topic,
                guild_id,
            } => super::direct::run_async(super::direct::cmd_discord_channel_create(
                super::direct::ChannelAction::Create {
                    name: &name,
                    kind,
                    category_id: category_id.as_deref(),
                    topic: topic.as_deref(),
                    guild_id: guild_id.as_deref(),
                },
            )),
            super::args::DiscordAction::ChannelDelete {
                channel_id,
                name,
                guild_id,
            } => super::direct::run_async(super::direct::cmd_discord_channel_create(
                super::direct::ChannelAction::Delete {
                    channel_id: channel_id.get(),
                    name: &name,
                    guild_id: guild_id.as_deref(),
                },
            )),
            super::args::DiscordAction::ChannelTopic { channel_id, topic } => {
                super::direct::run_async(super::direct::cmd_discord_channel_create(
                    super::direct::ChannelAction::Topic(channel_id.get(), &topic),
                ))
            }
            super::args::DiscordAction::ThreadCreate {
                parent_channel_id,
                name,
                message,
                tag_ids,
                auto_archive_minutes,
            } => super::direct::run_async(super::direct::cmd_discord_thread_create(
                &parent_channel_id,
                &name,
                message.as_deref(),
                &tag_ids,
                auto_archive_minutes,
            )),
            super::args::DiscordAction::ThreadArchive {
                thread,
                expect_parent,
                remove_owner,
            } => super::direct::run_async(super::direct::cmd_discord_thread_archive(
                &thread,
                &expect_parent,
                remove_owner,
            )),
        }),
        Commands::ClaudeHookRelay(ClaudeHookRelayArgs {
            endpoint,
            provider,
            event,
            session_id,
        }) => exit_for_cli(crate::services::claude_tui::hook_relay::run_cli(
            &endpoint,
            &provider,
            &event,
            &session_id,
        )),
        Commands::CodexHookRelay(CodexHookRelayArgs {
            endpoint,
            provider,
            event,
            session_id,
        }) => exit_for_cli(crate::services::claude_tui::hook_relay::run_cli(
            &endpoint,
            &provider,
            &event,
            &session_id,
        )),
        Commands::BuildInfo => {
            super::build_info::handle_build_info();
            Ok(())
        }
        Commands::Config { action } => exit_for_cli(match action {
            ConfigAction::Validate { path } => validate_config_file(&path),
            ConfigAction::SyncMcp => super::client::cmd_config_sync_mcp(),
        }),
        Commands::Routine { action } => exit_for_cli(add_routine(action)),
        Commands::Api(ApiArgs {
            method,
            path,
            body,
            agent,
        }) => exit_for_cli(super::client::cmd_api(
            &method,
            &path,
            body.as_deref(),
            agent.as_deref(),
        )),
        Commands::Doctor(DoctorArgs {
            fix,
            allow_restart,
            allow_remote,
            profile,
        }) => {
            let profile = match profile {
                Some(DoctorProfileArg::Quick) => {
                    Some(super::doctor::contract::DoctorProfile::Quick)
                }
                Some(DoctorProfileArg::Deep) => Some(super::doctor::contract::DoctorProfile::Deep),
                Some(DoctorProfileArg::Security) => {
                    Some(super::doctor::contract::DoctorProfile::Security)
                }
                None => None,
            };
            let options = super::doctor::DoctorOptions {
                fix,
                json,
                allow_restart,
                allow_remote,
                profile,
                run_context: crate::services::chat::startup_doctor::RunContext::ManualCli,
                artifact_path: None,
            };
            if json {
                exit_for_json_cli(super::doctor::cmd_doctor(options))
            } else {
                exit_for_cli(super::doctor::cmd_doctor(options))
            }
        }
        Commands::ReleaseMigratePostgres => exit_for_cli(super::direct::run_async(
            super::direct::cmd_release_migrate_postgres(),
        )),
        Commands::Bind { channel } => {
            let body = serde_json::json!({"pid":std::process::id(),"parent_channel_id":channel});
            exit_for_cli(cmd_api("POST", ADOPT_ROUTE, Some(&body.to_string()), None))
        }
        Commands::Unbind { thread } => {
            let id = thread.map_or_else(
                || format!("self?pid={}", std::process::id()),
                |id| id.to_string(),
            );
            let path = format!("{}/{id}", ADOPT_ROUTE);
            exit_for_cli(super::client::cmd_api("DELETE", &path, None, None))
        }
        Commands::Bindings => exit_for_cli(cmd_api("GET", ADOPT_ROUTE, None, None)),
        Commands::Decision(command) => exit_for_cli(super::decision::run(command)),
        Commands::Project(command) => {
            exit_for_cli(super::project::run(&super::client::api_base(), command))
        }
        Commands::Dashboard => exit_for_cli(super::dashboard::run()),
    }
}

fn validate_config_file(path: &std::path::Path) -> Result<(), String> {
    crate::config::load_from_path(path)
        .and_then(|cfg| audit_candidate(&cfg))
        .map_err(|error| crate::utils::redact::redact_known_secrets(&format!("{error:#}")))
}

fn audit_candidate(cfg: &crate::config::Config) -> Result<()> {
    crate::config::session_hosts::audit_tui_hosts(cfg)?;
    let local = std::env::var("AGENTDESK_INSTANCE_ID");
    if let (Some(node), Ok(local)) = (&cfg.cluster.instance_id, local)
        && node.trim() != local.trim()
    {
        return Ok(());
    }
    for why in crate::services::git::repo_resolver::repo_warnings(cfg) {
        let why = crate::utils::redact::redact_known_secrets(&why);
        eprintln!("warning (local): {why}");
    }
    Ok(())
}

fn build_restart_report_context(
    report_channel_id: Option<u64>,
    report_provider: Option<ReportProvider>,
    report_message_id: Option<u64>,
) -> std::result::Result<Option<crate::services::chat::restart_report::RestartReportContext>, String>
{
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::restart_report::{
        RestartReportContext, restart_report_context_from_env,
    };

    match (report_provider, report_channel_id, report_message_id) {
        (None, None, None) => Ok(restart_report_context_from_env()),
        (None, None, Some(_)) => Err(
            "--report-message-id requires --report-channel-id and --report-provider".to_string(),
        ),
        (Some(_), None, _) => Err("--report-provider requires --report-channel-id".to_string()),
        (None, Some(_), _) => Err("--report-channel-id requires --report-provider".to_string()),
        (Some(provider_arg), Some(channel_id), current_msg_id) => {
            let provider = match provider_arg {
                ReportProvider::Claude => ProviderKind::Claude,
                ReportProvider::Codex => ProviderKind::Codex,
            };
            Ok(Some(RestartReportContext {
                provider,
                channel_id,
                current_msg_id,
                channel_name: None,
            }))
        }
    }
}

#[cfg(test)]
mod exit_json_tests {
    use super::*;

    #[test]
    fn config_validate_refuses_unassigned_tui_hosts() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        isolated(|| {
            let fixture = Fixture::new();
            fixture.write("database: {enabled: false}\nagents:\n  - id: fixture\n    name: Fixture\n    channels:\n      claude: {id: '42', runtime: tui}\n");
            if cfg!(windows) {
                assert!(validate_config_file(&fixture.path).is_ok());
            } else {
                let error = validate_config_file(&fixture.path).unwrap_err();
                assert!(error.contains("default_endpoint"), "{error}");
            }
            fixture.write("database: {enabled: false}");
            assert!(validate_config_file(&fixture.path).is_ok());
        });
    }

    #[test]
    fn routine_add_accepts_any_language_and_rejects_blank_or_multiline_fields() {
        let add = || RoutineAction::Add {
            script_ref: "watch.js".into(),
            schedule: None,
            agent_id: None,
            requester_channel_id: Some("123".into()),
            execution_mode: "script".into(),
            provider: None,
            model: None,
            name: None,
            description: None,
            test: true,
        };
        assert!(
            routine_body(add(), |flag, _| Err(flag.into()))
                .unwrap_err()
                .contains("--name")
        );
        for rejected in ["  ", "first\nsecond"] {
            for rejected_flag in ["--name", "--description"] {
                let error = routine_body(add(), |flag, _| {
                    Ok(if flag == rejected_flag {
                        rejected
                    } else {
                        "Water"
                    }
                    .into())
                })
                .unwrap_err();
                assert!(error.contains(rejected_flag), "{error}");
            }
        }
        let body = routine_body(add(), |flag, _| {
            Ok(if flag == "--name" {
                " Water reminder "
            } else {
                "Remind me to drink water every hour."
            }
            .into())
        })
        .unwrap();
        assert_eq!(body["name"], "Water reminder");
        assert_eq!(body["description"], "Remind me to drink water every hour.");
        assert_eq!(body["is_test"], true);
        assert_eq!(body["requester_channel_id"], "123");
    }

    #[test]
    fn json_cli_error_line_is_single_line_json() {
        assert_eq!(json_cli_error_line("boom"), r#"{"error":"boom"}"#);
    }

    #[test]
    fn json_cli_error_line_escapes_newlines_and_quotes() {
        let raw = "Request failed: refused\n  힌트: \"x\"";
        let line = json_cli_error_line(raw);
        assert_eq!(line.lines().count(), 1);
        assert!(line.contains("\\n"));
        assert!(line.contains("\\\""));
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["error"], raw);
    }

    #[test]
    fn command_supports_json_accepts_json_commands() {
        assert!(command_supports_json(&Commands::BuildInfo));
        assert!(command_supports_json(&Commands::Guide(GuideArgs {
            topic: None
        })));
    }

    #[test]
    fn command_supports_json_rejects_text_only_commands() {
        assert!(!command_supports_json(&Commands::Dashboard));
        assert!(command_supports_json(&Commands::Onboarding { input: None }));
    }
}

fn send_card(args: super::args::DiscordSendcardArgs) -> Result<(), String> {
    let source = args.source;
    let input = if let Some(path) = source.file {
        std::fs::read_to_string(path).map_err(|e| e.to_string())?
    } else if source.stdin {
        std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?
    } else {
        source.inline.ok_or("card required")?
    };
    let card: serde_json::Value = serde_json::from_str(&input).map_err(|e| e.to_string())?;
    super::client::post_full(
        "/api/discord/card",
        serde_json::json!({"channel_id":args.channel.to_string(),"card":card}),
        "discord-sendcard",
    )
}
