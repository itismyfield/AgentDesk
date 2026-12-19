//! The argv-bearing create returns a ticket before rollout discovery and response tailing.
use super::*;
use crate::services::session_host::{self, session_temp_path};

mod launch_inputs {
    use super::{CancelToken, CodexTuiLaunchScript, PreparedIncarnation, Sender, StreamMessage};

    pub struct Create<'a> {
        pub tmux_session_name: &'a str,
        pub working_dir: &'a str,
        pub prompt: &'a str,
        pub turn_nonce: Option<&'a str>,
        pub auth_profile: &'a str,
        pub launch: CodexTuiLaunchScript,
        pub selection: &'a crate::services::codex_tui::session::CodexTuiSessionSelection,
        pub end_observation:
            &'a mut crate::services::codex_tui::execution_end::producer::LaunchObservation,
    }

    pub struct Submitted {
        pub(in crate::services::codex) prepared: PreparedIncarnation,
        pub(in crate::services::codex) validated_tail:
            crate::services::codex_tui::tail_launch::ValidatedTail,
        pub(in crate::services::codex) rollout_modified_since: std::time::SystemTime,
        pub(in crate::services::codex) handoff: crate::services::tui_prompt_dedupe::HandoffGuard,
    }

    pub struct Observe<'a> {
        pub submitted: Submitted,
        pub working_dir: &'a str,
        pub sender: Sender<StreamMessage>,
        pub cancel_token: Option<std::sync::Arc<CancelToken>>,
        pub tmux_session_name: &'a str,
        pub prompt: &'a str,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use launch_inputs::{Create, Observe, Submitted};
#[cfg(any(test, feature = "test-support"))]
pub use launch_inputs::{Create, Observe, Submitted};

#[cfg(any(test, feature = "test-support"))]
impl Submitted {
    /// A ticket as a create returns it, for tests outside this module.
    pub fn for_test(
        prepared: PreparedIncarnation,
        validated_tail: crate::services::codex_tui::tail_launch::ValidatedTail,
        rollout_modified_since: std::time::SystemTime,
        handoff: crate::services::tui_prompt_dedupe::HandoffGuard,
    ) -> Self {
        Self {
            prepared,
            validated_tail,
            rollout_modified_since,
            handoff,
        }
    }

    pub fn prepared_for_test(&self) -> &PreparedIncarnation {
        &self.prepared
    }
}

/// The argv-bearing create, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn create_for_test(input: Create<'_>) -> Result<Submitted, String> {
    create(input)
}

/// The response observation after a create, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn observe_for_test(input: Observe<'_>) -> Result<(), String> {
    observe(input)
}

pub(in crate::services::codex) fn create(input: Create<'_>) -> Result<Submitted, String> {
    let Create {
        tmux_session_name,
        working_dir,
        prompt,
        turn_nonce,
        auth_profile,
        launch,
        selection: session_selection,
        end_observation,
    } = input;
    let CodexTuiLaunchScript {
        fence,
        prepared,
        script_path,
        owner_path,
        rollout_modified_since,
        handoff,
    } = launch;
    fence.validate_tmux_publisher(tmux_session_name)?;
    end_observation.prepare(&prepared.context);
    crate::services::tui_o::cutover::attach_codex_first(&prepared.context, prompt, turn_nonce);
    let command = format!("bash {}", shell_escape(&script_path));
    let tmux_result = match crate::services::claude_tui::owner_input::launch_hook() {
        // The owner waiting on this thread spawns the argv create as its own effect.
        Some(hook) => spawn_owned(
            hook,
            &prepared.context,
            (tmux_session_name, working_dir),
            prompt,
            command,
        )?,
        None => crate::services::claude_tui::owner_input::argv_payload(&prepared.context, || {
            session_host::TmuxHost.create_session(
                tmux_session_name,
                Some(working_dir),
                &command,
                &prepared.tmux_identity()?,
            )
        })?,
    };

    if !tmux_result.status.success() {
        let stderr = String::from_utf8_lossy(&tmux_result.stderr);
        remove_failed_tui_launch_files(&owner_path, &script_path);
        crate::services::tui_prompt_dedupe::remove_discord_originated_prompt(
            ProviderKind::Codex.as_str(),
            tmux_session_name,
            prompt,
        );
        return Err(format!("tmux error: {}", stderr));
    }

    crate::services::tmux_common::write_tmux_session_auth_profile(tmux_session_name, auth_profile)?;

    crate::services::platform::tmux::set_option(tmux_session_name, "remain-on-exit", "on");

    // Before the spawn marker: the marker is restart evidence that these checks passed.
    let validated_tail = crate::services::codex_tui::tail_launch::validate_selection(
        &prepared.context,
        session_selection,
    )?;
    fence.validate_tmux_publisher(tmux_session_name)?;
    prepared.finish_spawn(
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
            tmux_session_name,
            Some(&prepared),
        ),
    )?;

    end_observation.spawned(&prepared.context);
    drop(fence);
    #[cfg(any(test, feature = "test-support"))]
    crate::services::codex_tui::verified_hold::launch_probe::record(|| {
        Ok(prepared.context.execution_nonce.clone())
    });

    Ok(Submitted {
        prepared,
        validated_tail,
        rollout_modified_since,
        handoff,
    })
}

