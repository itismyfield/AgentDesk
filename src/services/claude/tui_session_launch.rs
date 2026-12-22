//! Tui session launch.

#[cfg(unix)]
pub(crate) mod first_writer_end;
#[cfg(unix)]
pub(super) mod prepared;
#[cfg(unix)]
mod project_trust;
#[cfg(unix)]
pub(super) use first_writer_end::presence;

use super::*;
use crate::services::{session_host, tui_prompt_dedupe::binding_context::PreparedIncarnation};

type ThreadLaunchPolicy = fn(u64) -> Option<String>;
pub enum ResumePane<'a> {
    Cold,
    BeforeKey {
        nonce: Option<&'a str>,
        warm: bool,
        selected: bool,
    },
}

type ReserveThreadResume =
    fn(u64, &str, &str, &std::path::Path, ResumePane<'_>) -> Result<(), String>;
static THREAD_WRITER_POLICY: std::sync::OnceLock<(ThreadLaunchPolicy, ReserveThreadResume)> =
    std::sync::OnceLock::new();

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

pub(crate) fn install_thread_writer_policy(
    launch: ThreadLaunchPolicy,
    reserve: ReserveThreadResume,
) {
    let _ = THREAD_WRITER_POLICY.set((launch, reserve));
}

/// The production Claude thread writer policy, for tests in crates that mount the writer.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn install_claude_thread_writer_policy_for_test() {
    use crate::services::tui_o::cutover::claude_thread;
    install_thread_writer_policy(claude_thread::launch_policy, claude_thread::reserve_resume);
}

/// A cold launch with default settings for `channel_id`, for tests outside this module.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn prepare_and_create_claude_tui_session_for_test(
    tmux_session_name: &str,
    working_dir: &str,
    working_dir_path: &std::path::Path,
    resolved_session_id: &str,
    channel_id: u64,
) -> Result<
    (
        String,
        PreparedIncarnation,
        crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
    ),
    String,
> {
    prepare_and_create_claude_tui_session(
        tmux_session_name,
        working_dir,
        working_dir_path,
        (resolved_session_id, None),
        None,
        Default::default(),
        String::new(),
        false,
        "",
        None,
        &TeardownClearance::require_tmux(None, Some(channel_id), ProviderKind::Claude)?,
        false,
        None,
    )
}

/// Prepare durable launch evidence before creating the hosted tmux session.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub fn prepare_and_create_claude_tui_session(
    tmux_session_name: &str,
    working_dir: &str,
    working_dir_path: &std::path::Path,
    (resolved_session_id, transcript): (&str, Option<&std::path::Path>),
    system_prompt: Option<&str>,
    launch: crate::services::claude_tui::session::ClaudeTuiLaunchSettings<'_>,
    hook_endpoint: String,
    resume: bool,
    auth_env_lines: &str,
    claude_home: Option<&std::path::Path>,
    permit: &crate::services::herdr_launch::TmuxCreatePermit,
    respawn: bool,
    publisher_observation: Option<
        crate::services::tmux_common::runtime_hint_fence::TmuxPublisherObservation,
    >,
) -> Result<
    (
        String,
        PreparedIncarnation,
        crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
    ),
    String,
