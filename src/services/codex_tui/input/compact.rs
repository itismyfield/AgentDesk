use crate::services::claude_tui::input::compact::{Outcome, Target};

use super::{composer_content, composer_status, strip_ansi_escape_sequences};
use crate::services::claude_tui::host_input::PROMPT_INPUT_BEFORE_ENTER_SETTLE;
use crate::services::session_host::{HerdrMutation, HerdrTarget, HostError, HostKey, HostMutation};

const COMMAND: &str = "/compact";
const UNREADY: &str = "현재 Codex 입력창이 비어 있고 안전한지 확인하지 못했습니다";
const CHANGED: &str = "채널의 현재 Codex 실행을 확인하지 못했습니다";
const PARTIAL: &str = "Codex /compact 입력 상태를 확인하지 못해 추가 입력을 중단했습니다";

pub fn send(target: &Target, logical: &str, channel: u64, current: &dyn Fn() -> bool) -> Outcome {
    if !current() {
        return refused(CHANGED);
    }
    super::try_with_composer_mutation_lock(logical, || match target {
        Target::Herdr(pane) => send_herdr(pane, current),
        Target::Tmux { pin, nonce } => tmux::send(logical, channel, pin, nonce, current),
    })
    .unwrap_or_else(|| refused(UNREADY))
}

fn refused(detail: &str) -> Outcome {
    Outcome::Refused(detail.into())
}

fn partial() -> Outcome {
    Outcome::Indeterminate(PARTIAL.into())
}

fn composer_matches(screen: &str, entered: bool) -> bool {
    let plain = strip_ansi_escape_sequences(screen);
    let modal = if entered {
        composer_content::submission_modal_in_pane(&plain)
            || composer_status::non_completion_overlay(&plain)
    } else {
        composer_content::owned_modal(&plain)
    };
    if modal
        || composer_content::submission_busy_in_pane(&plain)
        || composer_content::pane_has_codex_active_turn_in_pane(&plain)
        || composer_status::pane_shows_codex_interactive_modal(&plain)
    {
        return false;
    }
    let shown = crate::services::codex_tui::busy_inject::screen::read(screen);
    if shown.queued || shown.attachments {
        return false;
    }
    let rows: Vec<_> = plain.lines().map(str::trim_end).collect();
    let Some((footer, status)) =
        composer_status::composer_footer(rows.iter().copied().enumerate().rev())
    else {
        return false;
    };
    let Some(draft) = rows[..footer].iter().rposition(|row| !row.is_empty()) else {
        return false;
    };
    if !rows[draft].starts_with('›') || footer - draft < 2 {
        return false;
    }
    let default_layout = default_footer(status, entered) && footer - draft <= 9;
    let recognized = composer_status::line_is_codex_fast_context_status(status)
        || composer_status::line_is_codex_compact_status_line(status);
    if !(default_layout || recognized)
        || composer_status::guarded_modal(&plain, Some(draft))
        || composer_content::pane_has_codex_active_turn_in_pane(&rows[..draft].join("\n"))
    {
        return false;
    }
    if entered {
        return rows[draft] == "› /compact"
            && screen
                .lines()
                .nth(draft)
                .is_some_and(|raw| !composer_status::compact_body_is_fully_dim(raw))
            && selected_compact(&rows, draft);
    }
    let empty = rows[draft] == "›"
        || (matches!(
            rows[draft],
            "› Ask Codex to do anything" | "› Use /skills to list available skills"
        ) && screen
            .lines()
            .nth(draft)
            .is_some_and(composer_status::compact_body_is_fully_dim));
    empty
        && (draft == 0 || rows[draft - 1].is_empty())
        && !attached_above(&rows[..draft])
        && (default_layout || composer_content::submission(screen, &plain).ready)
}

fn default_footer(status: &str, entered: bool) -> bool {
    let Some(prefix) = status.trim().strip_suffix("% context left") else {
        return false;
    };
    let percent = if entered {
        prefix
    } else {
        let Some(percent) = prefix.strip_prefix("? for shortcuts  ") else {
            return false;
        };
        percent.trim_start_matches(' ')
    };
    !percent.is_empty()
        && percent.bytes().all(|b| b.is_ascii_digit())
        && percent.parse::<u8>().is_ok_and(|value| value <= 100)
}

fn attached_above(rows: &[&str]) -> bool {
    rows.iter()
        .rev()
        .find(|row| !row.is_empty())
        .is_some_and(|row| row.trim_start().starts_with("[Image #"))
}

