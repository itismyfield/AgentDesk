use super::*;
use crate::services::session_host::session_temp_path;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use self::{
    codex_tui_option_args as codex_tui_option_args_for_test,
    prepare_codex_hosted_launch as prepare_codex_hosted_launch_for_test,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use crate::services::codex::resolve_codex_binary as resolve_codex_binary_for_test;

pub fn codex_tui_option_args(options: &CodexLaunchOptions) -> Vec<String> {
    tui_option_args(options, false)
}

fn tui_option_args(options: &CodexLaunchOptions, ask_permission: bool) -> Vec<String> {
    let mut args = Vec::new();
    if options.resume_session_id.is_some() {
        args.push("resume".to_string());
    }
    append_codex_common_launch_args(&mut args, options);
    if let Some(cwd) = options.cwd.as_deref()
        && let Some(overrides) = crate::services::project_trust::overrides(
            &crate::domain::provider::ProviderKind::Codex,
            std::path::Path::new(cwd),
        )
    {
        args.extend(overrides);
    }
    args.extend([
        "-c".to_string(),
        "check_for_update_on_startup=false".to_string(),
        "-c".to_string(),
        "model_reasoning_summary=detailed".to_string(),
    ]);
    args.extend(options.host_args.iter().map(|arg| (*arg).to_owned()));
    append_codex_sandbox_args(&mut args, options.readonly_mode || ask_permission);
    if ask_permission {
        args.extend(["--ask-for-approval".to_string(), "on-request".to_string()]);
        args.extend([
            "-c".to_string(),
            "features.code_mode.default_exec_yield_time_ms=86400000".to_string(),
        ]);
    }
    if let Some(session_id) = options.resume_session_id.as_deref() {
        args.push(session_id.to_string());
    }
    args
}

pub(in crate::services::codex) fn render_codex_tui_launch_script(
    env_lines: &str,
    codex_bin: &str,
    args: &[String],
) -> String {
    let rendered_args = args
        .iter()
        .map(|arg| shell_escape(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let arg_suffix = if rendered_args.is_empty() {
        String::new()
    } else {
        format!(" {rendered_args}")
    };
    format!(
        "#!/bin/bash\n\
        {env}\
        exec {codex_bin}{arg_suffix}\n",
        env = env_lines,
        codex_bin = shell_escape(codex_bin),
    )
}

#[cfg(unix)]
fn exact_codex_resume_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.hyphenated().to_string() == id)
}

#[cfg(unix)]
fn validate_hosted_launch_args(
    prepared: &PreparedIncarnation,
    options: &CodexLaunchOptions,
    args: &[String],
) -> Result<(), String> {
    let context = &prepared.context;
    let Some(start) = context.resume_start.as_ref() else {
        return crate::services::codex::validate_hosted_fresh_argv(
            &context.launch_mode,
            options.resume_session_id.as_deref(),
            args,
        );
    };
    let session = options
        .resume_session_id
        .as_deref()
        .filter(|id| exact_codex_resume_id(id))
        .ok_or("codex hosted resume: no exact session selector")?;
    if context.provider != "codex"
        || context.launch_mode != "resume"
        || context.expected_native_session_id.as_deref() != Some(session)
        || start.operation.trim().is_empty()
    {
        return Err("codex hosted resume: restart identity differs".into());
    }
    start.validate(
        &crate::services::tui_prompt_dedupe::binding_events::SourceId {
            session_id: session.to_owned(),
            path: start.path.clone(),
            dev: start.dev,
            ino: start.ino,
        },
    )?;
    if !args.is_empty() {
        validate_hosted_resume_argv(args, session)?;
    }
    Ok(())
}

#[cfg(unix)]
fn next_launch_arg<'a>(
    arguments: &mut std::slice::Iter<'a, String>,
    context: &str,
) -> Result<Option<&'a str>, String> {
    while let Some(arg) = arguments.next() {
        match arg.as_str() {
            "-c" | "--config" | "-m" | "--model" | "--sandbox" | "-C" | "--cd" | "--add-dir"
            | "--profile" | "--enable" | "--disable" | "--ask-for-approval" => {
                if arguments.next().is_none() {
                    return Err(format!("codex hosted {context}: option value is missing"));
                }
            }
            "--no-daemon"
            | "--dangerously-bypass-hook-trust"
            | "--dangerously-bypass-approvals-and-sandbox" => {}
            value => return Ok(Some(value)),
        }
    }
    Ok(None)
}