> {
    let channel_id = permit.channel_for(ProviderKind::Claude)?;
    // A launch that fails after its cleanup puts back the account markers, so the next launch still
    // resumes the session under the account it ran on.
    let publisher_observation = match publisher_observation {
        Some(observation) => observation,
        None => {
            crate::services::tmux_common::runtime_hint_fence::TmuxPublisherObservation::capture(
                tmux_session_name,
            )?
        }
    };
    let fence = publisher_observation.acquire()?;
    fence.validate_tmux_publisher(tmux_session_name)?;
    let launch = crate::services::claude_tui::session::ClaudeTuiLaunchSettings {
        code_mode: launch_code_mode(channel_id, resume, (resolved_session_id, transcript), None)?,
        ..launch
    };
    if resume && let Some((channel, reserve)) = thread_resume_for(channel_id) {
        let path = transcript.ok_or("missing resolved Claude thread transcript")?;
        reserve(
            channel,
            tmux_session_name,
            resolved_session_id,
            path,
            ResumePane::Cold,
        )?;
    }
    let auth = crate::services::tmux_common::AuthMarkers::read(tmux_session_name);
    crate::services::tmux_common::cleanup_session_temp_files_under_fence(
        &fence,
        tmux_session_name,
    )?;
    let mut restore = RestoreAuthOnFailure(Some((tmux_session_name, auth)));
    write_tmux_owner_marker(tmux_session_name)?;
    crate::services::tmux_common::write_tmux_runtime_kind_marker_under_fence(
        &fence,
        tmux_session_name,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )?;
    let owner_path = tmux_owner_path(tmux_session_name);
    let mut prepared_session_files = None;
    let launch_result = (|| -> Result<(_, PreparedIncarnation), String> {
        let (prepared, command) = prepared::prepare(
            prepared::Prepare {
                tmux_session_name,
                working_dir_path,
                resolved_session_id,
                system_prompt,
                launch,
                hook_endpoint,
                resume,
                auth_env_lines,
                claude_home,
                channel_id,
            },
            &mut prepared_session_files,
            || session_host::record_tmux_host_marker(tmux_session_name),
        )?;
        // A returned session's dead pane is started again in place, never replaced.
        fence.validate_tmux_publisher(tmux_session_name)?;
        permit.verify(prepared.context.channel_id, ProviderKind::Claude)?;
        let host = session_host::TmuxHost;
        let result = if respawn {
            host.respawn_dead_pane(tmux_session_name, Some(working_dir), &command)?
        } else {
            host.create_session(
                tmux_session_name,
                Some(working_dir),
                &command,
                &prepared.tmux_identity()?,
            )?
        };
        Ok((result, prepared))
    })();
    let (tmux_result, incarnation) = match launch_result {
        Ok(result) => result,
        Err(error) => {
            if let Some(files) = prepared_session_files.as_ref() {
                files.cleanup_best_effort();
            }
            let _ = std::fs::remove_file(&owner_path);
            return Err(error);
        }
    };
    if !tmux_result.status.success() {
        let stderr = String::from_utf8_lossy(&tmux_result.stderr);
        if let Some(files) = prepared_session_files.as_ref() {
            files.cleanup_best_effort();
        }
        let _ = std::fs::remove_file(&owner_path);
        return Err(format!("tmux error: {}", stderr));
    }
    restore.0 = None;
    Ok((owner_path, incarnation, fence))
}

fn thread_resume_for(channel: Option<u64>) -> Option<(u64, ReserveThreadResume)> {
    let channel = channel?;
    let (launch, reserve) = THREAD_WRITER_POLICY.get()?;
    launch(channel).map(|_| (channel, *reserve))
}

/// Registers a reserved thread's pane before first input so hooks can run and the writer has
/// a verified source. Rehydration from the launch script handles already-bound panes.
#[cfg(unix)]
pub fn register_reserved_thread_launch(
    channel: Option<u64>,
    tmux_session_name: &str,
    prepared: &PreparedIncarnation,
    source: (&str, &std::path::Path),
) -> bool {
    let Some((channel, _)) = thread_resume_for(channel) else {
        return false;
    };
    crate::services::tui_prompt_dedupe::pane_registration::register_judged_claude_pane(
        tmux_session_name,
        channel,
        tmux_launch_binding(source),
        Some(&prepared.path),
        None,
    )
}

