//! A refused busy follow-up names its refusal on the placeholder, or without one as a reply.
use super::*;
use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
use axum::http::Method;

#[tokio::test]
async fn a_refused_input_without_a_placeholder_learns_why_as_a_reply() {
    let channel = 7_507_301_u64;
    let messages = format!("/api/v10/channels/{channel}/messages");
    let answer = messages.clone();
    let mock = MockDiscord::start_with(std::sync::Arc::new(move |_: &Method, path: &str| {
        path.starts_with(&answer).then(|| {
            (
                200,
                message_json(7_507_399, channel, 1, "", "2026-10-29T00:00:00+00:00"),
            )
        })
    }))
    .await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (channel_id, user) = (ChannelId::new(channel), MessageId::new(7_507_302));
    let notice = claude_tui_busy_followup_refusal_notice(None);
    for placeholder in [None, Some(MessageId::new(7_507_303))] {
        apply_tui_busy_enqueue_refusal(
            &shared,
            &mock.http,
            &crate::services::provider::ProviderKind::Claude,
            (channel_id, user, placeholder),
            None,
            None,
            None,
            None,
        )
        .await;
    }
    let requests = mock.successful_requests_for(channel);
    assert_eq!(requests.len(), 2, "{requests:?}");
    let reply = &requests[0];
    assert!(reply.starts_with(&format!("POST {messages} ")), "{reply}");
    let body: serde_json::Value =
        serde_json::from_str(reply.splitn(3, ' ').nth(2).unwrap_or_default()).unwrap();
    assert_eq!(body["content"], notice, "{reply}");
    assert_eq!(
        body["message_reference"]["message_id"], "7507302",
        "a reply to the input: {reply}"
    );
    assert!(
        requests[1].starts_with(&format!("PATCH {messages}/7507303 ")),
        "a placeholder still carries the refusal: {requests:?}"
    );
}

mod promote_dispatch_tests {
    use std::sync::Arc;

    use crate::services::discord::gateway::{DiscordGateway, TurnGateway};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::Intervention;
    use poise::serenity_prelude as serenity;
    use serenity::{ChannelId, MessageId, UserId};

    /// #4270 — env-lock + temp runtime root held in a struct so no MutexGuard
    /// binding lives across `.await` (keeps the `await_holding_lock` allow
    /// ratchet flat; same pattern as `queue_marker.rs::ScopedRuntimeRoot`).
    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                    None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
                }
            }
        }
    }

    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("temp runtime root");
        unsafe {
            std::env::set_var(
                "AGENTDESK_ROOT_DIR",
                temp.path().to_str().expect("temp path must be valid utf-8"),
            );
        }
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            prev,
        }
    }

}
