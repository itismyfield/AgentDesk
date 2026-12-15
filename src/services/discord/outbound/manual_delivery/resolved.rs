use super::super::send_gate::ManualOutboundOptions;
use super::*;
use crate::services::discord::announce_audit;

#[derive(Clone, Copy)]
pub(in crate::services::discord::outbound) struct ManualNotification<'a> {
    pub channel_id: &'a str,
    pub content: &'a str,
    pub bot: &'a str,
    pub source: &'a str,
    pub summary: Option<&'a str>,
    pub delivery_id: Option<ManualOutboundDeliveryId<'a>>,
    pub headless_nonce_enabled: bool,
    pub attachment: Option<crate::services::message_outbox::OutboxAttachment<'a>>,
}

pub(in crate::services::discord::outbound) struct ResolvedManualMessage<'a> {
    pub channel_id_raw: u64,
    pub target: &'a str,
    pub notification: ManualNotification<'a>,
    pub pg_pool: Option<&'a PgPool>,
    pub record_transcript: bool,
    pub transcript_source_label: Option<&'a str>,
}

#[cfg(test)]
pub(in crate::services::discord::outbound) async fn send_resolved_manual_message<
    C: ManualOutboundClient,
>(
    client: &C,
    dedup: &OutboundDeduper,
    request: ResolvedManualMessage<'_>,
) -> (&'static str, String) {
    send_resolved_with_origin(client, dedup, request, None).await
}