/// Publishes the launch's expected source before the owner pins its first input.
/// An already published hook binding wins the registration's source comparison.
#[cfg(unix)]
pub(super) fn register_owned_tmux_launch(
    tmux: &str,
    nonce: &str,
    (session, transcript): (&str, &std::path::Path),
) {
    use crate::services::claude_tui::source_verify::is_top_level_transcript;
    use crate::services::tui_prompt_dedupe::binding_context::{context_path, execution_context};

    let register = || {
        let context = execution_context("claude", nonce)?;
        let channel = context.channel_id.ok_or("launch channel missing")?;
        if context.expected_native_session_id.as_deref() != Some(session)
            || !matches!(context.launch_mode.as_str(), "fresh" | "resume")
            || !context
                .provider_root
                .as_deref()
                .is_some_and(|root| is_top_level_transcript(root, transcript, session))
        {
            return Err("launch source does not match context".into());
        }
        let path = context_path("claude", nonce).map_err(|error| error.to_string())?;
        crate::services::tui_prompt_dedupe::pane_registration::register_owned_claude_launch(
            tmux,
            channel,
            nonce,
            tmux_launch_binding((session, transcript)),
            &path,
        )
    };
    match register() {
        Ok(published) => tracing::info!(
            tmux,
            execution_nonce = nonce,
            published,
            "Claude first input launch binding checked"
        ),
        Err(reason) => {
            tracing::warn!(tmux, execution_nonce = nonce, %reason, "Claude first input launch binding refused")
        }
    }
}

#[cfg(unix)]
fn tmux_launch_binding(
    (native_session_id, transcript): (&str, &std::path::Path),
) -> crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
    crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: transcript.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(native_session_id.to_owned()),
        last_offset: std::fs::metadata(transcript).map_or(0, |meta| meta.len()),
        relay_last_offset: None,
    }
}

pub(super) fn record_locked_turn(tmux: &str) {
    debug_log(&format!("Claude TUI session turn lock acquired: {tmux}"));
}

pub fn reserve_thread_body_before_key(
    channel: Option<u64>,
    session: &str,
    nonce: Option<&str>,
    native: &str,
    path: &std::path::Path,
    warm: bool,
) -> Result<(), String> {
    let channel = channel
        .or_else(|| crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(session));
    let (Some(channel), Some((launch, reserve))) = (channel, THREAD_WRITER_POLICY.get()) else {
        return Ok(());
    };
    let selected = launch(channel).is_some();
    if warm && !selected {
        return Ok(());
    }
    reserve(
        channel,
        session,
        native,
        path,
        ResumePane::BeforeKey {
            nonce,
            warm,
            selected,
        },
    )
}

/// Restores the account markers read before a launch's cleanup unless the launch disarms it.
struct RestoreAuthOnFailure<'a>(Option<(&'a str, crate::services::tmux_common::AuthMarkers)>);

impl Drop for RestoreAuthOnFailure<'_> {
    fn drop(&mut self) {
        if let Some((name, auth)) = self.0.take()
            && let Err(error) = auth.restore(name)
        {
            warn_launch_evidence(
                Some(name),
                None,
                &error,
                "launch failure kept no account marker",
            );
        }
    }
}

#[cfg(unix)]
fn warn_launch_evidence(
    tmux_session_name: Option<&str>,
    channel: Option<u64>,
    error: &dyn std::fmt::Display,
    message: &str,
) {
    tracing::warn!(tmux_session_name, channel, %error, message);
}

/// A session returning from Herdr launches on tmux next: its marker names tmux first, read back.
#[cfg(unix)]
pub(crate) fn mark_returned_to_tmux(name: &str) -> Result<(), String> {
    use crate::services::session_host::{
        HostKindMarker, read_host_kind_marker, record_tmux_host_marker,
    };
    record_tmux_host_marker(name);
    match read_host_kind_marker(name) {
        HostKindMarker::Known(session_host::HostKind::Tmux) => Ok(()),
        other => Err(format!(
            "herdr return: the host marker of {name} reads {other:?}"
        )),
    }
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
        (auth_env_lines, None),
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
    (auth_env_lines, claude_home): (&str, Option<&std::path::Path>),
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
    project_trust::record_before_launch(claude_home, working_dir_path);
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
            ("", None),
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

    #[test]
    fn binding_context_t7_claude_launch_fails_before_tmux() {
        use super::prepare_and_create_claude_tui_session as launch;
        let dir = "/private/tmp";
        let cwd = std::path::Path::new(dir);
        let id = "11111111-1111-4111-8111-111111111111";
        crate::services::tui_prompt_dedupe::binding_context::tests::launch_failures(
            |t| {
                launch(
                    t,
                    dir,
                    cwd,
                    (id, None),
                    None,
                    Default::default(),
                    "".into(),
                    false,
                    "",
                    None,
                    &super::TeardownClearance::require_tmux(
                        None,
                        None,
                        super::ProviderKind::Claude,
                    )?,
                    false,
                    None,
                )
                .map(|_| ())
            },
            crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
        );
    }
}

