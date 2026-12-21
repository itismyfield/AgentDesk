use std::collections::HashMap;

use poise::serenity_prelude::ChannelId;

use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::ui::ai_screen::HistoryItem;

#[derive(Default)]
pub struct CoreState {
    pub sessions: HashMap<ChannelId, EngineSession>,
    session_attached: Option<Box<dyn Fn(ChannelId) + Send + Sync>>,
}

impl CoreState {
    pub fn on_session_attached(&mut self, wake: impl Fn(ChannelId) + Send + Sync + 'static) {
        self.session_attached = Some(Box::new(wake));
    }

    pub fn session_entry(&mut self, channel_id: ChannelId) -> &mut EngineSession {
        if !self.sessions.contains_key(&channel_id)
            && let Some(wake) = &self.session_attached
        {
            wake(channel_id);
        }
        self.sessions
            .entry(channel_id)
            .or_insert_with(|| EngineSession {
                session_id: None,
                memento_context_loaded: false,
                selector_generation: 0,
                memento_reflected: false,
                current_path: None,
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel_id.get()),
                channel_name: None,
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: crate::services::discord::runtime_store::process_generation(),
            })
    }
}

pub struct EngineSession {
    pub selector_generation: u64,
    pub session_id: Option<String>,
    pub memento_context_loaded: bool,
    pub memento_reflected: bool,
    pub current_path: Option<String>,
    pub history: Vec<HistoryItem>,
    pub pending_uploads: PendingUploads,
    pub cleared: bool,
    pub channel_id: Option<u64>,
    pub channel_name: Option<String>,
    pub category_name: Option<String>,
    pub last_active: tokio::time::Instant,
    pub worktree: Option<WorktreeInfo>,
    pub born_generation: u64,
}

impl EngineSession {
    pub fn clear_provider_session(&mut self) {
        self.selector_generation = self.selector_generation.wrapping_add(1);
        self.session_id = None;
        self.memento_context_loaded = false;
        self.memento_reflected = false;
    }

    pub fn restore_provider_session(&mut self, session_id: Option<String>) {
        self.memento_context_loaded = Self::restored_memento_context_loaded(
            self.memento_context_loaded,
            self.session_id.as_deref(),
            session_id.as_deref(),
        );
        self.session_id = session_id;
        self.memento_reflected = false;
    }

    pub fn note_memento_context_loaded(&mut self) {
        self.memento_context_loaded = true;
        self.memento_reflected = false;
    }

    pub fn restored_memento_context_loaded(
        previous_loaded: bool,
        previous_session_id: Option<&str>,
        next_session_id: Option<&str>,
    ) -> bool {
        previous_loaded && previous_session_id == next_session_id && next_session_id.is_some()
    }
}

impl Clone for EngineSession {
    fn clone(&self) -> Self {
        Self {
            selector_generation: self.selector_generation,
            session_id: self.session_id.clone(),
            memento_context_loaded: self.memento_context_loaded,
            memento_reflected: self.memento_reflected,
            current_path: self.current_path.clone(),
            history: self.history.clone(),
            pending_uploads: self.pending_uploads.clone(),
            cleared: self.cleared,
            channel_id: self.channel_id,
            channel_name: self.channel_name.clone(),
            category_name: self.category_name.clone(),
            last_active: self.last_active,
            worktree: self.worktree.clone(),
            born_generation: self.born_generation,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorktreeInfo {
    pub original_path: String,
    pub worktree_path: String,
    pub branch_name: String,
}
