use super::*;

mod claim_rejection;
use claim_rejection::ClaimRejection;

pub(super) fn publish_released(shared: &SharedData, key: TurnKey) {
    super::super::turn_completion_events::publish_turn_completion_event(
        shared,
        super::super::turn_completion_events::TurnCompletionEvent::mailbox_released(
            key.channel_id,
            Some(key.user_msg_id),
        ),
    );
}

pub(super) fn publish_queue_eligible(shared: &SharedData, key: TurnKey) {
    super::super::turn_completion_events::publish_queue_eligible_completion_event(
        shared,
        key.channel_id,
        Some(key.user_msg_id),
    );
}

pub(super) fn episode_fingerprint(nonce: Option<&str>) -> [u8; 32] {
    nonce
        .filter(|nonce| !nonce.is_empty())
        .map_or([0; 32], |nonce| *blake3::hash(nonce.as_bytes()).as_bytes())
}

/// The digest authenticates the observed nonce; the existing mailbox actor
/// then compares the full nonce and start cutoff at the actual mutation.
pub(super) async fn claim(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    actor: Arc<CancelToken>,
) -> Result<Arc<CancelToken>, ClaimRejection> {
    let observed_before = std::time::Instant::now();
    let observed = match shared.mailbox_peek(key.channel_id) {
        Some(mailbox) => Some(mailbox.snapshot().await),
        None => None,
    };
    let active = observed
        .as_ref()
        .filter(|snapshot| snapshot.cancel_token.is_some());
    let observed_nonce = observed
        .as_ref()
        .and_then(|snapshot| snapshot.active_turn_nonce.as_deref());
    let reject = |reason: ClaimRejection| {
        reason.warn(provider, key, actor.turn_nonce(), observed_nonce);
        Err(reason)
    };
    if key.user_msg_id == 0 || (active.is_some() && !key.matches_episode_nonce(observed_nonce)) {
        return reject(ClaimRejection::IdentityMismatch);
    }
    let Some(active) = active else {
        return reject(ClaimRejection::ActorMiss);
    };
    let finish =
        crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            provider,
            key.channel_id,
            serenity::model::id::MessageId::new(key.user_msg_id),
            active.active_turn_nonce.clone(),
            observed_before,
            Some(actor.clone()),
        )
        .await;
    match finish.removed_token {
        Some(removed) => Ok(removed),
        None if finish.persistence_error.is_some() => {
            reject(ClaimRejection::NativeControlCustodyDenied)
        }
        None => reject(ClaimRejection::ActorMiss),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
    use serenity::model::id::{ChannelId, MessageId, UserId};
    use std::sync::atomic::Ordering;

    #[derive(Clone, Default)]
    struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    async fn logged<T>(work: impl std::future::Future<Output = T>) -> (T, String) {
        let sink = LogSink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let out = work.await;
        drop(guard);
        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        (out, logs)
    }

    async fn busy(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        nonce: Option<&str>,
    ) -> Arc<CancelToken> {
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(
            nonce.map(str::to_owned),
        ));
        shared
            .mailbox(channel)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(123))
            .await;
        shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
        token
    }

    #[tokio::test]
    async fn episode_claim_types_and_logs_identity_mismatch() {
        for (channel_id, wrong_nonce) in [(843_501, true), (843_502, false)] {
            with_isolated_runtime_root(|| async {
                let shared =
                    crate::services::discord::make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(channel_id);
                let own = busy(&shared, channel, Some("claim-active")).await;
                let (actor, nonce, expected) = if wrong_nonce {
                    (own, "claim-other", ClaimRejection::IdentityMismatch)
                } else {
                    let other = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                        "claim-active".into(),
                    )));
                    (other, "claim-active", ClaimRejection::ActorMiss)
                };
                let key = TurnKey::new(channel, 123, 1).with_episode_nonce(Some(nonce));
                let (result, logs) = logged(claim(&shared, &ProviderKind::Codex, key, actor)).await;
                assert_eq!(result.err(), Some(expected), "{channel}");
                if wrong_nonce {
                    let warnings: Vec<_> = logs
                        .lines()
                        .filter(|line| line.contains("episode_claim_rejected"))
                        .collect();
                    assert_eq!(warnings.len(), 1, "{logs}");
                    for field in [
                        "WARN",
                        "channel_id=843501",
                        "turn_nonce=\"claim-active\"",
                        "reason=IdentityMismatch",
                    ] {
                        assert!(warnings[0].contains(field), "{logs}");
                    }
                }
            })
            .await;
        }
    }

    #[tokio::test]
    async fn episode_claim_types_native_control_custody_denial() {
        with_isolated_runtime_root(|| async {
            use crate::services::turn_orchestrator::{
                QueuePersistenceContext,
                queued_head::{v2::sources, v2_queue},
            };
            use serde_json::json;
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let channel = ChannelId::new(843_503);
            let mailbox = shared.mailbox(channel);
            let provider = ProviderKind::Claude;
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            let (path, namespace) = v2_queue(&persistence, channel).unwrap();
            let original = serde_json::from_value(json!({
                "author_id":7,"message_id":123,"channel_id":channel.get(),
                "source_message_ids":[123],"queued_generation":1,"text":"native input"
            }))
            .unwrap();
            let identity = sources::identity(&original);
            let bytes = serde_json::to_vec(&json!({
                "version":2,"namespace":namespace,"items":[original],
                "retained_inputs":[],"terminal_identities":[],
                "head_injection":{
                    "identity":identity,"original":original,"phase":"may_have_sent",
                    "attempt":{"nonce":"input","provider":"claude",
                        "target":{"host":"herdr","owner":"owner","root":"/tmp","execution_nonce":"host"},
                        "source":{"kind":"pre_source"}},
                    "payload":{"frame":"native input","digest":"fixture",
                        "attribution":{"native_intent":{"Primary":{
                            "user_message_id":123,"turn_nonce":"claim-active","generation":1
                        }}}}
                }
            }))
            .unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            let actor = busy(&shared, channel, Some("claim-active")).await;
            mailbox.v2_ensure_channel(&persistence, channel).await.unwrap();
            let before = std::fs::read(&path).unwrap();
            let key = TurnKey::new(channel, 123, 1).with_episode_nonce(Some("claim-active"));
            let result = claim(&shared, &provider, key, actor.clone()).await;
            if cfg!(unix) {
                assert_eq!(result.err(), Some(ClaimRejection::NativeControlCustodyDenied));
                assert!(Arc::ptr_eq(&mailbox.snapshot().await.cancel_token.unwrap(), &actor));
                assert_eq!(std::fs::read(path).unwrap(), before);
            } else {
                assert!(Arc::ptr_eq(&result.unwrap(), &actor));
            }
        })
        .await;
    }
}