/// The argv create through the owner waiting on this thread: it reserves the frame on the prepared
/// execution and spawns only when that frame is the prompt the launch script carries.
pub(in crate::services::codex) fn spawn_owned(
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    (session, working_dir): (&str, &str),
    prompt: &str,
    command: String,
) -> Result<std::process::Output, String> {
    use crate::services::claude_tui::owner_input::{Lineage, argv_payload};
    let target = serde_json::json!({"host":"tmux","owner":session,
        "root":context.owner_runtime_root,"execution_nonce":context.execution_nonce});
    let source = serde_json::json!({"kind":"pre_source","expected_session_id":null,
        "expected_transcript":null,"binding_watermark":null});
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (spawned, context) = (slot.clone(), context.clone());
    let (session, working_dir, prompt) = (
        session.to_owned(),
        working_dir.to_owned(),
        prompt.to_owned(),
    );
    let submit = Box::new(move |frame: String| {
        if frame != prompt {
            return Err("owner frame is not the launch's argv prompt"
                .to_string()
                .into());
        }
        let output = argv_payload(&context, || {
            session_host::TmuxHost.create_session(
                &session,
                Some(&working_dir),
                &command,
                &crate::services::session_identity_metadata::binding_identity(&context)?,
            )
        })?;
        let created = output.status.success();
        *spawned.lock().unwrap_or_else(|e| e.into_inner()) = Some(output);
        match created {
            true => Ok(()),
            false => Err("owner argv create failed".to_string().into()),
        }
    });
    hook(Lineage::Created, target, source, None, submit)?;
    let output = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    output.ok_or_else(|| "owner spawned without the create's result".into())
}

pub(in crate::services::codex) fn observe(input: Observe<'_>) -> Result<(), String> {
    let Observe {
        submitted,
        working_dir,
        sender,
        cancel_token,
        tmux_session_name,
        prompt,
    } = input;
    let Submitted {
        prepared,
        validated_tail,
        rollout_modified_since,
        handoff: _handoff,
    } = submitted;
    let cancel_token_for_post_tail = cancel_token.clone();
    if validated_tail.context() != &prepared.context {
        return Err("Codex tail ticket does not name its prepared launch".into());
    }
    let tail_result = crate::services::codex_tui::tail_launch::dispatch(
        validated_tail,
        working_dir,
        rollout_modified_since,
        sender.clone(),
        cancel_token,
        tmux_session_name,
        prompt,
    );
    #[cfg(any(test, feature = "test-support"))]
    let tail_result = if actual_submit_tests::take_tail_fault() {
        Err("injected Codex transcript tail failure".to_owned())
    } else {
        tail_result
    };
    let tail_result = match resolve_codex_tui_tail_result(
        tail_result,
        cancel_token_for_post_tail.as_ref(),
        tmux_session_name,
    )? {
        Some(result) => result,
        // Cancel observed before the transcript was discovered: suppress the
        // tail Err and defer tmux cleanup to the cancel path (return Ok(())).
        None => return Ok(()),
    };

    emit_codex_tui_post_tail_handoff(
        tail_result,
        sender,
        cancel_token_for_post_tail,
        tmux_session_name,
    )
}

