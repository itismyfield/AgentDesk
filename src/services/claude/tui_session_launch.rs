//! Tui session launch.

pub(super) mod prepared;

use super::*;
use crate::services::process::shell_escape;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;

#[cfg(unix)]
fn launch_code_mode(
    channel: Option<u64>,
    resume: bool,
    (session_id, transcript): (&str, Option<&std::path::Path>),
    expected_identity: Option<(u64, u64)>,
) -> Result<Option<bool>, String> {
    use crate::services::channel_roles::config_projection::find_channel_binding;
    use crate::services::claude_tui::transcript_tail::recorded_code_mode;
    use poise::serenity_prelude::ChannelId;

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

#[cfg(unix)]
#[cfg(any(test, feature = "test-support"))]
pub fn prepare_herdr_for_login_test(
    prepared: &PreparedIncarnation,
    working_dir_path: &std::path::Path,
    resolved_session_id: &str,
    system_prompt: Option<&str>,
    model_override: Option<&str>,
    hook_endpoint: String,
    auth_env_lines: &str,
) -> Result<crate::services::herdr_launch::HerdrLaunchCommand, String> {
    prepare_claude_herdr_launch(
        prepared,
        working_dir_path,
        (resolved_session_id, None),
        system_prompt,
        (model_override, None),
        hook_endpoint,
        auth_env_lines,
    )
}

/// Herdr pane command for one prepared incarnation: the same launch script as tmux, with
/// the Herdr pane variables removed right before the provider exec.
#[cfg(unix)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn prepare_claude_herdr_launch(
    prepared: &PreparedIncarnation,
    working_dir_path: &std::path::Path,
    (resolved_session_id, transcript): (&str, Option<&crate::services::tui_o::shadow::SourceId>),
    system_prompt: Option<&str>,
    (model_override, effort): (Option<&str>, Option<&str>),
    hook_endpoint: String,
    auth_env_lines: &str,
) -> Result<crate::services::herdr_launch::HerdrLaunchCommand, String> {
    use crate::services::claude_tui::session::{
        self, ClaudeTuiLaunchConfig, ClaudeTuiLaunchSettings,
    };
    use crate::services::herdr_launch::{HerdrLaunchCommand, unset_herdr_env_before_exec};
    // A resume continues only the session its own launch context names.
    let context = &prepared.context;
    match context.launch_mode.as_str() {
        "fresh" => {}
        "resume" if context.expected_native_session_id.as_deref() == Some(resolved_session_id) => {}
        "resume" => return Err("claude herdr launch: the resume names another session".into()),
        mode => return Err(format!("claude herdr launch: unknown launch mode {mode}")),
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
        ..Default::default()
    };
    let files =
        session::prepare_claude_tui_launch_with_continuation_owner(&launch_config, launch, false)?;
    session_prompt::record(launch_config.system_prompt.as_deref(), launch_config.resume);
    let path = &files.launch_script_path;
    let written = std::fs::read_to_string(path)
        .map_err(|error| format!("read Claude TUI launch script: {error}"))
        .and_then(|script| unset_herdr_env_before_exec(&script))
        .and_then(|script| {
            let exports = format!("#!/bin/bash\n{}{auth_env_lines}", prepared.env_lines());
            std::fs::write(path, script.replacen("#!/bin/bash\n", &exports, 1))
                .map_err(|error| format!("update Claude TUI launch script: {error}"))
        });
    if let Err(error) = written {
        files.cleanup_best_effort();
        return Err(error);
    }
    Ok(HerdrLaunchCommand {
        cwd: working_dir_path.to_path_buf(),
        command: format!("bash {}", shell_escape(&path.display().to_string())),
    })
}

#[cfg(all(test, unix))]
mod tests {
    /// The launch mode gate, judged before the binary; past it only a missing binary may fail.
    fn herdr_prepare(session: Option<&str>, resume: bool, resolved: &str) -> Result<(), String> {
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
        let result = super::prepare_claude_herdr_launch(
            &prepared,
            root.path(),
            (resolved, None),
            None,
            (None, None),
            "http://localhost/unused".into(),
            "",
        );
        result.map(|_| ())
    }

