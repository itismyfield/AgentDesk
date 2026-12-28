#[cfg(unix)]
use super::*;
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

fn launch_code_mode(
    channel: Option<u64>,
    resume: bool,
    (session_id, transcript): (&str, Option<&std::path::Path>),
    expected_identity: Option<(u64, u64)>,
) -> Result<Option<bool>, String> {
    use crate::domain::ids::ChannelId;
    use crate::services::channel_roles::config_projection::find_channel_binding;
    use crate::services::claude_tui::transcript_tail::recorded_code_mode;

    if resume {
        return transcript
            .map(|path| recorded_code_mode(path, session_id, expected_identity))
            .transpose()
            .map(Option::flatten);
    }
    let Some(config) = crate::config::runtime_config_optional() else {
        return Ok(None);
    };
    let context = crate::services::platform::active_provider_context("claude");
    let context_channel = context
        .as_ref()
        .and_then(|context| context.channel_id.as_deref())
        .and_then(|id| id.parse::<u64>().ok());
    let context = context.filter(|_| channel.is_none() || channel == context_channel);
    let enabled = if let Some(id) = context
        .as_ref()
        .and_then(|context| context.agent_id.as_deref())
    {
        config
            .agents
            .iter()
            .any(|agent| agent.id == id && agent.claude.code_mode)
    } else {
        let name = context
            .as_ref()
            .and_then(|context| context.channel_name.as_deref());
        channel
            .or(context_channel)
            .filter(|id| *id != 0)
            .and_then(|id| find_channel_binding(&config, ChannelId::new(id), name))
            .is_some_and(|(agent, _, _)| agent.claude.code_mode)
    };
    Ok(enabled.then_some(true))
}

pub fn official_code_mode(
    channel: u64,
    (cwd, home): (&std::path::Path, Option<&std::path::Path>),
    resume: Option<&str>,
) -> Result<Option<bool>, String> {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    let transcript = resume
        .map(|session| claude_transcript_path(cwd, session, home))
        .transpose()?;
    let conversation = (resume.unwrap_or_default(), transcript.as_deref());
    launch_code_mode(Some(channel), resume.is_some(), conversation, None)
}

#[cfg(unix)]
#[cfg(any(test, feature = "test-support"))]
pub fn prepare_hosted_for_login_test(
    prepared: &PreparedIncarnation,
    working_dir_path: &std::path::Path,
    resolved_session_id: &str,
    system_prompt: Option<&str>,
    model_override: Option<&str>,
    hook_endpoint: String,
    auth_env_lines: &str,
) -> Result<crate::services::hosted_launch::HostedLaunchCommand, String> {
    prepare_claude_hosted_launch(
        prepared,
        working_dir_path,
        (resolved_session_id, None),
        system_prompt,
        (model_override, None, None),
        hook_endpoint,
        auth_env_lines,
    )
}

