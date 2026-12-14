//! Reads the bottom of a Codex TUI capture: the composer above the status row, the queue Codex
//! shows for inputs it holds until the turn ends, and the screens that hide the composer.

use crate::services::codex_tui::input::{
    composer_content, composer_status, strip_ansi_escape_sequences,
};
pub use composer_content::Composer;

/// Headers Codex puts over inputs it holds until the running turn ends.
const QUEUE_HEADERS: &[&str] = &[
    "• Queued follow-up inputs",
    "• Messages to be submitted at end of turn",
    "Messages to be submitted after next tool call",
    "• Messages to be submitted after next tool call",
];

pub struct Screen {
    /// A Codex modal or a screen that hides the composer.
    pub modal: bool,
    pub queued: bool,
    pub composer: Composer,
    /// Image rows above the textarea, which an Enter submits along with the text.
    pub attachments: bool,
}

pub fn read(capture: &str) -> Screen {
    let raw: Vec<&str> = capture.lines().collect();
    let plain: Vec<String> = raw
        .iter()
        .map(|line| strip_ansi_escape_sequences(line))
        .collect();
    let modal = composer_status::overlay_or_interactive(&plain);
    let (composer, attachments) = composer_content::append_composer(&raw, &plain);
    let queued = plain.iter().any(|line| {
        QUEUE_HEADERS
            .iter()
            .any(|header| line.trim().starts_with(header))
    });
    Screen {
        modal,
        queued,
        composer,
        attachments,
    }
}

/// Owned delivery ignores editor contents, but Enter must still mean prompt submission.
pub fn delivery_veto(capture: &str) -> Option<super::Veto> {
    let plain = strip_ansi_escape_sequences(capture);
    composer_status::owned_modal(&plain, composer_content::submission_composer_start(&plain))
        .then_some(super::Veto::Modal)
}

pub fn draft_may_be_present(capture: &str) -> bool {
    let body = composer_content::submission_draft_in_pane(capture).or_else(|| {
        match read(capture).composer {
            Composer::Empty => Some(String::new()),
            Composer::Text(body) => Some(body),
            Composer::Unread => None,
        }
    });
    let (draft_branch, notify) = match body {
        Some(body) if body.trim().is_empty() => ("empty", false),
        Some(body) if composer_content::current_body_is_dim(capture, &body) => {
            ("dim_placeholder", false)
        }
        Some(_) => ("readable_text", true),
        None => ("unread", false),
    };
    if notify || draft_branch == "unread" {
        log_draft_notice_decision(draft_branch, notify);
    }
    notify
}

fn log_draft_notice_decision(draft_branch: &str, notify: bool) {
    use tracing::{Event, Level, Metadata, callsite, field, metadata};

    static CALLSITE: callsite::DefaultCallsite = callsite::DefaultCallsite::new(&METADATA);
    static METADATA: Metadata<'static> = Metadata::new(
        "codex_draft_notice_decision",
        "agentdesk::services::codex_tui::draft_notice",
        Level::INFO,
        None,
        None,
        None,
        field::FieldSet::new(
            &["message", "draft_branch", "notify"],
            callsite::Identifier(&CALLSITE),
        ),
        metadata::Kind::EVENT,
    );
    let _ = CALLSITE.register();
    tracing::dispatcher::get_default(|dispatch| {
        if dispatch.enabled(&METADATA) {
            let message = "Codex draft notice decision";
            let values: [Option<&dyn field::Value>; 3] =
                [Some(&message), Some(&draft_branch), Some(&notify)];
            let fields = METADATA.fields().value_set_all(&values);
            dispatch.event(&Event::new(&METADATA, &fields));
        }
    });
}

/// Unknown editor semantics never turn a displayed draft into a proven append position.
pub(crate) fn append_veto(capture: &str, shown: &Screen) -> Option<super::Veto> {
    use super::Veto;
    let plain = strip_ansi_escape_sequences(capture);
    let rows: Vec<_> = plain.lines().collect();
    let top = rows.iter().rposition(|row| row.starts_with('›'));
    let draft = top.map(|top| rows[top..].join("\n")).unwrap_or_default();
    if draft.trim_start_matches('›').trim_start().starts_with('/') {
        return Some(Veto::DraftCommandUnproven);
    }
    if draft
        .lines()
        .any(|row| row.trim_start_matches('›').trim_start().starts_with('>'))
    {
        return Some(Veto::DraftPasteTransformUnproven);
    }
    if top.is_some_and(|top| {
        rows[top..]
            .iter()
            .take_while(|row| !row.trim().is_empty())
            .count()
            > composer_content::MAX_COMPOSER_ROWS
    }) {
        return Some(Veto::DraftNotFullyVisible);
    }
    if draft.contains("[Pasted") || draft.contains("<pasted_content") {
        return Some(Veto::DraftPlaceholderUnproven);
    }
    // Selection absence and cursor coordinates alone do not establish default editor semantics.
    if capture
        .lines()
        .skip(top.unwrap_or(0))
        .any(|row| row.contains("[7m") || row.contains(";7m"))
    {
        return Some(Veto::DraftSelectionUnproven);
    }
    match &shown.composer {
        Composer::Unread => Some(Veto::ComposerUnread),
        Composer::Empty if shown.attachments => Some(Veto::DraftImagePositionUnproven),
        Composer::Text(_) => Some(Veto::DraftNavigationUnproven),
        Composer::Empty => None,
    }
}

#[cfg(test)]
#[path = "draft_notice_tests.rs"]
mod draft_notice_tests;
