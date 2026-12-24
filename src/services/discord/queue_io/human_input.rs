//! Request and dedupe ledger shared by the human-input paths.

use poise::serenity_prelude::{ChannelId, MessageId};

use crate::services::codex_tui::busy_inject as codex_inject;
use crate::services::provider::ProviderKind;

pub struct HumanInputRequest {
    pub channel_id: ChannelId,
    pub provider: ProviderKind,
    pub text: String,
    pub author_id: u64,
    pub source: String,
    pub metadata: Option<serde_json::Value>,
    pub channel_name_hint: Option<String>,
}

/// Tells the dedupe observers the nonce is this Discord message, aimed at the target turn.
pub struct CodexLedger<'a> {
    pub session: &'a str,
    pub nonce: &'a str,
    pub target_turn: &'a str,
    pub message: Option<MessageId>,
}

impl codex_inject::Ledger for CodexLedger<'_> {
    fn register(&self) -> bool {
        let message = self.message.map(MessageId::get);
        let register = crate::services::tui_prompt_dedupe::register_injected_steer;
        register("codex", self.session, self.nonce, self.target_turn, message)
    }

    fn withdraw(&self) {
        let withdraw = crate::services::tui_prompt_dedupe::withdraw_injected_steer;
        withdraw("codex", self.session, self.nonce);
    }
    fn message_id(&self) -> Option<u64> {
        self.message.map(MessageId::get)
    }
    fn admitted(&self) {
        self.withdraw();
    }
}