    #[test]
    fn claude_herdr_prepare_resumes_only_the_session_its_context_names() {
        let id = "11111111-1111-4111-8111-111111111111";
        let other = "22222222-2222-4222-8222-222222222222";
        let mismatch = herdr_prepare(Some(id), true, other).unwrap_err();
        assert!(
            mismatch.contains("resume names another session"),
            "{mismatch}"
        );
        let unnamed = herdr_prepare(None, true, id).unwrap_err();
        assert!(
            unnamed.contains("resume names another session"),
            "{unnamed}"
        );
        for (session, resume) in [(Some(id), true), (Some(id), false)] {
            if let Err(past_gate) = herdr_prepare(session, resume, id) {
                assert!(!past_gate.contains("claude herdr launch"), "{past_gate}");
            }
        }
    }

}

#[cfg(all(test, unix))]
mod herdr_env_tests {
    use std::collections::BTreeMap;

    /// The fake provider's final environment and argv, keyed by the tag its runner set.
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
    fn herdr_launch_child_keeps_pane_identity() {
        crate::config::snapshot_reader_support::isolated(check_claude_launches);
    }

    fn check_claude_launches() {
        use super::prepare_claude_herdr_launch;
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests};
        use std::os::unix::fs::PermissionsExt;
        const CODE_MODE: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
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
        // The auth overlay sets a Herdr variable too: removal must follow every export.
        let auth = format!(
            "export CLAUDE_CONFIG_DIR={}\nexport HERDR_SOCKET_PATH=/overlay/herdr.sock\n",
            home.display()
        );
        let id = "11111111-1111-4111-8111-111111111111";
        let system_prompt = "keep this\nexec rm -rf /tmp/never";
        // What Herdr hands every process in the pane (same set through 0.9.5), launch command included.
        const PANE_ID: &str = "w1:p1";
        const PANE_ENV: [&str; 8] = [
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_BIN_PATH",
            "HERDR_SOCKET_PATH",
            "HERDR_SESSION",
            "HERDR_TAB_ID",
            "HERDR_WORKSPACE_ID",
            "HERDR_CONFIG_PATH",
        ];
        let run = |tag: &str, command: &str, inherited_mode: bool| {
            let mut child = std::process::Command::new("bash");
            child
                .args(["-c", command])
                .current_dir(root.path())
                .envs(PANE_ENV.map(|key| (key, format!("pane-{key}"))))
                .env("HERDR_ENV", "1")
                .env("HERDR_PANE_ID", PANE_ID)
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
            "AgentDesk-claude-herdr-env",
            None,
            Some(id),
            false,
        )
        .unwrap();
        let herdr = prepare_claude_herdr_launch(
            &prepared,
            root.path(),
            (id, None),
            Some(system_prompt),
            (None, Some("ultra")),
            "http://127.0.0.1:1".into(),
            &auth,
        )
        .unwrap();
        assert_eq!(herdr.cwd, root.path());
        let (status, (env, args)) = run("herdr", &herdr.command, false);
        assert!(status.success(), "{status}");
        assert!(!env.contains_key(CODE_MODE));
        let herdr_env: Vec<_> = env
            .iter()
            .filter(|(key, _)| key.starts_with("HERDR_"))
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(herdr_env, [("HERDR_ENV", "1"), ("HERDR_PANE_ID", PANE_ID)]);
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
        assert!(launch_settings["env"].get(CODE_MODE).is_none());
        assert!(
            args.windows(2).any(|pair| pair == ["--session-id", id]),
            "{args:?}"
        );
        assert!(
            args.join("\n").contains(system_prompt),
            "an exec line inside an argument is left alone: {args:?}"
        );


    }
}