#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn prepare_claude_hosted_launch(
    prepared: &PreparedIncarnation,
    working_dir_path: &std::path::Path,
    (resolved_session_id, transcript): (&str, Option<&crate::services::tui_o::shadow::SourceId>),
    system_prompt: Option<&str>,
    (model_override, effort, fast_mode): (Option<&str>, Option<&str>, Option<bool>),
    hook_endpoint: String,
    auth_env_lines: &str,
) -> Result<crate::services::hosted_launch::HostedLaunchCommand, String> {
    use crate::services::claude_tui::session::{
        self, ClaudeTuiLaunchConfig, ClaudeTuiLaunchSettings,
    };
    use crate::services::hosted_launch::HostedLaunchCommand;
    let context = &prepared.context;
    match context.launch_mode.as_str() {
        "fresh" => {}
        "resume" if context.expected_native_session_id.as_deref() == Some(resolved_session_id) => {}
        "resume" => return Err("claude hosted launch: the resume names another session".into()),
        mode => return Err(format!("claude hosted launch: unknown launch mode {mode}")),
    }
    let exe =
        std::env::current_exe().map_err(|e| format!("Failed to get executable path: {}", e))?;
    let (claude_bin, _resolution) = resolve_claude_binary()?;
    let resume = context.launch_mode == "resume";
    let launch_config = ClaudeTuiLaunchConfig {
        tmux_session_name: prepared.context.tmux_session.clone(),
        working_dir: working_dir_path.to_path_buf(),
        claude_bin,
        agentdesk_exe: exe,
        hook_endpoint,
        session_id: resolved_session_id.to_string(),
        system_prompt: system_prompt.map(str::to_string),
        model: model_override.map(str::to_string),
        resume,
    };
    if transcript.is_some_and(|source| source.session_id != resolved_session_id) {
        return Err("Claude Code Mode transcript names another session".into());
    }
    let launch = ClaudeTuiLaunchSettings {
        code_mode: launch_code_mode(
            context.channel_id,
            resume,
            (
                resolved_session_id,
                transcript.map(|source| source.path.as_path()),
            ),
            transcript.map(|source| (source.dev, source.ino)),
        )?,
        effort,
        fast_mode,
        ..Default::default()
    };
    let files =
        session::prepare_claude_tui_launch_with_continuation_owner(&launch_config, launch, false)?;
    session_prompt::record(launch_config.system_prompt.as_deref(), launch_config.resume);
    let path = &files.launch_script_path;
    let written = std::fs::read_to_string(path)
        .map_err(|error| format!("read Claude TUI launch script: {error}"))
        .and_then(|script| {
            let exports = format!("#!/bin/bash\n{}{auth_env_lines}", prepared.env_lines());
            std::fs::write(path, script.replacen("#!/bin/bash\n", &exports, 1))
                .map_err(|error| format!("update Claude TUI launch script: {error}"))
        });
    if let Err(error) = written {
        files.cleanup_best_effort();
        return Err(error);
    }
    Ok(HostedLaunchCommand {
        cwd: working_dir_path.to_path_buf(),
        command: crate::services::claude_tui::session::launch_script_command(&path),
    }
    .with_exit_status(&prepared.path))
}

#[cfg(all(test, unix))]
mod tests {
    fn hosted_prepare(session: Option<&str>, resume: bool, resolved: &str) -> Result<(), String> {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let prepared = super::PreparedIncarnation::prepare_at(
            "claude",
            "resume-claude",
            Some(1),
            session,
            resume,
            None,
        )
        .unwrap();
        let result = super::prepare_claude_hosted_launch(
            &prepared,
            root.path(),
            (resolved, None),
            None,
            (None, None, None),
            "http://localhost/unused".into(),
            "",
        );
        result.map(|_| ())
    }

    #[test]
    fn claude_hosted_prepare_resumes_only_the_session_its_context_names() {
        let id = "11111111-1111-4111-8111-111111111111";
        let other = "22222222-2222-4222-8222-222222222222";
        let mismatch = hosted_prepare(Some(id), true, other).unwrap_err();
        assert!(
            mismatch.contains("resume names another session"),
            "{mismatch}"
        );
        let unnamed = hosted_prepare(None, true, id).unwrap_err();
        assert!(
            unnamed.contains("resume names another session"),
            "{unnamed}"
        );
        for (session, resume) in [(Some(id), true), (Some(id), false)] {
            if let Err(past_gate) = hosted_prepare(session, resume, id) {
                assert!(!past_gate.contains("claude hosted launch"), "{past_gate}");
            }
        }
    }
}

#[cfg(all(test, unix))]
mod hosted_env_tests {
    use std::collections::BTreeMap;

    fn child_env(root: &std::path::Path, tag: &str) -> (BTreeMap<String, String>, Vec<String>) {
        let read = |ext: &str| std::fs::read_to_string(root.join(format!("{tag}.{ext}"))).unwrap();
        let env = read("env")
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        (env, read("args").lines().map(str::to_string).collect())
    }

    #[test]
    fn hosted_launch_child_keeps_pane_identity() {
        crate::config::snapshot_reader_support::isolated(check_claude_launches);
    }

