#![cfg(unix)]

use super::{IntakeAdmission, IntakeOrigin, IntakeSubmission, admit_text_intake};
use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
use crate::services::codex::CodexSourceMode;
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::discord::commands::control::codex_clear_relaunch_tests::CanaryFixture;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::absent_launch_tests::{auxiliary_tests, custody_tests};
use crate::services::discord::router::TurnKind;
use crate::services::discord::router::message_handler::{IntakeDeps, IntakeRequest};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::{self, intake_route, test_override};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::host::{self, HostParts, test_io::TestHost};
use crate::services::tui_prompt_dedupe as dedupe;
use chrono::Utc;
use futures::FutureExt;
use poise::serenity_prelude as serenity;
use std::sync::Arc;
use std::time::Duration;

impl IntakeSubmission {
    pub(in crate::services::discord) fn text_for_tests(
        provider: ProviderKind,
        request: IntakeRequest,
        origin: IntakeOrigin,
    ) -> Self {
        Self {
            provider,
            request,
            origin,
            preserve_on_cancel: false,
            has_nonportable_uploads: false,
            attachments: Vec::new(),
            owner: None,
            preloaded_uploads: Vec::new(),
        }
    }
}

fn input() -> IntakeSubmission {
    let message = serenity::MessageId::new(CANARY_CHANNEL + 7163);
    IntakeSubmission {
        provider: ProviderKind::Codex,
        request: IntakeRequest {
            intake_outbox_id: None,
            channel_id: serenity::ChannelId::new(CANARY_CHANNEL),
            user_msg_id: message,
            source_message_ids: vec![message],
            busy_followup_retry_user_msg_id: message,
            request_owner: serenity::UserId::new(7163),
            request_owner_name: "initial-fresh-owner".into(),
            user_text: "preserved first input before the writer resumes".into(),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: Some(false),
            turn_kind: TurnKind::Foreground,
            preserve_on_cancel: false,
        },
        origin: IntakeOrigin::LiveMessage,
        preserve_on_cancel: false,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    }
}

