use super::*;
use crate::services::discord::health::HealthRegistry;

async fn runtime(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Arc<SharedData>, LeaseError> {
    registry
        .shared_for_provider_on_channel(provider, channel)
        .await
        .ok_or_else(|| "unique provider runtime unavailable".into())
}

pub(crate) async fn inspect(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<LeaseIdentity>, LeaseError> {
    let shared = runtime(registry, provider, channel).await?;
    let lease = identity(&shared, provider, channel).await?;
    if let Some(expected) = lease.as_ref() {
        // A missing row is not a refusal (#5951 RG1); a present-but-protected
        // or foreign row still is.
        let _ = matching_inflight(provider, expected)?;
    }
    Ok(lease)
}

pub(crate) async fn release(
    registry: &HealthRegistry,
    request: ReleaseRequest,
) -> Result<serde_json::Value, LeaseError> {
    let provider = ProviderKind::from_str(&request.expected.provider).ok_or("unknown provider")?;
    let channel = ChannelId::new(request.expected.channel_id);
    let shared = runtime(registry, &provider, channel).await?;
    release_on(&shared, &provider, channel, request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
    use crate::services::discord::{inflight, make_shared_data_for_tests_with_storage};
    use crate::services::provider::CancelToken;
    use serenity::model::id::{MessageId, UserId};

    #[tokio::test]
    async fn turn_lease_registry_selects_owner_and_refuses_ambiguity() {
        let registry = HealthRegistry::new();
        let first = make_shared_data_for_tests_with_storage(None);
        let second = make_shared_data_for_tests_with_storage(None);
        first.settings.write().await.allowed_channel_ids = vec![57541];
        second.settings.write().await.allowed_channel_ids = vec![57542];
        registry.register("codex".into(), first.clone()).await;
        registry.register("codex".into(), second.clone()).await;
        let channel = ChannelId::new(57542);
        let selected = runtime(&registry, &ProviderKind::Codex, channel)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&selected, &second));
        first
            .settings
            .write()
            .await
            .allowed_channel_ids
            .push(channel.get());
        assert!(
            runtime(&registry, &ProviderKind::Codex, channel)
                .await
                .is_err()
        );
    }

    /// #5951 S2 closing test 1 — a lease whose durable projection is gone is
    /// still INSPECTABLE: the identity comes from the mailbox snapshot, which
    /// exists whenever the lease does. Before S2 this returned `Err`, which is
    /// what made a rowless channel unreachable for an operator.
    #[tokio::test]
    async fn turn_lease_registry_inspect_returns_rowless_lease_identity() {
        with_isolated_runtime_root(|| async {
            let registry = HealthRegistry::new();
            let shared = make_shared_data_for_tests_with_storage(None);
            let channel = ChannelId::new(57543);
            let token = Arc::new(CancelToken::new());
            shared
                .mailbox(channel)
                .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(123))
                .await;
            registry.register("codex".into(), shared.clone()).await;
            assert!(
                inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).is_none(),
                "precondition: this episode has no durable projection"
            );
            let lease = inspect(&registry, &ProviderKind::Codex, channel)
                .await
                .expect("a rowless lease is inspectable")
                .expect("the mailbox snapshot is the identity source");
            assert_eq!(lease.channel_id, channel.get());
            assert_eq!(lease.user_message_id, 123);
            assert_eq!(Some(lease.turn_nonce.as_str()), token.turn_nonce());
            assert!(
                shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .is_some(),
                "inspect never mutates the lease"
            );
            assert!(!token.is_completion_cleanup());
        })
        .await;
    }
}
