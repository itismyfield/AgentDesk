use super::*;

pub struct CommandStreamingRequest<'a> {
    pub prompt: &'a str,
    pub session_id: Option<&'a str>,
    pub working_dir: &'a str,
    pub sender: Sender<StreamMessage>,
    pub system_prompt: Option<&'a str>,
    pub allowed_tools: Option<&'a [String]>,
    pub cancel_token: Option<std::sync::Arc<CancelToken>>,
    pub tmux_session_name: Option<&'a str>,
    pub report_channel_id: Option<u64>,
    pub report_provider: Option<ProviderKind>,
    pub model: Option<&'a str>,
    pub fast_mode_enabled: Option<bool>,
    pub effort: Option<&'a str>,
    pub goals_enabled: Option<bool>,
    pub compact_token_limit: Option<u64>,
}

pub fn execute_command_streaming_request(
    request: CommandStreamingRequest<'_>,
) -> Result<(), String> {
    with_dispatch_attempt(request, execute_direct)
}

#[cfg(any(test, feature = "test-support"))]
pub fn execute_command_streaming_with_launch<'a>(
    request: CommandStreamingRequest<'a>,
    launch: impl FnOnce(CommandStreamingRequest<'a>) -> Result<(), String>,
) -> Result<(), String> {
    with_dispatch_attempt(request, launch)
}

fn with_dispatch_attempt<'a>(
    request: CommandStreamingRequest<'a>,
    launch: impl FnOnce(CommandStreamingRequest<'a>) -> Result<(), String>,
) -> Result<(), String> {
    #[cfg(unix)]
    let attempt = crate::services::codex_tui::execution_end::attempt::begin(
        request.report_channel_id,
        request.tmux_session_name,
    );
    let result = launch(request);
    #[cfg(unix)]
    drop(attempt);
    result
}

fn execute_direct(request: CommandStreamingRequest<'_>) -> Result<(), String> {
    let CommandStreamingRequest {
        prompt,
        session_id,
        working_dir,
        sender,
        system_prompt,
        allowed_tools,
        cancel_token,
        tmux_session_name,
        report_channel_id,
        report_provider,
        model,
        fast_mode_enabled,
        effort,
        goals_enabled,
        compact_token_limit,
    } = request;
    if tmux_session_name.is_some() {
        return Err("Codex interactive turns require a configured Herdr host".into());
    }
    crate::services::provider_hosting::resolve_provider_session_selection_with_channel(
        &ProviderKind::Codex,
        false,
        report_channel_id,
    )
    .log_start("codex.execute_command_streaming");

    let readonly_mode = is_readonly_tool_policy(allowed_tools);
    let developer_instructions = compose_codex_developer_instructions(system_prompt, allowed_tools);

    log_codex_runtime_kind(
        "codex.execute_command_streaming",
        CodexRuntimeKind::DirectHeadless,
    );
    execute_streaming_direct(
        prompt,
        session_id,
        model,
        fast_mode_enabled,
        effort,
        goals_enabled,
        working_dir,
        sender,
        cancel_token,
        report_channel_id,
        report_provider,
        developer_instructions.as_deref(),
        readonly_mode,
        compact_token_limit,
    )
}
