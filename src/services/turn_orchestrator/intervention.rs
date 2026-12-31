use std::time::Instant;

use crate::domain::ids::{MessageId, UserId};

use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

use super::{QueuedRoute, SourceMessageQueuedGeneration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterventionMode {
    Soft,
}

#[derive(Clone, Debug)]
pub struct SourceMessageTextSegment {
    pub message_id: MessageId,
    pub text: String,
}

impl SourceMessageTextSegment {
    pub fn new(message_id: MessageId, text: impl Into<String>) -> Self {
        Self {
            message_id,
            text: text.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Intervention {
    pub author_id: UserId,
    pub author_is_bot: bool,
    pub message_id: MessageId,
    pub queued_generation: u64,
    pub source_message_ids: Vec<MessageId>,
    pub source_message_queued_generations: Vec<SourceMessageQueuedGeneration>,
    pub source_text_segments: Vec<SourceMessageTextSegment>,
    pub text: String,
    pub mode: InterventionMode,
    pub created_at: Instant,
    pub reply_context: Option<String>,
    pub has_reply_boundary: bool,
    pub merge_consecutive: bool,
    pub pending_uploads: PendingUploads,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SOURCE_CLOCK_SAMPLE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl Intervention {
    pub fn with_verified_human_origin(mut self, verified: bool) -> Self {
        if verified
            && !self.author_is_bot
            && crate::services::tui_input::input_key::is_real_discord_message_id_value(
                self.message_id.get(),
            )
            && self.source_message_ids.as_slice() == [self.message_id]
            && let [source] = self.source_message_queued_generations.as_mut_slice()
            && source.message_id == self.message_id
            && source.origin.is_none()
            && source.origin_id.is_none()
        {
            source.verified_human = true;
        }
        self
    }

    pub fn verified_human_origin(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        !self.author_is_bot
            && self.source_message_ids.contains(&self.message_id)
            && self.source_message_ids.len() == self.source_message_queued_generations.len()
            && self
                .source_message_ids
                .iter()
                .zip(&self.source_message_queued_generations)
                .all(|(id, source)| {
                    *id == source.message_id
                        && seen.insert(*id)
                        && crate::services::tui_input::input_key::is_real_discord_message_id_value(
                            id.get(),
                        )
                        && source.verified_human
                        && source.origin.is_none()
                        && source.origin_id.is_none()
                })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn source_clock_sample_hook_for_tests(hook: impl FnOnce() + 'static) {
        SOURCE_CLOCK_SAMPLE_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub fn queued_route(&self) -> Option<QueuedRoute> {
        self.source_message_queued_generations
            .iter()
            .find_map(|source| source.route)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_route(mut self, route: QueuedRoute) -> Self {
        if self.source_message_queued_generations.is_empty() {
            self.source_message_queued_generations = self.source_message_queued_generations();
        }
        for source in &mut self.source_message_queued_generations {
            source.route = Some(route);
        }
        self
    }

    pub(crate) fn merges_with(&self, incoming: &Intervention) -> bool {
        self.merge_consecutive
            && incoming.merge_consecutive
            && self.author_id == incoming.author_id
            && !self.has_reply_boundary
            && !incoming.has_reply_boundary
            && match (self.queued_route(), incoming.queued_route()) {
                (Some(held), Some(arrived)) => held == arrived,
                _ => true,
            }
    }

    pub fn preserve_on_cancel(&self) -> bool {
        self.source_message_queued_generations
            .iter()
            .any(|source| source.preserve_on_cancel)
    }

    pub(super) fn source_ids(&self) -> &[MessageId] {
        match self.source_message_ids.as_slice() {
            [] => std::slice::from_ref(&self.message_id),
            ids => ids,
        }
    }

    pub fn source_message_queued_generations(&self) -> Vec<SourceMessageQueuedGeneration> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = SOURCE_CLOCK_SAMPLE_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        let ids = self.source_ids();
        let new_owner = |&id| SourceMessageQueuedGeneration::new(id, self.queued_generation);
        if self.source_message_queued_generations.is_empty() {
            return ids.iter().map(new_owner).collect();
        }
        let mut owners = self.source_message_queued_generations.clone();
        for id in ids {
            if !owners.iter().any(|owner| owner.message_id == *id) {
                owners.push(new_owner(id));
            }
        }
        owners
    }

    pub fn source_text_segments(&self) -> Vec<SourceMessageTextSegment> {
        let ids = self.source_ids();
        if self.source_text_segments.is_empty() {
            let count = if ids.len() > 1 && self.text.matches('\n').count() + 1 == ids.len() {
                ids.len()
            } else {
                1
            };
            let mut pieces = self.text.splitn(count, '\n');
            return ids
                .iter()
                .map(|&id| SourceMessageTextSegment::new(id, pieces.next().unwrap_or_default()))
                .collect();
        }
        ids.iter()
            .map(|&id| {
                self.source_text_segments
                    .iter()
                    .find(|segment| segment.message_id == id)
                    .cloned()
                    .unwrap_or_else(|| SourceMessageTextSegment::new(id, String::new()))
            })
            .collect()
    }
}
