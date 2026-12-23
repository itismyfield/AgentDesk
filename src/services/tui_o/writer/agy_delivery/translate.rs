use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use crate::services::tui_o::store::agy_delivery::TurnKey;
use futures::FutureExt;

use super::super::translate::{configured_endpoint, needs_translation, translate_thought};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::writer::translate::tests::serve;
    use axum::{Json, Router, routing::post};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const SOURCE: &str = "I need to read the current state and then check the pending card.";
    const KOREAN: &str = "현재 상태를 읽고 대기 중인 카드를 확인해야 한다.";

    #[tokio::test]
    async fn unset_translate_endpoint_makes_zero_translation_calls() {
        let calls = Arc::new(AtomicUsize::new(0));
        let request_count = calls.clone();
        let handler = move || {
            let count = request_count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Json(json!({"content": KOREAN}))
            }
        };
        let (url, server) = serve(Router::new().route("/completion", post(handler))).await;
        let _guard = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let mut requests = Translations::default();
        for raw in [None, Some("  ".to_owned())] {
            let mut config = crate::config::Config::default();
            config.agy_acp.thinking_translate_endpoint = raw;
            crate::config_live_reload::install(config);
            requests.start(vec![(0, 0, SOURCE.to_owned())]);
            assert!(requests.jobs.is_empty());
            assert!(requests.requested.is_empty());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let mut config = crate::config::Config::default();
        config.agy_acp.thinking_translate_endpoint = Some(format!(" {url}/ "));
        crate::config_live_reload::install(config);
        requests.start(vec![(1, 0, KOREAN.to_owned())]);
        assert!(requests.jobs.is_empty());
        requests.start(vec![(0, 0, SOURCE.to_owned()), (0, 0, SOURCE.to_owned())]);
        crate::test_support::wait::await_within(
            requests.ready(),
            crate::test_support::wait::WAIT_CAP,
        )
        .await;
        assert_eq!(requests.next_ready(), Some((0, 0, KOREAN.to_owned())));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