#[cfg(unix)]
fn validate_hosted_resume_argv(args: &[String], session: &str) -> Result<(), String> {
    let mut arguments = args.iter();
    let mut command = false;
    let mut selector = None;
    while let Some(arg) = next_launch_arg(&mut arguments, "resume")? {
        match arg {
            "resume" if !command => command = true,
            value if !value.starts_with('-') && command && selector.is_none() => {
                selector = Some(value);
            }
            _ => return Err("codex hosted resume: unexpected command or argument".into()),
        }
    }
    if !command || selector != Some(session) {
        return Err("codex hosted resume: rendered session selector differs".into());
    }
    Ok(())
}

#[cfg(unix)]
pub fn prepare_codex_hosted_launch(
    prepared: &PreparedIncarnation,
    launchable: &CodexHostedLaunchable,
    launch_options: &CodexLaunchOptions,
    auth_overlay: &crate::services::provider_auth_profile::ProviderAuthOverlay,
    home: &std::path::Path,
) -> Result<crate::services::hosted_launch::HostedLaunchCommand, String> {
    use crate::services::hosted_launch::HostedLaunchCommand;
    use crate::services::session_host::surface_policy::policy_channel;
    crate::config::test_instance::environment::validate_provider_home("codex", home)?;
    validate_hosted_launch_args(prepared, launch_options, &[])?;
    let logical = prepared.context.tmux_session.as_str();
    let (codex_bin, exec_path) = (
        &launchable.codex_bin,
        launchable.resolution.exec_path.as_deref(),
    );
    let channel = prepared.context.channel_id;
    let mut env_lines = build_tmux_launch_env_lines(exec_path, channel, Some(ProviderKind::Codex));
    env_lines
        .push_str(&crate::services::provider_auth_profile::overlay_shell_env_lines(auth_overlay)?);
    env_lines.push_str(&prepared.env_lines());
    env_lines.push_str(&format!(
        "export CODEX_HOME={}\n",
        shell_escape(&home.to_string_lossy())
    ));
    env_lines.push_str("printf '\\033]0;\\007'\n");
    let ask_permission = crate::config::test_instance::environment::codex_permission_channel()?
        .is_some_and(|target| channel.map(policy_channel) == Some(target));
    let mut args = tui_option_args(launch_options, ask_permission);
    args.insert(0, "--no-daemon".to_string());
    let mut overrides = prepare_codex_tui_hook_overrides(logical);
    if overrides.is_empty() {
        return Err("codex hosted launch: no hook overrides".into());
    }
    overrides.push(r#"tui.terminal_title=["activity","project-name"]"#.into());
    append_codex_config_overrides(&mut args, overrides);
    insert_codex_resume_option_before_other_options(&mut args, "--dangerously-bypass-hook-trust");
    validate_hosted_launch_args(prepared, launch_options, &args)?;
    let script = render_codex_tui_launch_script(&env_lines, codex_bin, &args);
    let path = session_temp_path(logical, "sh");
    std::fs::write(&path, script)
        .map_err(|error| format!("Failed to write Codex Hosted launch script: {error}"))?;
    let cwd = launch_options.cwd.as_deref().map(PathBuf::from);
    Ok(HostedLaunchCommand {
        cwd: cwd.ok_or("codex hosted launch: no working directory")?,
        command: format!("bash {}", shell_escape(&path)),
    }
    .with_exit_status(&prepared.path))
}

#[cfg(unix)]
pub fn validate_hosted_fresh_argv(
    mode: &str,
    resume: Option<&str>,
    args: &[String],
) -> Result<(), String> {
    let command = next_launch_arg(&mut args.iter(), "launch")?;
    if command.is_some_and(|arg| arg.starts_with('-')) {
        return Err("codex hosted launch: unknown fresh option".into());
    }
    if mode != "fresh" || resume.is_some() || command == Some("resume") {
        return Err(
            "codex hosted launch: fresh mode and no resume session or resume argv are required"
                .into(),
        );
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod fresh_tests;
#[cfg(all(test, unix))]
mod resume_tests;
