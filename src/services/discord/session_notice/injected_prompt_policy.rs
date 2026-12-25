use super::super::response_sanitizer::{starts_with_xmlish_tag, subagent_notification_card};
use super::super::tui_task_card::strip_terminal_controls;
use crate::services::tui_prompt_control::normalize_local_control_prompt;
use crate::utils::format::normalize_line_separators;

const LOCAL_COMMAND_STDOUT_OPEN: &str = "<local-command-stdout>";
const LOCAL_COMMAND_STDOUT_CLOSE: &str = "</local-command-stdout>";
const COMPACTED_LOCAL_COMMAND_STDOUT_PREFIX: &str = "<local-command-stdout>Compacted";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectedPromptClass {
    HumanTuiDirect,
    ScheduledPrompt,
    TaskNotificationEvent,
    SubagentNotificationEvent,
    SystemContinuation,
    SlashCommandControl,
}

impl InjectedPromptClass {
    pub fn is_human_active_turn(self) -> bool {
        matches!(
            self,
            InjectedPromptClass::HumanTuiDirect | InjectedPromptClass::ScheduledPrompt
        )
    }

    pub fn suppresses_user_turn_lifecycle(self) -> bool {
        matches!(
            self,
            InjectedPromptClass::SystemContinuation
                | InjectedPromptClass::TaskNotificationEvent
                | InjectedPromptClass::SubagentNotificationEvent
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn still_delivers_assistant_output(self) -> bool {
        !matches!(
            self,
            InjectedPromptClass::SystemContinuation
                | InjectedPromptClass::TaskNotificationEvent
                | InjectedPromptClass::SubagentNotificationEvent
        )
    }

    pub fn is_subagent_notification_event(self) -> bool {
        matches!(self, InjectedPromptClass::SubagentNotificationEvent)
    }
}

pub fn injected_prompt_suppresses_user_turn_lifecycle(
    injected_class: InjectedPromptClass,
    slash_command_kind: Option<&str>,
) -> bool {
    if injected_class.suppresses_user_turn_lifecycle() {
        return true;
    }
    matches!(injected_class, InjectedPromptClass::SlashCommandControl)
        && slash_command_kind.is_some_and(
            crate::services::tui_prompt_control::is_session_resetting_slash_command_kind,
        )
}

pub fn classify_injected_prompt(prompt: &str) -> InjectedPromptClass {
    if subagent_notification_card::is_subagent_notification(prompt) {
        InjectedPromptClass::SubagentNotificationEvent
    } else if is_system_continuation_prompt(prompt) {
        InjectedPromptClass::SystemContinuation
    } else if is_task_notification_prompt(prompt) {
        InjectedPromptClass::TaskNotificationEvent
    } else if is_slash_command_control_prompt(prompt) {
        InjectedPromptClass::SlashCommandControl
    } else {
        InjectedPromptClass::HumanTuiDirect
    }
}

pub(super) fn is_agent_message_prompt(prompt: &str) -> bool {
    starts_with_xmlish_tag(prompt, "agent-message")
}

pub fn classify_injected_prompt_with_origin(
    prompt: &str,
    scheduled_fire: bool,
) -> InjectedPromptClass {
    match classify_injected_prompt(prompt) {
        InjectedPromptClass::HumanTuiDirect if scheduled_fire => {
            InjectedPromptClass::ScheduledPrompt
        }
        class => class,
    }
}

pub(in crate::services::discord) fn is_slash_command_control_prompt(prompt: &str) -> bool {
    let (normalized, peeled_caveat) = normalize_local_control_prompt(prompt);
    if peeled_caveat && normalized.is_empty() {
        return true;
    }
    if normalized.starts_with("<command-message>")
        || normalized.starts_with("<command-name>")
        || starts_with_compacted_local_command_stdout(&normalized)
        || starts_with_complete_local_command_stdout(&normalized)
        || normalized.starts_with("/loop ")
    {
        return true;
    }
    if let Some(rest) = normalized.strip_prefix("/compact") {
        return rest.is_empty() || rest.starts_with(char::is_whitespace);
    }
    false
}

fn starts_with_complete_local_command_stdout(normalized: &str) -> bool {
    normalized
        .strip_prefix(LOCAL_COMMAND_STDOUT_OPEN)
        .is_some_and(|rest| rest.trim_end().ends_with(LOCAL_COMMAND_STDOUT_CLOSE))
}

fn starts_with_compacted_local_command_stdout(normalized: &str) -> bool {
    if !normalized.starts_with(COMPACTED_LOCAL_COMMAND_STDOUT_PREFIX) {
        return false;
    }
    let trimmed = normalized.trim_end();
    if trimmed.contains(LOCAL_COMMAND_STDOUT_CLOSE) {
        return trimmed.ends_with(LOCAL_COMMAND_STDOUT_CLOSE);
    }
    !trimmed.contains('\r') && !trimmed.contains('\n')
}

pub(in crate::services::discord) fn is_task_notification_prompt(prompt: &str) -> bool {
    is_start_anchored_task_notification(prompt)
}

pub fn is_start_anchored_task_notification(prompt: &str) -> bool {
    let normalized = normalized_start_anchored_injection(prompt);
    starts_with_xmlish_tag(&normalized, "task-notification")
}

fn normalized_start_anchored_injection(prompt: &str) -> String {
    let normalized = strip_terminal_controls(prompt);
    let normalized = normalized.trim_start();
    let normalized = strip_leading_injection_wrapper(normalized);
    normalized.trim_start().to_string()
}

pub(in crate::services::discord) fn is_system_continuation_prompt(prompt: &str) -> bool {
    let normalized = strip_terminal_controls(prompt);
    let normalized = normalized.trim_start();
    let normalized = strip_leading_injection_wrapper(normalized);
    let normalized = normalized.trim_start();
    const SYSTEM_CONTINUATION_OPENINGS: &[&str] = &[
        "This session is being continued from a previous conversation",
        "Please continue the conversation from where we left it off",
    ];
    SYSTEM_CONTINUATION_OPENINGS
        .iter()
        .any(|opening| normalized.starts_with(opening))
        || is_provider_session_reuse_marker(normalized)
}

fn is_provider_session_reuse_marker(normalized: &str) -> bool {
    const RESUMED_THREAD_PROLOGUE: &str = "The prior authoritative Discord, role, and tool \
         instructions already present in this Codex thread still apply. Treat only this turn's \
         user request, reply context, uploaded files, and memory recall below as new actionable \
         input.";
    const FRESH_FORK_PROLOGUE: &str = "The prior authoritative Discord, role, and tool \
         instructions already issued to this role in the current dcserver lifetime still apply. \
         Treat only this turn's user request, reply context, uploaded files, and memory recall \
         below as new actionable input.";

    let Some(rest) = normalized.strip_prefix("[Provider Session Reuse]") else {
        return false;
    };
    let rest = rest.trim_start();
    provider_reuse_prologue_has_prompt_tail(rest, RESUMED_THREAD_PROLOGUE)
        || provider_reuse_prologue_has_prompt_tail(rest, FRESH_FORK_PROLOGUE)
}

fn provider_reuse_prologue_has_prompt_tail(rest: &str, prologue: &str) -> bool {
    rest.strip_prefix(prologue)
        .is_some_and(|tail| tail.starts_with("\n\n"))
}

pub(in crate::services::discord) fn strip_leading_injection_wrapper(text: &str) -> &str {
    crate::services::tui_prompt_control::strip_leading_injection_wrapper(text)
}

pub fn format_ssh_direct_prompt_notification(
    _provider: &str,
    _tmux_session_name: &str,
    prompt: &str,
) -> String {
    raw_prompt_notice("-# ⌨️ tui direct input", prompt)
}

fn raw_prompt_notice(header: &str, prompt: &str) -> String {
    let prompt = normalize_line_separators(&strip_terminal_controls(prompt));
    crate::domain::message_split::bounded_raw_code_block_notice(header, &prompt)
}

pub fn format_direct_prompt_notification(
    class: InjectedPromptClass,
    provider: &str,
    tmux_session_name: &str,
    prompt: &str,
) -> String {
    match class {
        InjectedPromptClass::ScheduledPrompt => raw_prompt_notice("-# ⏰ scheduled prompt", prompt),
        _ => format_ssh_direct_prompt_notification(provider, tmux_session_name, prompt),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn format_subagent_notification_card(tmux_session_name: &str, prompt: &str) -> String {
    subagent_notification_card::format_subagent_notification_card(Some(tmux_session_name), prompt)
}

pub fn slash_command_control_kind(prompt: &str) -> String {
    let (normalized, _peeled_caveat) = normalize_local_control_prompt(prompt);
    if starts_with_compacted_local_command_stdout(&normalized) {
        return "/compact".to_string();
    }
    if starts_with_complete_local_command_stdout(&normalized) {
        return "local-command-stdout".to_string();
    }
    if let Some(name) = first_xml_tag_token(&normalized, "command-name") {
        return name;
    }
    if let Some(name) = first_xml_tag_token(&normalized, "command-message") {
        return name;
    }
    if normalized.starts_with("/loop ") || normalized.starts_with("/loop\t") {
        return "/loop".to_string();
    }
    if let Some(rest) = normalized.strip_prefix("/compact") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return "/compact".to_string();
        }
    }
    if normalized.starts_with('/') {
        let name = normalized.split_whitespace().next().unwrap_or("");
        if name.len() > 1 {
            return name.to_string();
        }
    }
    "slash".to_string()
}

fn first_xml_tag_token(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let after = text.split_once(&open)?.1;
    let (body, _) = after.split_once(&close)?;
    let token = body.split_whitespace().next()?.trim();
    (!token.is_empty()).then(|| token.to_string())
}

pub fn format_slash_command_control_note(
    tmux_session_name: &str,
    kind: &str,
    raw_prompt: &str,
) -> String {
    let (icon, label) = match kind {
        "/loop" => ("🔁", "자동 점검(/loop)"),
        "/compact" => ("🧹", "컨텍스트 정리(/compact)"),
        "/clear" => ("⚙️", "대화 맥락을 초기화하는 /clear 명령을 감지했습니다."),
        _ => ("⚙️", "머신 슬래시 명령"),
    };
    let header = format!("{label} (tmux: {tmux_session_name}) — 시스템 주입 (활성 턴 아님)");
    let body = match kind {
        "/loop" => extract_loop_body(raw_prompt),
        "local-command-stdout" => extract_local_command_stdout_body(raw_prompt),
        _ => None,
    };
    let content = match body.filter(|body| !body.trim().is_empty()) {
        Some(body) => format!("{header}: {body}"),
        None => header,
    };
    super::super::session_notice::subtext(icon, &content)
}

pub(in crate::services::discord) fn extract_loop_body(prompt: &str) -> Option<String> {
    let normalized = strip_terminal_controls(prompt);
    let normalized = normalized.trim_start();
    let normalized = strip_leading_injection_wrapper(normalized);
    let normalized = normalized.trim_start();
    if let Some(start) = normalized.find("<command-args>") {
        let after = &normalized[start + "<command-args>".len()..];
        if let Some((body, _rest)) = after.split_once("</command-args>") {
            let body = body.trim();
            if !body.is_empty() {
                return Some(body.to_string());
            }
        }
    }
    for prefix in ["/loop ", "/loop\t"] {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            let body = rest.trim();
            if !body.is_empty() {
                return Some(body.to_string());
            }
        }
    }
    None
}

pub fn format_slash_command_output_notice(command: &str, raw_prompt: &str) -> Option<String> {
    let name = command.strip_prefix('/')?;
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.'));
    let body = local_command_stdout_inner(raw_prompt)?;
    let body = body.trim();
    (plain && !body.is_empty()).then(|| raw_prompt_notice(&format!("-# ⚙️ {command}"), body))
}

pub fn is_local_command_output_row(prompt: &str) -> bool {
    local_command_stdout_inner(prompt).is_some()
}

fn local_command_stdout_inner(prompt: &str) -> Option<String> {
    let (normalized, _peeled_caveat) = normalize_local_control_prompt(prompt);
    let rest = normalized.strip_prefix(LOCAL_COMMAND_STDOUT_OPEN)?;
    let rest = rest.trim_end();
    if !rest.ends_with(LOCAL_COMMAND_STDOUT_CLOSE) {
        return None;
    }
    Some(rest[..rest.len() - LOCAL_COMMAND_STDOUT_CLOSE.len()].to_string())
}

fn extract_local_command_stdout_body(prompt: &str) -> Option<String> {
    let body = local_command_stdout_inner(prompt)?;
    let body = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!body.is_empty()).then_some(body)
}

