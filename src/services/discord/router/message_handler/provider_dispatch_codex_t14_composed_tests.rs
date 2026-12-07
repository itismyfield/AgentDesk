use super::*;
use crate::services::discord::tui_prompt_relay::{self, relay_e2e::discord_mock};
use crate::services::discord::{self, inflight};
use crate::services::tui_prompt_dedupe::{self as dedupe, hosted_source};
use poise::serenity_prelude::ChannelId;

struct AbortServer(tokio::task::AbortHandle);
impl Drop for AbortServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[path = "provider_dispatch_codex_t14_actual_tests.rs"]
mod real_tests;