    fn check_claude_launches() {
        use super::prepare_claude_hosted_launch;
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::platform::with_provider_execution_context;
        use crate::services::provider_cli::ProviderExecutionContext;
        use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests};
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;
        const CODE_MODE: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
        const MODEL: &str = "test-claude";
        const PROMPT: &str = "same agent's context";
        const EFFORT: &str = "low";
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _lock = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let (root, _env) = tests::fixture_after_shared_test_env_lock();
        let executable = |name: &str, body: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let dump = root.path().display();
        let claude = executable(
            "claude",
            &format!(
                r#"#!/bin/bash
[ "$1" = --version ] && echo '2.1.346 (Claude Code)' && exit 0
shell_mode=${{{CODE_MODE}:-}}
flag_settings=
next=
for arg in "$@"; do
  if [ "$next" = 1 ]; then flag_settings=$arg; break; fi
  if [ "$arg" = --settings ]; then next=1; fi
done
read_mode() {{
  if [ -f "$1" ]; then
    sed -nE 's/.*"{CODE_MODE}"[[:space:]]*:[[:space:]]*"([01])".*/\1/p' "$1"
  fi
}}
user_mode=$(read_mode "$CLAUDE_CONFIG_DIR/settings.json")
flag_mode=$(read_mode "$flag_settings")
managed_mode=$(read_mode "$CLAUDE_CONFIG_DIR/managed-settings.json")
generic=$shell_mode
for setting in "$user_mode" "$(read_mode .claude/settings.json)" "$(read_mode .claude/settings.local.json)" "$flag_mode" "$managed_mode"; do
  if [ -n "$setting" ]; then generic=$setting; fi
done
mode=0
if [[ $shell_mode != 0 && $user_mode != 0 && $flag_mode != 0 && $managed_mode != 0 ]]; then
  if [[ $user_mode == 1 || $flag_mode == 1 || ( $shell_mode == 1 && $managed_mode != 1 ) ]]; then
    mode=1
  fi
fi
env > "{dump}/$CHILD_TAG.env"
printf '%s\n' "$@" > "{dump}/$CHILD_TAG.args"
printf '%s\n' "$generic" > "{dump}/$CHILD_TAG.generic"
if [[ ( $CHILD_TAG == *-resume-on* || $CHILD_TAG == *-resume-long-on || $CHILD_TAG == *-resume-user-off ) && " ${{*}} " == *' --resume '* && $mode != 1 ]]; then
  echo "This session was started in Code Mode (experimental), which is off, so it can't be resumed." >&2
  exit 1
fi
{{
  if [ "$mode" = 1 ]; then
    printf '{{"type":"repl-mode","sessionId":"%s","replMode":true}}\n' "$3"
  fi
  printf '{{"type":"assistant","sessionId":"%s","entrypoint":"cli"}}\n' "$3"
}} > "{dump}/$CHILD_TAG.jsonl"
"#
            ),
        );
        let path = format!("{dump}:{}", std::env::var("PATH").unwrap());
        let _path = Guard::set_value_after_shared_test_env_lock("PATH", path.as_ref());
        let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
        let home = root.path().join("claude-home");
        std::fs::create_dir(&home).unwrap();
        let project = root.path().join(".claude");
        std::fs::create_dir_all(&project).unwrap();
        let write_mode = |path: &Path, enabled: bool| {
            let mode = if enabled { "1" } else { "0" };
            let settings = serde_json::json!({"env": {(CODE_MODE): mode}});
            std::fs::write(path, settings.to_string()).unwrap();
        };
        let auth = format!("export CLAUDE_CONFIG_DIR={}\n", home.display());
        let id = "11111111-1111-4111-8111-111111111111";
        let system_prompt = "keep this\nexec rm -rf /tmp/never";
        let run = |tag: &str, command: &str, inherited_mode: bool| {
            let mut child = std::process::Command::new("bash");
            child
                .args(["-c", command])
                .current_dir(root.path())
                .env("CHILD_TAG", tag);
            if inherited_mode {
                child.env(CODE_MODE, "1");
            } else {
                child.env_remove(CODE_MODE);
            }
            (child.status().unwrap(), child_env(root.path(), tag))
        };