pub fn format_system_continuation_note(tmux_session_name: &str, _prompt: &str) -> String {
    super::super::session_notice::subtext(
        "🧩",
        &format!("Session continued (compact/resume) · tmux: {tmux_session_name}"),
    )
}

#[cfg(test)]
mod session_resetting_lifecycle_tests {
    use super::*;

    const CLEAR_ECHO: &str = "<command-name>/clear</command-name>";

    #[test]
    fn slash_control_uses_one_prompt_normalizer() {
        use InjectedPromptClass::{HumanTuiDirect, SlashCommandControl};

        let caveat = "<local-command-caveat>local command echo</local-command-caveat>";
        let wrapped_output = format!(
            "\x1b[1m터미널에 직접 주입된 입력\x1b[0m\n```text\n{caveat}\n\
             <local-command-stdout>done</local-command-stdout>\n```"
        );
        for (prompt, expected) in [
            (wrapped_output.as_str(), SlashCommandControl),
            (caveat, SlashCommandControl),
            (
                &format!("<local-command-caveat>\n{CLEAR_ECHO}"),
                HumanTuiDirect,
            ),
            (&format!("Explain {caveat}\n{CLEAR_ECHO}"), HumanTuiDirect),
            (&format!("{caveat}\n{caveat}\n{CLEAR_ECHO}"), HumanTuiDirect),
        ] {
            assert_eq!(classify_injected_prompt(prompt), expected, "{prompt:?}");
        }
        assert_eq!(
            slash_command_control_kind(&wrapped_output),
            "local-command-stdout"
        );
        assert!(is_local_command_output_row(&wrapped_output));

        let normalizer_count = [
            include_str!("injected_prompt_policy.rs"),
            include_str!("../../tui_prompt_control.rs"),
        ]
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| line.split_once("fn "))
        .filter(|(_, signature)| {
            signature.starts_with("normalize_local_control_prompt(")
                || signature.starts_with("normalize_slash_command_control_prompt(")
        })
        .count();
        assert_eq!(
            normalizer_count, 1,
            "shared slash-control prompt normalizer"
        );
    }

    #[test]
    fn clear_suppresses_the_active_turn_lifecycle_it_already_says_it_is_not() {
        let class = classify_injected_prompt(CLEAR_ECHO);
        assert_eq!(
            class,
            InjectedPromptClass::SlashCommandControl,
            "`/clear` is still a machine slash control"
        );
        assert_eq!(
            slash_command_control_kind(CLEAR_ECHO),
            "/clear",
            "the lifecycle gate keys off this kind"
        );
        assert!(
            !class.suppresses_user_turn_lifecycle(),
            "the kind-blind predicate still says 'full active turn' — which is the \
             bug; only the kind-aware gate may override it"
        );
        assert!(
            injected_prompt_suppresses_user_turn_lifecycle(class, Some("/clear")),
            "`/clear` rotates the session, so an inflight created for it is pinned \
             to a transcript that can never grow again and would wedge the channel"
        );
        let note =
            format_slash_command_control_note("AgentDesk-claude-adk-cc", "/clear", CLEAR_ECHO);
        assert!(note.contains("활성 턴 아님"), "{note}");
        assert!(
            note.contains("대화 맥락을 초기화하는 /clear 명령을 감지했습니다."),
            "{note}"
        );
    }

    #[test]
    fn a_bare_clear_without_the_command_envelope_bypasses_the_gate() {
        let bare = classify_injected_prompt("/clear");
        assert_eq!(
            bare,
            InjectedPromptClass::HumanTuiDirect,
            "an un-enveloped `/clear` is not recognised as a machine slash control"
        );
        assert_eq!(
            slash_command_control_kind("/clear"),
            "/clear",
            "the KIND extractor is envelope-independent — so the bypass is not \
             here, and reading the kind alone would suggest the gate applies"
        );
        assert!(
            !injected_prompt_suppresses_user_turn_lifecycle(bare, Some("/clear")),
            "even handed the kind explicitly, a HumanTuiDirect prompt keeps its \
             full lifecycle — so a bare `/clear` would still create the inflight \
             that #5188 removed. The gate protects the ENVELOPED form only"
        );

        assert!(
            injected_prompt_suppresses_user_turn_lifecycle(
                classify_injected_prompt(CLEAR_ECHO),
                Some("/clear"),
            ),
            "the enveloped machine echo is the shape this gate is written for"
        );
    }

    #[test]
    fn output_producing_slash_controls_keep_their_active_turn() {
        for (prompt, kind) in [
            ("/loop check the deploy", "/loop"),
            ("/compact", "/compact"),
            ("<command-name>/model</command-name>", "/model"),
        ] {
            let class = classify_injected_prompt(prompt);
            assert_eq!(
                class,
                InjectedPromptClass::SlashCommandControl,
                "{prompt} classification changed"
            );
            assert!(
                !injected_prompt_suppresses_user_turn_lifecycle(class, Some(kind)),
                "{kind} still owns a full active turn; suppressing it would drop its \
                 assistant output on the floor"
            );
        }
    }

    #[test]
    fn human_and_passive_classes_are_unaffected_by_the_kind_aware_gate() {
        let human = classify_injected_prompt("please fix the build");
        assert!(!injected_prompt_suppresses_user_turn_lifecycle(human, None));
        assert!(
            !injected_prompt_suppresses_user_turn_lifecycle(human, Some("/clear")),
            "a human prompt must never be suppressed just because a kind was passed"
        );

        let continuation = classify_injected_prompt(
            "This session is being continued from a previous conversation",
        );
        assert!(
            injected_prompt_suppresses_user_turn_lifecycle(continuation, None),
            "pre-existing passive suppression is preserved"
        );
    }
}
