#![cfg(unix)]

use super::{IntakeOrigin, IntakeSubmission};
use crate::services::codex_tui::canary::CANARY_CHANNEL;
use crate::services::discord::router::TurnKind;
use crate::services::discord::router::message_handler::IntakeRequest;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover;
use crate::services::tui_o::writer::host;
use poise::serenity_prelude as serenity;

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

