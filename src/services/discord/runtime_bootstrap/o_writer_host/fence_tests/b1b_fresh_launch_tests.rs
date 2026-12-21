use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
use crate::services::codex::CodexSourceMode;
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::discord::router::TurnKind;
use crate::services::discord::router::message_handler::IntakeRequest;
use crate::services::discord::router::{IntakeOrigin, IntakeSubmission};
use crate::services::tui_o::cutover::{self, test_override};
use crate::services::tui_o::store::{InitSource, Initialized, OStore, StoreConfig};
use crate::services::tui_prompt_dedupe as dedupe;
use futures::FutureExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, atomic::Ordering};

#[path = "b1b_terminal_tests.rs"]
mod native_output;
pub(in crate::services::discord::runtime_bootstrap::o_writer_host) use native_output::terminal;
mod ordinary_restart_tests;

struct Discord {
    http: Arc<serenity::Http>,
    messages: Arc<Mutex<Vec<serde_json::Value>>>,
    server: tokio::task::AbortHandle,
    history_reads: Arc<std::sync::atomic::AtomicUsize>,
}

impl Discord {
    async fn start() -> Self {
        use axum::{
            body::Bytes,
            http::{Method, Uri},
            response::IntoResponse,
        };
        let messages: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let recorded = Arc::clone(&messages);
        let history_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads = Arc::clone(&history_reads);
        let app = axum::Router::new().fallback(axum::routing::any(
            move |method: Method, uri: Uri, body: Bytes| {
                let recorded = Arc::clone(&recorded);
                let reads = Arc::clone(&reads);
                async move {
                    if uri.path().ends_with("/users/@me") {
                        return axum::Json(json!({"id":"1", "username":"o-bot",
                            "discriminator":"0001", "avatar":null, "bot":true})).into_response();
                    }
                    if method == Method::GET {
                        let channel = uri.path().strip_prefix("/api/v10/channels/")
                            .and_then(|path| path.strip_suffix("/messages"));
                        if !channel.is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
                            return axum::http::StatusCode::NOT_FOUND.into_response();
                        }
                        reads.fetch_add(1, Ordering::SeqCst);
                        return axum::Json(json!(*recorded.lock().unwrap())).into_response();
                    }
                    let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    let mut messages = recorded.lock().unwrap();
                    let message = json!({
                        "id":(900_001 + messages.len() as u64).to_string(),
                        "channel_id":CANARY_CHANNEL.to_string(), "content":payload["content"],
                        "author":{"id":"1","username":"o-bot","discriminator":"0001","avatar":null,"bot":true},
                        "timestamp":"2026-10-20T00:00:00+00:00", "edited_timestamp":null,
                        "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
                        "attachments":[],"embeds":[],"pinned":false,"type":0
                    });
                    messages.push(message.clone());
                    axum::Json(message).into_response()
                }
            },
        ));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://127.0.0.1:{port}"))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        Self {
            http,
            messages,
            server: server.abort_handle(),
            history_reads,
        }
    }

    fn assert_history_reads(&self, expected: usize) {
        assert_eq!(
            self.history_reads.load(Ordering::SeqCst),
            expected,
            "only the open Prepared performs one history read-back"
        );
    }

    fn texts(&self) -> Vec<String> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Drop for Discord {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(in crate::services::discord::runtime_bootstrap::o_writer_host) fn input() -> IntakeSubmission {
    let message = serenity::MessageId::new(CANARY_CHANNEL + 101);
    IntakeSubmission::text_for_tests(
        ProviderKind::Codex,
        IntakeRequest {
            intake_outbox_id: None,
            channel_id: serenity::ChannelId::new(CANARY_CHANNEL),
            user_msg_id: message,
            source_message_ids: vec![message],
            busy_followup_retry_user_msg_id: message,
            request_owner: serenity::UserId::new(1),
            request_owner_name: "restored-owner".into(),
            user_text: "B1 restored FIFO first instruction".into(),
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
        IntakeOrigin::QueuedDrain(None),
    )
}

async fn eventually(mut done: impl FnMut() -> bool, what: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}