#[cfg(test)]
mod herdr_off_tests {

    // A channel configured for Herdr gets no tmux session whether or not its O writer is ready, and
    // the guard reads no readiness; an unconfigured channel launches on tmux as before.
    #[cfg(unix)]
    #[test]
    fn claude_launch_creates_no_tmux_for_a_herdr_configured_channel_ready_or_not() {
        use super::prepare_and_create_claude_tui_session as launch;
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::herdr_launch::{
            HERDR_NOT_ADMITTED, force_writer_accepts, o_store_for_test,
            readiness_reads_on_this_thread as reads,
        };
        use crate::services::tui_o::cutover::test_override::force_channels;
        use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::tests};
        use std::os::unix::fs::PermissionsExt;
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, _env) = tests::fixture_after_shared_test_env_lock();
        let executable = |name: &str, body: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        executable(
            "tmux",
            "#!/bin/bash\nprintf '%s\\n' \"$*\" >> \"$AGENTDESK_ROOT_DIR/tmux.calls\"\n",
        );
        let claude = executable("claude", "#!/bin/bash\necho '2.1.0 (Claude Code)'\n");
        let path = format!(
            "{}:{}",
            root.path().display(),
            std::env::var("PATH").unwrap()
        );
        let _path = Guard::set_value_after_shared_test_env_lock("PATH", path.as_ref());
        let _bin = Guard::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &claude);
        let (store, era) = o_store_for_test(root.path(), &[46]);
        let mut seeded = store.open_channel(&era, 46).unwrap().unwrap();
        seeded.set_binding_checkpoint(3).unwrap();
        let id = "11111111-1111-4111-8111-111111111111";
        let dir = root.path().to_str().unwrap();
        let run = |tmux: &str, channel| {
            launch(
                tmux,
                dir,
                root.path(),
                (id, None),
                None,
                Default::default(),
                "".into(),
                false,
                "",
                None,
                &super::TeardownClearance::require_tmux(
                    None,
                    Some(channel),
                    super::ProviderKind::Claude,
                )?,
                false,
                None,
            )
        };
        let created = |tmux: &str| {
            let calls = std::fs::read_to_string(root.path().join("tmux.calls")).unwrap_or_default();
            calls.contains(&format!("new-session -d -s {tmux}"))
        };

        let _hosts = crate::config::session_hosts::force_for_test(
            Some("mac-mini"),
            &[(46, "mac-mini"), (47, "mac-mini")],
        );
        let _ready = force_channels(&[(46, ClaudeTui), (47, ClaudeTui)]);
        let _writer = force_writer_accepts(Some(true));
        for (tmux, channel) in [
            ("AgentDesk-claude-ready", 46),
            ("AgentDesk-claude-unready", 47),
        ] {
            let refused = run(tmux, channel);
            assert_eq!(refused.err().as_deref(), Some(HERDR_NOT_ADMITTED), "{tmux}");
            assert!(!created(tmux), "{tmux} must not reach tmux");
        }
        assert_eq!(reads(), 0, "the guard reads no O readiness");
        run("AgentDesk-claude-unconfigured", 48).expect("an unconfigured channel stays on tmux");
        assert!(created("AgentDesk-claude-unconfigured"));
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
    fn herdr_launch_child_keeps_pane_identity_while_tmux_keeps_its_launch_env() {
        crate::config::snapshot_reader_support::isolated(check_claude_launches);
    }

    fn check_claude_launches() {
        use super::{prepare_and_create_claude_tui_session, prepare_claude_herdr_launch};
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
        executable("tmux", "#!/bin/bash\nexit 0\n");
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
            (&auth, None),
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

        let run_tmux = |tag: &str, native: (&str, Option<&Path>), channel, inherited_mode| {
            let name = format!("AgentDesk-claude-{tag}");
            prepare_and_create_claude_tui_session(
                &name,
                &dump.to_string(),
                root.path(),
                native,
                Some(PROMPT),
                crate::services::claude_tui::session::ClaudeTuiLaunchSettings {
                    model: Some(MODEL),
                    effort: Some(EFFORT),
                    ..Default::default()
                },
                "http://127.0.0.1:1".into(),
                native.1.is_some(),
                &auth,
                None,
                &super::TeardownClearance::require_tmux(None, channel, super::ProviderKind::Claude)
                    .unwrap(),
                false,
                None,
            )
            .unwrap();
            let script = crate::services::session_host::session_temp_path(
                &name,
                crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
            );
            run(tag, &format!("bash {script}"), inherited_mode)
        };
        let (status, (env, _)) = run_tmux("tmux", (id, None), None, false);
        assert!(status.success(), "{status}");
        assert!(!env.contains_key(CODE_MODE));
        let kept: Vec<_> = PANE_ENV.iter().filter_map(|key| env.get(*key)).collect();
        assert_eq!(
            kept,
            [
                "1",
                PANE_ID,
                "pane-HERDR_BIN_PATH",
                "/overlay/herdr.sock",
                "pane-HERDR_SESSION",
                "pane-HERDR_TAB_ID",
                "pane-HERDR_WORKSPACE_ID",
                "pane-HERDR_CONFIG_PATH"
            ],
            "the tmux launch environment is left as it was"
        );
        assert!(env.contains_key("AGENTDESK_BINDING_CONTEXT"));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR"),
            Some(&home.display().to_string())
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
                crate::config_live_reload::reload_from_path(&config),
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
            let native = (
                id.as_str(),
                source.as_ref().map(|source| source.path.as_path()),
            );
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
                    &format!("AgentDesk-claude-herdr-{case}"),
                    channel,
                    Some(&id),
                    native.1.is_some(),
                )
                .unwrap();
                let herdr = prepare_claude_herdr_launch(
                    &prepared,
                    root.path(),
                    (&id, source.as_ref()),
                    Some(PROMPT),
                    (Some(MODEL), Some(EFFORT)),
                    "http://127.0.0.1:1".into(),
                    (&auth, None),
                )
                .unwrap();
                for (host, (status, (env, args))) in [
                    (
                        "herdr",
                        run(&format!("herdr-{case}"), &herdr.command, inherited),
                    ),
                    (
                        "tmux",
                        run_tmux(&format!("tmux-{case}"), native, channel, inherited),
                    ),
                ] {
                    let denied_resume = case == "resume-user-off";
                    assert_eq!(
                        status.code(),
                        Some(i32::from(denied_resume)),
                        "{host}-{case}"
                    );
                    assert_eq!(
                        env.get(CODE_MODE).map(String::as_str),
                        (flag_mode.is_none() && inherited).then_some("1"),
                        "{host}-{case}"
                    );
                    let generic = root.path().join(format!("{host}-{case}.generic"));
                    assert_eq!(
                        std::fs::read_to_string(generic).unwrap().trim_end(),
                        if managed_mode.or(flag_mode).unwrap_or(project_mode) {
                            "1"
                        } else {
                            "0"
                        },
                        "{host}-{case}"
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
                        "{host}-{case}"
                    );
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
                        ],
                        "{host}-{case}"
                    );
                    assert_eq!(
                        env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
                        home.to_str()
                    );
                    let output = root.path().join(format!("{host}-{case}.jsonl"));
                    if denied_resume {
                        assert!(!output.exists(), "{host}-{case}");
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
                            "{host}-{case}"
                        );
                    }
                }
            });
            if managed_mode.is_some() {
                std::fs::remove_file(managed).unwrap();
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "tui_session_launch_geometry_tests.rs"]
mod guarded_geometry_tests;
