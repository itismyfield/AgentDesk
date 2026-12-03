use super::*;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::queue_io::cancel_backstop_test_support as counted;
use crate::services::discord::queue_io::input_owner::drive::claim_turn;
use crate::services::turn_orchestrator::QueuePersistenceContext;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[path = "handoff_retry_tests.rs"]
mod handoff_retry;

struct Scope(ChannelId);
impl Drop for Scope {
    fn drop(&mut self) {
        counted::set_owner_wake_for_tests(self.0, None);
        *FACTS.lock().unwrap() = None;
    }
}