/// Publish markers and script after the driver completes its cleanup.
pub(in crate::services::codex) fn publish_codex_tui_launch_script(
    tmux_session_name: &str,
    session_id: Option<&str>,
    prompt: &str,
    launch_options: &CodexLaunchOptions,
    report: (Option<u64>, Option<ProviderKind>),
    warm_followup_enabled: bool,
    launch: (
        &crate::services::provider_auth_profile::ProviderAuthOverlay,
        PreparedIncarnation,
        crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence,
    ),
) -> Result<CodexTuiLaunchScript, String> {
    let (report_channel_id, report_provider) = report;
    use crate::services::herdr_launch::{HERDR_NOT_ADMITTED, herdr_configured_for_tui_launch};
    // Refused before any launch I/O; a Herdr channel never gets a tmux session.
    if herdr_configured_for_tui_launch(report_channel_id) {
        return Err(HERDR_NOT_ADMITTED.to_string());
    }
    let (auth_overlay, prepared, fence) = launch;
    let (codex_home, unpinned) = codex_tui_home(auth_overlay)?;
    fence.validate_tmux_publisher(tmux_session_name)?;
    let policy = prepared
        .context
        .source_policy
        .as_deref()
        .ok_or("missing launch policy")?;
    write_tmux_owner_marker(tmux_session_name)?;
    crate::services::tmux_common::write_tmux_runtime_kind_marker_under_fence(
        &fence,
        tmux_session_name,
        crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
    )?;
    let owner_path = tmux_owner_path(tmux_session_name);

    let script_path = session_temp_path(tmux_session_name, "sh");
    // The auth profile decides the child's home; an unpinned one is exported only with hooks.
    let resolution = resolve_codex_binary();
    let codex_bin = resolution
        .resolved_path
        .clone()
        .ok_or_else(|| "Codex CLI not found".to_string())?;
    let mut env_lines = build_tmux_launch_env_lines(
        resolution.exec_path.as_deref(),
        report_channel_id,
        report_provider,
    );
    env_lines
        .push_str(&crate::services::provider_auth_profile::overlay_shell_env_lines(auth_overlay)?);
    env_lines.push_str(&prepared.env_lines());
    env_lines.push_str(&format!(
        "export AGENTDESK_CODEX_DIRECT_TUI_SOURCE_MODE={}\n",
        shell_escape(policy)
    ));
    let mut args = build_codex_tui_args(launch_options);
    let hooks_enabled = codex_direct_tui_hook_overrides_enabled();
    let hooks_injected = hooks_enabled
        && {
            let capability = crate::services::claude_tui::hook_bundle::codex_hook_capability(
                crate::services::claude_tui::hook_bundle::probe_codex_cli_version_with_path(
                    &codex_bin,
                    resolution.exec_path.as_deref(),
                )
                .as_deref(),
                codex_resume_supports_hook_trust_bypass(&codex_bin, &resolution),
            );
            if !capability.hooks_available() {
                tracing::warn!(
                    codex_bin,
                    trust_hash = ?capability.trust_hash,
                    "Codex resume does not advertise --dangerously-bypass-hook-trust; launching without hook relays"
                );
            }
            add_codex_tui_hooks(&mut args, capability, || {
                prepare_codex_tui_hook_overrides(
                    tmux_session_name,
                    session_id,
                    &codex_bin,
                    resolution.exec_path.as_deref(),
                )
            })
        };
    if policy == "verified"
        && !hooks_injected
        && (hooks_enabled
            || !launch_options
                .resume_session_id
                .as_deref()
                .is_some_and(exact_codex_resume_id))
    {
        return Err(CodexTuiLaunchRefused::HooksUnavailable.to_string());
    }
    if !hooks_injected {
        tracing::info!(
            tmux_session_name,
            "Codex direct TUI session hook overrides not injected; using rollout transcript tail for relay"
        );
    }
    if unpinned
        && (hooks_injected || policy == "verified")
        && let Some(home) = &codex_home
    {
        // Verified sources must use the recorded home, including resumes without hooks.
        env_lines.push_str(&format!(
            "export CODEX_HOME={}\n",
            shell_escape(&home.to_string_lossy())
        ));
    }
    let script_content = render_codex_tui_tmux_script(&env_lines, &codex_bin, &args);
    let rollout_modified_since = std::time::SystemTime::now();

    std::fs::write(&script_path, &script_content)
        .map_err(|e| format!("Failed to write Codex TUI launch script: {}", e))?;
    if warm_followup_enabled {
        crate::services::codex_tui::warm_followup::write_codex_tui_launch_options_evidence(
            tmux_session_name,
            launch_options,
        )?;
    }
    // The launch's tail holds this until it returns.
    let handoff = crate::services::tui_prompt_dedupe::reserve_discord_handoff(
        ProviderKind::Codex.as_str(),
        tmux_session_name,
        prompt,
    );
    crate::services::tui_prompt_dedupe::record_discord_originated_prompt(
        ProviderKind::Codex.as_str(),
        tmux_session_name,
        prompt,
    );
    Ok(CodexTuiLaunchScript {
        fence,
        prepared,
        script_path,
        owner_path,
        rollout_modified_since,
        handoff,
    })
}
