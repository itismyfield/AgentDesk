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
        execution_mode,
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
        if value.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
            || !value.chars().any(|ch| ('가'..='힣').contains(&ch))
        {
            return Err(format!("{flag} 값을 한국어 한 줄로 입력해 주세요."));
        }
        Ok(value.to_owned())
    };
    let name = line("--name", "한국어 이름", name)?;
    let description = line("--description", "언제 무엇을 해 주나요?", description)?;
    Ok(serde_json::json!({
        "name": name,
        "description": description,
        "is_test": test,
        "script_ref": script_ref,
        "schedule": schedule,
        "agent_id": agent_id,
        "execution_mode": execution_mode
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
        | Commands::Docs(_)
        | Commands::Guide(_)
        | Commands::Decision(_)
        | Commands::Project(_)
        | Commands::ForceKill(_)
        | Commands::ChannelSettings { .. }
        | Commands::GlobalStop(_)
        | Commands::Discord { .. }
        | Commands::Status
        | Commands::Agents
        | Commands::Diag(_)
        | Commands::Config { .. }
        | Commands::Routine { .. }
        | Commands::Api(_)
        | Commands::Doctor(_)
        | Commands::Health
        | Commands::BuildInfo => true,

        Commands::Dcserver(_)
        | Commands::DevInstance(_)
        | Commands::Init
        | Commands::Cluster { .. }
        | Commands::Reconfigure
        | Commands::EmitLaunchdPlist(..)
        | Commands::RestartDcserver(_)
        | Commands::DiscordSendfile(_)
        | Commands::DiscordSendmessage(_)
        | Commands::IntakeOutbox { .. }
        | Commands::ClaudeHookRelay(_)
        | Commands::CodexHookRelay(_)
        | Commands::Deploy
        | Commands::ReleaseMigratePostgres
        | Commands::Bind { .. }
        | Commands::Unbind { .. }
        | Commands::Bindings
        | Commands::Herdr(..)
        | Commands::O(..) => false,
    }
}

pub(crate) fn execute(
    command: Commands,
    json: bool,
    #[cfg(unix)]
    native_clear_ports: fn() -> adk_discord::services::discord::shared_state::NativeClearPorts,
) -> Result<()> {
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
        boot @ (Commands::Dcserver(_) | Commands::Cluster { .. }) => {
            // SAFETY: Initial CLI dispatch precedes runtime threads, census and child creation.
            let decision_keys = unsafe { crate::services::decision_gate::capture_initial_keys() };
            super::dcserver::decision_boot::stage(decision_keys);
            let local_token = || std::env::var("AGENTDESK_TOKEN").ok();
            let (token, fresh) = match boot {
                Commands::Dcserver(DcserverArgs { token }) => (token.or_else(local_token), false),
                Commands::Cluster { action } => {
                    match super::direct::prepare_runner(
                        action,
                        local_token(),
                        super::dcserver::instance_agentdesk_config_path(),
                    ) {
                        Ok(token) => (Some(token), true),
                        Err(error) => return exit_for_cli(Err(error)),
                    }
                }
                _ => unreachable!(),
            };
            let start = || {
                super::handle_dcserver(
                    token,
                    #[cfg(unix)]
                    native_clear_ports,
                )
            };
            if fresh {
                super::dcserver::with_fresh_runner_start(start);
            } else {
                start();
            }
            Ok(())
        }
        Commands::Init => {
            super::handle_init(false);
            Ok(())
        }
        Commands::Reconfigure => {
            super::handle_init(true);
            Ok(())
        }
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
        Commands::ChannelSettings {
            channel,
            model,
            effort,
        } => {
            let body = match model {
                Some(model) => serde_json::json!({"model":model}),
                None => serde_json::json!({"effort":effort}),
            };
            exit_for_cli(super::client::post_full(
                &format!("/api/channels/{channel}/settings"),
                body,
                "channel-settings",
            ))
        }
        Commands::SendToAgent(args) => {
            let id = super::utils::encode_url_component(&args.to_agent_id);
            let mut body = serde_json::json!({
                "from_agent_id": args.from_agent_id,
                "channel_kind": args.channel_kind,
                "prefix": !args.no_prefix,
                "expect_reply": args.expect_reply,
            });
            let endpoint = if args.start_turn {
                body["source"] = "cli:send-to-agent".into();
                body["prompt"] = args.message.into();
                "handoff"
            } else {
                let event = match semantic_event_id(args.delivery_id) {
                    Ok(event) => event,
                    Err(error) => return exit_for_cli(Err(error)),
                };
                body["message"] = args.message.into();
                body["semantic_event_id"] = event.into();
                body["correlation_id"] = "cli:send-to-agent".into();
                "message"
            };
            exit_for_cli(super::client::post_full(
                &format!("/api/agents/{id}/{endpoint}"),
                body,
                "send-to-agent",
            ))
        }
        Commands::AskExternal(args) => exit_for_cli(super::ask_external::run(args)),
        Commands::Docs(DocsArgs { category, flat }) => exit_for_cli(super::direct::run_async(
            super::direct::cmd_docs(category.as_deref(), flat),
        )),
        Commands::Guide(args) => {
            let result = super::guide::run(args.topic.as_deref(), json);
            if json {
                exit_for_json_cli(result)
            } else {
                exit_for_cli(result)
            }
        }
        Commands::ForceKill(ForceKillArgs { session_key }) => {
            let key = super::utils::encode_url_component(&session_key);
            exit_for_cli(super::client::post_full(
                &format!("/api/sessions/{key}/force-kill"),
                serde_json::json!({"reason": "CLI force-kill 명령 실행"}),
                "request",
            ))
        }
        Commands::GlobalStop(GlobalStopArgs { resume, reason }) => {
            let action = if resume { "resume" } else { "stop" };
            exit_for_cli(super::client::post_full(
                "/api/automations/control",
                serde_json::json!({"action": action, "scope": "all", "reason": reason}),
                "global-stop",
            ))
        }
        Commands::Diag(DiagArgs { identifier }) => {
            exit_for_cli(super::client::cmd_diag(&identifier, json))
        }
        Commands::IntakeOutbox { action } => exit_for_cli(match action {
            IntakeOutboxAction::DispatchedAudit => {
                super::direct::run_async(super::intake_outbox::cmd_dispatched_audit())
            }
            IntakeOutboxAction::DispatchedSettle { id, reason } => {
                super::direct::run_async(super::intake_outbox::cmd_settle(
                    id,
                    &reason,
                    crate::db::intake_outbox_status::IntakeOutboxStatus::Dispatched,
                ))
            }
            IntakeOutboxAction::SpawnedSettle { id, reason } => {
                super::direct::run_async(super::intake_outbox::cmd_settle(
                    id,
                    &reason,
                    crate::db::intake_outbox_status::IntakeOutboxStatus::Spawned,
                ))
            }
            IntakeOutboxAction::Status { channel_id, limit } => super::direct::run_async(
                super::direct::cmd_intake_outbox_status(channel_id.as_deref(), limit),
            ),
            IntakeOutboxAction::ForceFail { id, reason } => {
                super::direct::run_async(super::direct::cmd_intake_outbox_force_fail(id, &reason))
            }
        }),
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
                &name,
                kind,
                category_id.as_deref(),
                topic.as_deref(),
                guild_id.as_deref(),
            )),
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
            } => super::direct::run_async(super::direct::cmd_discord_thread_archive(
                &thread,
                &expect_parent,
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
        Commands::Status => {
            let invoke = super::client::cmd_status(json);
            if json {
                exit_for_json_cli(invoke)
            } else {
                exit_for_cli(invoke)
            }
        }
        Commands::Agents => exit_for_cli(super::client::cmd_agents()),
        Commands::Deploy => exit_for_cli(super::client::cmd_deploy()),
        Commands::BuildInfo => {
            super::build_info::handle_build_info();
            Ok(())
        }
        Commands::Config { action } => exit_for_cli(match action {
            ConfigAction::Get => super::client::cmd_config_get(),
            ConfigAction::Set { json } => super::client::cmd_config_set(&json),
            ConfigAction::Audit { dry_run } => {
                super::direct::run_async(super::client::cmd_config_audit(dry_run))
            }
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
                run_context: super::doctor::contract::RunContext::ManualCli,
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
            exit_for_cli(super::client::cmd_api(
                "POST",
                super::herdr::ADOPT_ROUTE,
                Some(&body.to_string()),
                None,
            ))
        }
        Commands::Unbind { thread } => {
            let id = thread.map_or_else(
                || format!("self?pid={}", std::process::id()),
                |id| id.to_string(),
            );
            exit_for_cli(super::client::cmd_api(
                "DELETE",
                &format!("{}/{id}", super::herdr::ADOPT_ROUTE),
                None,
                None,
            ))
        }
        Commands::Bindings => exit_for_cli(super::client::cmd_api(
            "GET",
            super::herdr::ADOPT_ROUTE,
            None,
            None,
        )),
        Commands::Herdr(command) => exit_for_cli(super::herdr::run(command)),
        Commands::Decision(command) => exit_for_cli(super::decision::run(command)),
        Commands::Project(command) => {
            exit_for_cli(super::project::run(&super::client::api_base(), command))
        }
        Commands::O(command) => exit_for_cli(super::o::run(command)),
        Commands::Health => exit_for_cli(super::client::cmd_health(json)),
    }
}

fn validate_config_file(path: &std::path::Path) -> Result<(), String> {
    crate::config::load_from_path(path)
        .map(drop)
        .map_err(|error| format!("{error:#}"))
}

fn build_restart_report_context(
    report_channel_id: Option<u64>,
    report_provider: Option<ReportProvider>,
    report_message_id: Option<u64>,
) -> std::result::Result<
    Option<crate::services::discord::restart_report::RestartReportContext>,
    String,
> {
    use crate::services::discord::restart_report::{
        RestartReportContext, restart_report_context_from_env,
    };
    use crate::services::provider::ProviderKind;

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
    fn routine_add_requests_missing_korean_fields_before_post() {
        let add = || RoutineAction::Add {
            script_ref: "watch.js".into(),
            schedule: None,
            agent_id: None,
            execution_mode: "script".into(),
            name: None,
            description: None,
            test: true,
        };
        assert!(
            routine_body(add(), |flag, _| Err(flag.into()))
                .unwrap_err()
                .contains("--name")
        );
        assert!(routine_body(add(), |_, _| Ok("internal".into())).is_err());
        let body = routine_body(add(), |flag, _| {
            Ok(if flag == "--name" {
                " 확인 "
            } else {
                "실행할 때 새 글을 확인해요."
            }
            .into())
        })
        .unwrap();
        assert_eq!(body["name"], "확인");
        assert_eq!(body["description"], "실행할 때 새 글을 확인해요.");
        assert_eq!(body["is_test"], true);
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
        assert!(command_supports_json(&Commands::Status));
        assert!(command_supports_json(&Commands::Agents));
    }

    #[test]
    fn command_supports_json_rejects_text_only_commands() {
        assert!(!command_supports_json(&Commands::Deploy));
        assert!(!command_supports_json(&Commands::Init));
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
