use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use crate::services::tui_o::store::agy_delivery::TurnKey;
use futures::FutureExt;

use crate::services::tui_o::writer::translate::{
    configured_endpoint, needs_translation, translate_thought,
};

type OpenTurn = (TurnKey, uuid::Uuid);
type TurnTranslations = Arc<tokio::sync::Mutex<Translations>>;
type Turns = HashMap<OpenTurn, TurnTranslations>;
static TURNS: LazyLock<Mutex<Turns>> = LazyLock::new(Default::default);

fn turns() -> MutexGuard<'static, Turns> {
    TURNS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) type ThoughtPiece = (usize, usize, String);

#[derive(Default)]
pub(super) struct Translations {
    jobs: tokio::task::JoinSet<(usize, usize, String, Option<String>)>,
    pub(super) requested: HashSet<(usize, usize)>,
    buffered: Option<(ThoughtPiece, String)>,
}

impl Translations {
    pub(super) fn start(&mut self, candidates: Vec<ThoughtPiece>) {
        let Some(endpoint) = candidates.first().and_then(|_| {
            configured_endpoint(crate::config_live_reload::thinking_translate_endpoint())
        }) else {
            return;
        };
        for (ordinal, piece, source) in candidates {
            if !needs_translation(&source) || !self.requested.insert((ordinal, piece)) {
                continue;
            }
            let endpoint = endpoint.clone();
            self.jobs.spawn(async move {
                let text = translate_thought("agy", endpoint, &source).await;
                (ordinal, piece, source, text)
            });
        }
    }

    pub(super) async fn next(&mut self) -> Option<(ThoughtPiece, String)> {
        if self.buffered.is_some() {
            return self.buffered.take();
        }
        while let Some(outcome) = self.jobs.join_next().await {
            if let Ok((ordinal, piece, source, text)) = outcome {
                if let Some(text) = text {
                    return Some(((ordinal, piece, source), text));
                }
                self.requested.remove(&(ordinal, piece));
            }
        }
        None
    }

    pub(super) async fn ready(&mut self) {
        self.buffered = match self.next().await {
            None => std::future::pending().await,
            value => value,
        };
    }

    pub(super) fn of(turn: OpenTurn) -> TurnTranslations {
        turns().entry(turn).or_default().clone()
    }
    pub(super) fn take(turn: OpenTurn) -> Option<TurnTranslations> {
        turns().remove(&turn)
    }
    pub(super) fn park(self, turn: OpenTurn, completed: bool) {
        if completed && !self.requested.is_empty() {
            turns().insert(turn, Arc::new(self.into()));
        }
    }

    pub(super) fn next_ready(&mut self) -> Option<ThoughtPiece> {
        let ((ordinal, piece, _), text) = self.next().now_or_never()??;
        self.requested.remove(&(ordinal, piece));
        Some((ordinal, piece, text))
    }
}