async fn send_resolved_with_origin<C: ManualOutboundClient>(
    client: &C,
    dedup: &OutboundDeduper,
    request: ResolvedManualMessage<'_>,
    options: Option<&ManualOutboundOptions>,
) -> (&'static str, String) {
    let origin = options.and_then(|options| options.output_origin.as_ref());
    let announce_actor = options.and_then(|options| options.announce_audit_actor);
    let ResolvedManualMessage {
        channel_id_raw,
        target,
        notification,
        pg_pool,
        record_transcript,
        transcript_source_label,
    } = request;
    let ManualNotification {
        content,
        source,
        bot,
        ..
    } = notification;
    if let Some(attachment) = notification.attachment {
        if let Err(detail) = image_delivery::preflight(notification, attachment) {
            return (
                "400 Bad Request",
                serde_json::json!({"ok": false, "error": detail}).to_string(),
            );
        }
    }
    let channel_id = ChannelId::new(channel_id_raw);
    use crate::services::cluster::intake_router_hook::owner_record::output;
    let scope = match (pg_pool, origin) {
        (Some(pool), Some(origin)) => Some(output::Scope {
            pool: pool.clone(),
            provider: origin.provider().into(),
        }),
        _ => None,
    };
    let guard = match (pg_pool, origin) {
        (Some(pool), None) if source == "headless_turn" => {
            output::acquire_unstamped(pool, &channel_id_raw.to_string()).await
        }
        _ => {
            output::acquire(
                scope.as_ref(),
                &channel_id_raw.to_string(),
                content,
                origin,
                crate::services::tui_o::cutover::intake_route::unstamped_home_owner,
            )
            .await
        }
    };
    let guard = match guard {
        Ok(guard) => guard,
        Err(output::AcquireError::Withheld(reason)) => return ("409 Conflict", reason.into()),
        Err(output::AcquireError::Database(error)) => {
            return ("503 Service Unavailable", error.to_string());
        }
    };
    let announce_intent = if let Some(actor) = announce_actor {
        let Some(pool) = pg_pool else {
            return (
                "503 Service Unavailable",
                serde_json::json!({"ok": false, "error": "Discord audit database unavailable"})
                    .to_string(),
            );
        };
        match announce_audit::begin_post(pool, actor, channel_id_raw).await {
            Ok(intent) => Some(intent),
            Err(error) => {
                tracing::error!(channel_id = channel_id_raw, %error, "could not persist pre-post announce audit intent");
                return (
                    "503 Service Unavailable",
                    serde_json::json!({"ok": false, "error": "could not persist announce audit intent"})
                        .to_string(),
                );
            }
        }
    } else {
        None
    };
    let send_result = match guard
        .run(deliver_manual_notification(client, dedup, notification))
        .await
    {
        Ok(result) => result,
        Err(error) => return ("503 Service Unavailable", error),
    };
    match send_result {
        ManualDeliveryOutcome::Sent {
            message_id,
            delivery,
        } => {
            if let Some(intent) = announce_intent {
                intent.finish_post(&message_id, delivery).await;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            let emoji = manual_delivery_log_emoji(bot);
            let delivery_tag = delivery
                .map(|value| format!(" +{value}"))
                .unwrap_or_default();
            tracing::info!(
                "  [{ts}] {emoji} ROUTE: [{source}] → channel {channel_id} (bot={bot}{delivery_tag})"
            );
            if record_transcript && !message_id.is_empty() && !content.trim().is_empty() {
                record_manual_message_transcript(
                    pg_pool,
                    channel_id_raw,
                    &message_id,
                    content,
                    transcript_source_label,
                )
                .await;
            }
            let mut response = serde_json::json!({
                "ok": true,
                "target": format!("channel:{channel_id}"),
                "channel_id": channel_id.get().to_string(),
                "message_id": message_id,
                "source": source,
                "bot": bot,
                "sent_at": chrono::Utc::now().to_rfc3339(),
            });
            if let Some(delivery) = delivery {
                response["delivery"] = serde_json::Value::String(delivery.to_string());
            }
            if target != format!("channel:{channel_id}") {
                response["requested_target"] = serde_json::Value::String(target.to_string());
            }
            ("200 OK", response.to_string())
        }
        ManualDeliveryOutcome::Failed { ref detail }
        | ManualDeliveryOutcome::Conflict { ref detail }
        | ManualDeliveryOutcome::Refused { ref detail } => {
            if let Some(intent) = announce_intent {
                intent.discard().await;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ ROUTE: failed to send to channel {channel_id}: {detail}");
            (
                send_result.failure_status(),
                format!(
                    r#"{{"ok":false,"error":"Discord send failed: {}"}}"#,
                    detail
                ),
            )
        }
    }
}

pub(in crate::services::discord::outbound) async fn send_authorized_manual_message<
    'a,
    C: ManualOutboundClient,
>(
    client: &C,
    dedup: &OutboundDeduper,
    mut request: ResolvedManualMessage<'a>,
    options: &'a ManualOutboundOptions,
) -> (&'static str, String) {
    request.notification.attachment = options
        .image_attachment
        .as_deref()
        .map(|image| image.borrowed());
    request.notification.headless_nonce_enabled = options.image_attachment.is_none()
        && (headless_nonce::headless_discord_nonce_enabled(options.trusted_internal_outbox)
            || headless_nonce::boot_custody_nonce_enabled(
                options.trusted_internal_outbox,
                request.notification.source,
            )
            || routine_incident_nonce::enabled(
                options.trusted_internal_outbox,
                request.notification.source,
            ));
    let request_source = request.notification.source;
    let send = send_resolved_with_origin(client, dedup, request, Some(options));
    if options.trusted_internal_outbox {
        let tag = crate::services::message_outbox::body_census::delivery_tag(
            request_source,
            options.body_census.clone(),
        );
        crate::services::legacy_body_census::request_context::census_scope(Some(tag), send).await
    } else {
        send.await
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, custody, output,
    };
    use crate::services::provider::supported_provider_ids;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;

    struct Client {
        pool: PgPool,
        entered: Notify,
        release: Notify,
        guarded: AtomicBool,
        done: AtomicBool,
        calls: AtomicUsize,
    }
    impl DiscordOutboundClient for Client {
        async fn post_message(
            &self,
            channel: &str,
            _: &str,
        ) -> Result<String, DispatchMessagePostError> {
            let mut guarded = true;
            for provider in supported_provider_ids() {
                let mut tx = self.pool.begin().await.unwrap();
                let available: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
                    .bind(OwnerIdentity::new(provider, channel).advisory_key())
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                guarded &= !available;
                tx.rollback().await.unwrap();
            }
            self.guarded.store(guarded, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            self.release.notified().await;
            self.done.store(true, Ordering::SeqCst);
            Ok("99".into())
        }
        async fn resolve_dm_channel(&self, _: &str) -> Result<String, DispatchMessagePostError> {
            unreachable!()
        }
    }
    impl ManualOutboundClient for Client {
        async fn post_text_attachment(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<String, DispatchMessagePostError> {
            unreachable!()
        }
    }
    async fn send(client: &Client, pool: &PgPool) -> (&'static str, String) {
        send_resolved_with_origin(
            client,
            &OutboundDeduper::new(),
            ResolvedManualMessage {
                channel_id_raw: 7336910,
                target: "channel:7336910",
                notification: ManualNotification {
                    channel_id: "7336910",
                    content: "legacy answer",
                    bot: "claude",
                    source: "headless_turn",
                    summary: None,
                    delivery_id: None,
                    headless_nonce_enabled: false,
                    attachment: None,
                },
                pg_pool: Some(pool),
                record_transcript: false,
                transcript_source_label: None,
            },
            None,
        )
        .await
    }
    #[tokio::test]
    async fn output_origin_unstamped_consumer_holds_existing_fences_until_send_pg() {
        let (db, pool, _) = output::tests::fixture("7336909").await;
        let single = db.single_pool().await;
        let client = Arc::new(Client {
            pool: pool.clone(),
            entered: Notify::new(),
            release: Notify::new(),
            guarded: AtomicBool::new(false),
            done: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        });
        let sending = {
            let client = client.clone();
            let single = single.clone();
            tokio::spawn(async move { send(&client, &single).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), client.entered.notified())
            .await
            .unwrap();
        assert!(
            client.guarded.load(Ordering::SeqCst),
            "actual legacy POST must retain every supported provider owner lock"
        );
        let staged = {
            let client = client.clone();
            let pool = pool.clone();
            tokio::spawn(async move {
                let payload = output::tests::payload("7336910", "90002", "gateway");
                let id = custody::stage(
                    &pool,
                    custody::StageRequest {
                        payload: &payload,
                        home_revision: 0,
                        wait_generation: None,
                        grace_seconds: 0,
                    },
                )
                .await
                .unwrap();
                assert!(
                    client.done.load(Ordering::SeqCst),
                    "managed admission cannot precede legacy POST completion"
                );
                id
            })
        };
        client.release.notify_one();
        assert_eq!(sending.await.unwrap().0, "200 OK");
        assert!(staged.await.unwrap() > 0);
        assert_eq!(send(&client, &single).await.0, "409 Conflict");
        assert_eq!(client.calls.load(Ordering::SeqCst), 1);
        single.close().await;
        pool.close().await;
    }
    /// A receipt the removed Gemini provider left behind still withholds unstamped output.
    #[tokio::test]
    async fn output_origin_unstamped_consumer_refuses_a_retired_gemini_receipt_pg() {
        let (_db, pool, _) = output::tests::fixture("7336909").await;
        let mut payload = output::tests::payload("7336910", "90003", "gateway");
        payload.provider = "gemini".into();
        let request = custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        };
        assert!(custody::stage(&pool, request).await.unwrap() > 0);
        let client = Client {
            pool: pool.clone(),
            entered: Notify::new(),
            release: Notify::new(),
            guarded: AtomicBool::new(false),
            done: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        };
        client.release.notify_one();
        assert_eq!(send(&client, &pool).await.0, "409 Conflict");
        assert_eq!(
            client.calls.load(Ordering::SeqCst),
            0,
            "no POST on any provider"
        );
        pool.close().await;
    }
}