fn selected_compact(rows: &[&str], draft: usize) -> bool {
    if draft < 2 || !rows[draft - 1].is_empty() {
        return false;
    }
    let popup = &rows[..draft - 1];
    let start = popup
        .iter()
        .rposition(|line| line.is_empty())
        .map_or(0, |at| at + 1);
    let Some((selected, wrapped)) = popup[start..].split_first() else {
        return false;
    };
    let Some(description) = selected
        .strip_prefix("› /compact ")
        .filter(|line| !line.trim().is_empty())
    else {
        return false;
    };
    !attached_above(&popup[..start])
        && wrapped.iter().all(|line| line.starts_with("  "))
        && std::iter::once(description)
            .chain(wrapped.iter().copied())
            .flat_map(str::split_whitespace)
            .eq("summarize conversation to prevent hitting the context limit".split_whitespace())
}

fn send_herdr(pane: &HerdrTarget, current: &dyn Fn() -> bool) -> Outcome {
    if !pane
        .capture_ansi(-80)
        .is_some_and(|screen| composer_matches(&screen, false))
    {
        return refused(UNREADY);
    }
    if !current() || pane.pin(HerdrMutation::Input).is_err() {
        return refused(CHANGED);
    }
    let writes = pane.writes_sent() + 1;
    if !current() {
        pane.discard_pin();
        return refused(CHANGED);
    }
    match pane.send_paste(COMMAND) {
        Ok(HostMutation::Confirmed) => {}
        Ok(HostMutation::Refused(_)) | Err(HostError::Transport(_)) => {
            return refused(CHANGED);
        }
        _ => return partial(),
    }
    std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
    if !pane
        .capture_ansi(-80)
        .is_some_and(|screen| composer_matches(&screen, true))
        || !current()
        || pane.pin_after_write(writes).is_err()
    {
        return partial();
    }
    if !current() {
        pane.discard_pin();
        return partial();
    }
    match pane.send_keys(&[HostKey::Enter]) {
        Ok(HostMutation::Confirmed) => Outcome::Sent,
        _ => partial(),
    }
}

mod tmux {
    use super::*;
    use crate::services::platform::tmux::session_identity::require_managed;
    use crate::services::session_host::{
        AuthorizedHostTarget, InteractiveSessionHost, KeyOutcome, PinnedInput, SubmitPayload,
        TmuxHost,
    };
    use crate::services::tui_input::submission_tmux::{SubmissionTmux, guarded::PaneIdentity};
    use crate::services::tui_input::writer_lease;
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, execution_context, observe_spawn_nonce_marker, stable_host_identity,
    };

    pub(super) fn send(
        logical: &str,
        channel: u64,
        pin: &PaneIdentity,
        nonce: &SpawnNonceMarker,
        current: &dyn Fn() -> bool,
    ) -> Outcome {
        let SpawnNonceMarker::Known(id) = nonce else {
            return refused(CHANGED);
        };
        let admits = || {
            execution_context("codex", id).is_ok_and(|ctx| {
                ctx.channel_id == Some(channel)
                    && ctx.tmux_session == logical
                    && ctx.owner_runtime_root
                        == crate::services::session_host::current_tmux_owner_marker()
                    && ctx.host.is_some()
                    && ctx.host == stable_host_identity()
            }) && observe_spawn_nonce_marker(logical) == *nonce
                && require_managed(logical).is_ok()
                && writer_lease::admits("tmux", logical).is_ok()
                && current()
        };
        if !admits() {
            return refused(CHANGED);
        }
        let Ok(pane) = SubmissionTmux.pin_guarded(logical) else {
            return refused(UNREADY);
        };
        if pane.identity() != *pin {
            return refused(CHANGED);
        }
        let buffer = format!("agentdesk-codex-compact-{}", uuid::Uuid::new_v4());
        let scratch = Scratch(&buffer);
        let loaded = AuthorizedHostTarget::submission(logical)
            .submit_plan(SubmitPayload::LoadText {
                buffer: scratch.0,
                text: COMMAND,
            })
            .is_ok_and(|out| out.status.success() && out.stderr.is_empty());
        if !loaded {
            return refused(UNREADY);
        }
        if !pane
            .capture_draft()
            .is_some_and(|screen| composer_matches(&screen, false))
        {
            return refused(UNREADY);
        }
        let write = |input| {
            TmuxHost
                .submit(
                    AuthorizedHostTarget::submission(logical),
                    SubmitPayload::PinnedControl { input, pin },
                )
                .into_key()
        };
        if !admits() {
            return refused(CHANGED);
        }
        match write(PinnedInput::Paste { buffer: scratch.0 }) {
            KeyOutcome::Applied => {}
            KeyOutcome::Held => return refused(CHANGED),
            KeyOutcome::Failed => return partial(),
        }
        std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
        if !pane
            .capture_draft()
            .is_some_and(|screen| composer_matches(&screen, true))
            || !admits()
        {
            return partial();
        }
        match write(PinnedInput::Enter) {
            KeyOutcome::Applied => Outcome::Sent,
            _ => partial(),
        }
    }

    struct Scratch<'a>(&'a str);

    impl Drop for Scratch<'_> {
        fn drop(&mut self) {
            let _ = TmuxHost.run_submission(&["delete-buffer", "-b", self.0]);
        }
    }
}
