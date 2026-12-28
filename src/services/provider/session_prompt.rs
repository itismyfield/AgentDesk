use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use sqlx::{PgPool, types::Json};

use super::CancelToken;
use crate::db::provider_session_prompts::{self, SessionPrompt};
use crate::db::session_transcripts::PreviousProviderSession;
use crate::domain::memory::AnchorRecord;
use crate::domain::provider::ProviderKind;

type Fallback = Box<dyn Fn(Option<PreviousProviderSession>) -> (String, usize) + Send + Sync>;
type OnFresh = Box<dyn FnOnce(&str, Option<usize>) + Send>;

#[derive(Default)]
struct State {
    launch: Option<(String, chrono::DateTime<Utc>)>,
    session: Option<String>,
    success: bool,
    saved: bool,
    on_fresh: Vec<OnFresh>,
    fallback_pairs: Option<usize>,
}

pub(crate) struct Capture {
    pool: Option<PgPool>,
    provider: String,
    channel: String,
    turn: String,
    anchors: Vec<AnchorRecord>,
    state: Mutex<State>,
    fallback: OnceLock<Fallback>,
    planned_pairs: OnceLock<usize>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<Capture>>> = const { RefCell::new(None) };
}

pub fn arm(
    token: &CancelToken,
    pool: Option<PgPool>,
    provider: &ProviderKind,
    channel: u64,
    turn: &str,
    anchors: Vec<AnchorRecord>,
) {
    if provider.is_supported() {
        let _ = token.prompt_capture.set(Arc::new(Capture {
            pool,
            provider: provider.as_str().into(),
            channel: channel.to_string(),
            turn: turn.into(),
            anchors,
            state: Mutex::new(State::default()),
            fallback: OnceLock::new(),
            planned_pairs: OnceLock::new(),
        }));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn arm_fallback(
    token: &CancelToken,
    render: impl Fn(Option<PreviousProviderSession>) -> String + Send + Sync + 'static,
) {
    arm_fallback_with_pairs(token, move |previous| (render(previous), 0));
}

pub fn arm_fallback_with_pairs(
    token: &CancelToken,
    render: impl Fn(Option<PreviousProviderSession>) -> (String, usize) + Send + Sync + 'static,
) {
    if let Some(capture) = token.prompt_capture.get() {
        let _ = capture.fallback.set(Box::new(render));
    }
}

impl CancelToken {
    pub fn plan_recent_pairs(&self, pairs: usize) {
        if let Some(capture) = self.prompt_capture.get() {
            let _ = capture.planned_pairs.set(pairs);
        }
    }

    pub(crate) fn planned_recent_pairs(&self) -> Option<usize> {
        self.prompt_capture.get()?.planned_pairs.get().copied()
    }

    pub(crate) fn record_admitted_prompt(
        &self,
        session: &str,
        prompt: Option<&str>,
        fresh: bool,
        recovery_pairs: Option<usize>,
    ) {
        let scope = Scope::enter(self);
        record(prompt, !fresh);
        observe_launch(self, session, recovery_pairs);
        scope.success();
    }

    pub(crate) fn observe_native_session(&self, session: &str) {
        observe(self, session);
    }

    pub(crate) fn claude_fallback_instructions(
        &self,
        system: Option<&str>,
        channel: u64,
        previous: (&str, Option<&std::path::Path>),
    ) -> Option<String> {
        self.fallback_instructions(ProviderKind::Claude, system, channel, Some(previous))
    }

    pub(crate) fn fallback_instructions(
        &self,
        provider: ProviderKind,
        system: Option<&str>,
        channel: u64,
        previous: Option<(&str, Option<&std::path::Path>)>,
    ) -> Option<String> {
        self.fallback_instructions_with_pairs(provider, system, channel, previous)
            .map(|(instructions, _)| instructions)
    }

    pub fn fallback_instructions_with_pairs(
        &self,
        provider: ProviderKind,
        system: Option<&str>,
        channel: u64,
        previous: Option<(&str, Option<&std::path::Path>)>,
    ) -> Option<(String, usize)> {
        let capture = self.prompt_capture.get()?;
        if capture.provider != provider.as_str() || capture.channel != channel.to_string() {
            return None;
        }
        let render = capture.fallback.get()?;
        let (reference, pairs) = render(previous.map(|(id, path)| PreviousProviderSession {
            provider: capture.provider.clone(),
            session_id: id.to_owned(),
            path: path.map(std::path::Path::to_owned),
        }));
        if reference.is_empty() {
            return None;
        }
        let mut prompt = system.unwrap_or_default().to_owned();
        if !prompt.is_empty() {
            prompt.push_str("\n\n");
        }
        prompt.push_str(&reference);
        capture
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .fallback_pairs = Some(pairs);
        crate::services::turn_summary_line::recovery::publish(&capture.provider, channel, pairs);
        Some((prompt, pairs))
    }
}

pub fn on_fresh_launch(token: &CancelToken, confirmed: impl FnOnce(&str) + Send + 'static) {
    on_fresh_launch_with_recovery(token, move |prompt, _| confirmed(prompt));
}

pub fn on_fresh_launch_with_recovery(
    token: &CancelToken,
    confirmed: impl FnOnce(&str, Option<usize>) + Send + 'static,
) {
    if let Some(capture) = token.prompt_capture.get() {
        capture
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_fresh
            .push(Box::new(confirmed));
    }
}

pub struct Scope {
    capture: Option<Arc<Capture>>,
    previous: Option<Arc<Capture>>,
}

impl Scope {
    pub fn enter(token: &CancelToken) -> Self {
        let capture = token.prompt_capture.get().cloned();
        let previous = ACTIVE.replace(capture.clone());
        Self { capture, previous }
    }

    pub fn success(&self) {
        if let Some(capture) = &self.capture {
            capture
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .success = true;
            capture.flush();
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.set(self.previous.take());
    }
}

pub(crate) fn record(prompt: Option<&str>, resume: bool) {
    ACTIVE.with_borrow(|active| {
        if let Some(capture) = active {
            capture
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .launch = (!resume).then(|| (prompt.unwrap_or("").to_owned(), Utc::now()));
        }
    });
}

pub(crate) fn codex_options(options: &crate::services::codex::CodexLaunchOptions) {
    record(
        options.developer_instructions.as_deref(),
        options.resume_session_id.is_some(),
    );
}

pub fn observe(token: &CancelToken, session: &str) {
    observe_launch(token, session, None);
}

fn observe_launch(token: &CancelToken, session: &str, recovery_pairs: Option<usize>) {
    if let Some(capture) = token.prompt_capture.get() {
        let confirmed = {
            let mut state = capture.state.lock().unwrap_or_else(|p| p.into_inner());
            state.session = Some(session.into());
            let observers = std::mem::take(&mut state.on_fresh);
            let recovery_pairs = recovery_pairs.or(state.fallback_pairs);
            state
                .launch
                .as_ref()
                .filter(|_| !observers.is_empty())
                .map(|(text, _)| (text.clone(), observers, recovery_pairs))
        };
        if let Some((prompt, observers, recovery_pairs)) = confirmed {
            for observer in observers {
                observer(&prompt, recovery_pairs);
            }
        }
        capture.flush();
    }
}

pub fn observed_binding(token: &CancelToken) -> Option<(ProviderKind, String)> {
    let capture = token.prompt_capture.get()?;
    let session = capture
        .state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .session
        .clone()?;
    Some((ProviderKind::from_str(&capture.provider)?, session))
}

impl Capture {
    fn take_ready(&self) -> Option<SessionPrompt> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.success || state.saved {
            return None;
        }
        let (prompt, started_at) = state.launch.as_ref()?;
        let session = state.session.as_ref()?;
        let anchors = if prompt.is_empty() {
            &[][..]
        } else {
            &self.anchors
        };
        let snapshot = SessionPrompt {
            provider: self.provider.clone(),
            channel_id: self.channel.clone(),
            provider_session_id: session.clone(),
            source_turn_id: self.turn.clone(),
            started_at: *started_at,
            system_prompt: prompt.clone(),
            anchor_count: i64::try_from(anchors.len()).unwrap_or(i64::MAX),
            anchors: serde_json::to_value(anchors).ok().map(Json),
        };
        state.saved = true;
        Some(snapshot)
    }

    fn flush(&self) {
        let Some(pool) = self.pool.clone() else {
            return;
        };
        let Some(snapshot) = self.take_ready() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(error) = provider_session_prompts::save(&pool, &snapshot).await {
                tracing::warn!(%error, "session system prompt snapshot could not be saved");
            }
        });
    }
}

#[cfg(test)]
mod tests;