        let prepared = PreparedIncarnation::prepare(
            "claude",
            "AgentDesk-claude-hosted-env",
            None,
            Some(id),
            false,
        )
        .unwrap();
        let hosted = prepare_claude_hosted_launch(
            &prepared,
            root.path(),
            (id, None),
            Some(system_prompt),
            (None, Some("ultra"), Some(true)),
            "http://127.0.0.1:1".into(),
            &auth,
        )
        .unwrap();
        assert_eq!(hosted.cwd, root.path());
        let (status, (env, args)) = run("herdr_core", &hosted.command, false);
        assert!(status.success(), "{status}");
        assert!(!env.contains_key(CODE_MODE));
        let binding = prepared.path.display().to_string();
        assert_eq!(env.get("AGENTDESK_BINDING_CONTEXT"), Some(&binding));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR"),
            Some(&home.display().to_string())
        );
        assert_eq!(env.get("PATH"), Some(&path));
        assert_eq!(
            env.get("CLAUDE_CODE_RESUME_PROMPT").map(String::as_str),
            Some("_")
        );
        let settings = args
            .iter()
            .position(|arg| arg == "--settings")
            .map(|at| &args[at + 1])
            .expect("the AgentDesk relay hook settings stay on the command line");
        let launch_settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
        assert_eq!(launch_settings["ultracode"], true);
        assert_eq!(launch_settings["fastMode"], true);
        assert!(launch_settings["env"].get(CODE_MODE).is_none());
        assert!(
            args.windows(2).any(|pair| pair == ["--session-id", id]),
            "{args:?}"
        );
        assert!(
            args.join("\n").contains(system_prompt),
            "an exec line inside an argument is left alone: {args:?}"
        );

        let configure = |agentdesk: bool, other: bool| {
            let config = root.path().join("config.yaml");
            std::fs::write(&config, format!(r#"
server: {{}}
agents:
  - {{id: agentdesk, name: AgentDesk, claude: {{code_mode: {agentdesk}}}, channels: {{claude: '75231'}}}}
  - {{id: launch-omitted, name: Omitted, channels: {{claude: '75232'}}}}
  - {{id: launch-off, name: Other, claude: {{code_mode: {other}}}, channels: {{claude: '75233'}}}}
"#)).unwrap();
            assert!(matches!(
                crate::config_live_reload::reload_from_path(&config, crate::services::tui_o::channel_policy::writer_boot),
                crate::config_live_reload::ReloadOutcome::Applied { restart_required }
                    if restart_required.is_empty()
            ));
        };
        configure(true, false);
        let code_mode = r#"{"type":"repl-mode","sessionId":"SESSION","replMode":true}
"#;
        let plain_mode = r#"{"type":"repl-mode","sessionId":"SESSION","replMode":false}
"#;
        let ordinary = r#"{"type":"assistant","sessionId":"SESSION","entrypoint":"cli"}
"#;
        let unknown = r#"{"type":"user","sessionId":"SESSION","entrypoint":"cli"}
"#;
        let interrupted = format!(
            "{plain_mode}{code_mode}{}{}",
            r#"{"type":"repl-mode","sessionId":"other","replMode":false}
{"type":"repl-mode","sessionId":"SESSION"}
invalid
"#,
            plain_mode.trim_end(),
        );
        for (case, agent_id, channel, record, long, inherited, flag_mode) in [
            (
                "thread-fresh-on",
                Some("agentdesk"),
                75234,
                None,
                false,
                true,
                Some(true),
            ),
            ("fresh-on", None, 75231, None, false, false, Some(true)),
            ("fresh-off", None, 75233, None, false, false, None),
            (
                "fresh-foreign-context",
                Some("agentdesk"),
                75233,
                None,
                false,
                false,
                None,
            ),
            ("fresh-omitted", None, 75232, None, false, false, None),
            ("fresh-external-on", None, 75232, None, false, true, None),
            ("fresh-reloaded-off", None, 75231, None, false, false, None),
            (
                "resume-on",
                None,
                75231,
                Some(code_mode),
                false,
                false,
                Some(true),
            ),
            (
                "resume-on-interrupted",
                None,
                75231,
                Some(interrupted.as_str()),
                false,
                false,
                Some(true),
            ),
            (
                "resume-off",
                None,
                75233,
                Some(plain_mode),
                false,
                true,
                Some(false),
            ),
            (
                "resume-long-on",
                None,
                75231,
                Some(code_mode),
                true,
                false,
                Some(true),
            ),
            (
                "resume-long-off",
                None,
                75233,
                Some(plain_mode),
                true,
                false,
                Some(false),
            ),
            (
                "resume-ordinary",
                None,
                75233,
                Some(ordinary),
                true,
                true,
                Some(false),
            ),
            (
                "resume-unknown",
                None,
                75233,
                Some(unknown),
                false,
                false,
                None,
            ),
            (
                "fresh-user-off",
                None,
                75233,
                None,
                false,
                false,
                Some(true),
            ),
            (
                "resume-user-off",
                None,
                75231,
                Some(code_mode),
                false,
                false,
                Some(true),
            ),
            (
                "fresh-managed-off",
                None,
                75233,
                None,
                false,
                false,
                Some(true),
            ),
            ("fresh-managed-on", None, 75232, None, false, false, None),
        ] {
            if case == "fresh-reloaded-off" {
                configure(false, true);
            }
            let user = home.join("settings.json");
            let user_mode = match case {
                "fresh-user-off" | "resume-user-off" => Some(false),
                "resume-off" | "resume-long-off" | "resume-ordinary" => Some(true),
                _ => None,
            };
            if let Some(mode) = user_mode {
                write_mode(&user, mode);
            } else if user.exists() {
                std::fs::remove_file(&user).unwrap();
            }
            let project_mode = flag_mode == Some(false);
            for name in ["settings.json", "settings.local.json"] {
                write_mode(&project.join(name), project_mode);
            }
            let managed_mode = match case {
                "fresh-managed-off" => Some(false),
                "fresh-managed-on" => Some(true),
                _ => None,
            };
            let managed = home.join("managed-settings.json");
            if let Some(mode) = managed_mode {
                write_mode(&managed, mode);
            }
            let id = uuid::Uuid::new_v4().to_string();
            let transcript = root.path().join(format!("{id}.jsonl"));
            if let Some(record) = record {
                let mut rows = record.replace("SESSION", &id);
                if long {
                    let content = "x".repeat(512 * 1024);
                    let message = serde_json::json!({
                        "type": "assistant", "sessionId": id, "entrypoint": "cli",
                        "message": {"content": [{"type": "text", "text": content}]}
                    });
                    rows.push_str(&(message.to_string() + "\n").repeat(5));
                }
                std::fs::write(&transcript, rows).unwrap();
            }
            let source = record.map(|_| {
                use crate::services::tui_o::shadow::{SourceId, capture::file_identity};
                let (dev, ino) = file_identity(&std::fs::metadata(&transcript).unwrap());
                SourceId {
                    session_id: id.clone(),
                    path: transcript.clone(),
                    dev,
                    ino,
                }
            });
            let selector = if record.is_some() {
                "--resume"
            } else {
                "--session-id"
            };
            let context_channel = if case == "fresh-foreign-context" {
                75231
            } else {
                channel
            };
            let channel = Some(channel);
            let context = ProviderExecutionContext {
                provider: "claude".into(),
                agent_id: agent_id.map(str::to_string),
                channel_id: Some(context_channel.to_string()),
                ..Default::default()
            };
            with_provider_execution_context(context, || {
                let prepared = PreparedIncarnation::prepare(
                    "claude",
                    &format!("AgentDesk-claude-hosted-{case}"),
                    channel,
                    Some(&id),
                    source.is_some(),
                )
                .unwrap();
                let hosted = prepare_claude_hosted_launch(
                    &prepared,
                    root.path(),
                    (&id, source.as_ref()),
                    Some(PROMPT),
                    (Some(MODEL), Some(EFFORT), None),
                    "http://127.0.0.1:1".into(),
                    &auth,
                )
                .unwrap();
                let tag = format!("hosted-{case}");
                let (status, (env, args)) = run(&tag, &hosted.command, inherited);
                let denied_resume = case == "resume-user-off";
                assert_eq!(status.code(), Some(i32::from(denied_resume)), "{tag}");
                assert_eq!(
                    env.get(CODE_MODE).map(String::as_str),
                    (flag_mode.is_none() && inherited).then_some("1"),
                    "{tag}"
                );
                let generic = root.path().join(format!("{tag}.generic"));
                assert_eq!(
                    std::fs::read_to_string(generic).unwrap().trim_end(),
                    if managed_mode.or(flag_mode).unwrap_or(project_mode) {
                        "1"
                    } else {
                        "0"
                    },
                    "{tag}"
                );
                let argv: Vec<_> = args.iter().map(String::as_str).collect();
                let settings = argv.get(4).copied().expect("hook settings argument");
                let launch_settings: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
                assert_eq!(
                    launch_settings["env"]
                        .get(CODE_MODE)
                        .and_then(serde_json::Value::as_str),
                    flag_mode.map(|mode| if mode { "1" } else { "0" }),
                    "{tag}"
                );
                let plugin = argv.last().copied().expect("session state plugin argument");
                assert_eq!(
                    argv,
                    [
                        "--dangerously-skip-permissions",
                        selector,
                        id.as_str(),
                        "--settings",
                        settings,
                        "--model",
                        MODEL,
                        "--append-system-prompt",
                        PROMPT,
                        "--effort",
                        EFFORT,
                        "--plugin-dir",
                        plugin,
                    ],
                    "{tag}"
                );
                let hooks: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(Path::new(plugin).join("hooks/hooks.json")).unwrap(),
                )
                .unwrap();
                let module = hooks["modules"][0].as_str().expect("one hooks module");
                assert!(Path::new(plugin).join("hooks").join(module).is_file());
                let relay = launch_settings["env"]["AGENTDESK_SESSION_STATE_HOOK"]
                    .as_str()
                    .expect("the plugin's relay command");
                assert!(relay.contains("claude-hook-relay"), "{relay}");
                assert!(relay.contains("--event SessionState"), "{relay}");
                assert_eq!(
                    env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
                    home.to_str()
                );
                let output = root.path().join(format!("{tag}.jsonl"));
                if denied_resume {
                    assert!(!output.exists(), "{tag}");
                } else {
                    assert_eq!(
                        crate::services::claude_tui::transcript_tail::recorded_code_mode(
                            &output, &id, None
                        )
                        .unwrap(),
                        Some(
                            flag_mode.unwrap_or(inherited)
                                && user_mode != Some(false)
                                && managed_mode != Some(false)
                        ),
                        "{tag}"
                    );
                }
            });
            if managed_mode.is_some() {
                std::fs::remove_file(managed).unwrap();
            }
        }
    }

    #[test]
    fn claude_launch_leaves_folder_trust_to_the_user() {
        crate::config::snapshot_reader_support::isolated(check_launch_trust);
    }

    fn check_launch_trust() {
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests};
        use serde_json::json;
        use std::os::unix::fs::PermissionsExt;
        const ID: &str = "11111111-1111-4111-8111-111111111111";
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _lock = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (root, _env) = tests::fixture_after_shared_test_env_lock();
        let root = root.path().canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir(&home).unwrap();
        let repo = home.join("repo");
        let thread = home.join("thread");
        let git = |args: &[&str]| {
            let output = crate::services::git::git_command()
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(&home)
                .output()
                .unwrap();
            assert!(output.status.success());
        };
        git(&["init", "repo"]);
        git(&["-C", "repo", "commit", "--allow-empty", "-m", "base"]);
        git(&["-C", "repo", "worktree", "add", "--detach", "../thread"]);
        let agents = json!([{"id":"fixture","name":"Fixture","channels":{"claude":{"id":"76001","workspace":repo}}}]);
        let config = json!({"server": {}, "agents": agents}).to_string();
        std::fs::write(root.join("config.yaml"), config).unwrap();
        let claude = root.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.357 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
        let _home = Guard::set_path_after_shared_test_env_lock("HOME", &home);
        let _config = Guard::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", &home);
        let file = home.join(".claude.json");
        let expected=json!({"projects":{(repo.to_str().unwrap()):{"hasTrustDialogAccepted":false}},"kept":1}).to_string();
        std::fs::write(&file, &expected).unwrap();
        for cwd in [&repo, &thread] {
            let name = "AgentDesk-claude-trust";
            let prepared =
                PreparedIncarnation::prepare("claude", name, None, Some(ID), false).unwrap();
            super::prepare_claude_hosted_launch(
                &prepared,
                cwd,
                (ID, None),
                None,
                (None, None, None),
                "http://127.0.0.1:1".into(),
                "",
            )
            .unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
        }
    }
}
