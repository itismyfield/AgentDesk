//! Input-chunk equality and mailbox ownership at the live busy-inject boundary.
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::discord::health::{
    HealthRegistry, InjectPane, claim_kinded, register_inject_runtime,
};
use crate::services::turn_orchestrator::ActiveTurnKind;
use serde_json::json;
use std::sync::Arc;

fn message(channel: u64, text: &str, attachments: usize) -> serenity::Message {
    let mut message = serenity::Message::default();
    message.id = MessageId::new(channel + 100);
    message.channel_id = ChannelId::new(channel);
    message.author.id = serenity::UserId::new(200);
    message.author.name = "lane-user".into();
    message.content = text.into();
    message.attachments = (0..attachments)
        .map(|n| {
            serde_json::from_value(json!({
                "id": (channel + 1000 + n as u64).to_string(),
                "filename": format!("file-{n}.txt"), "size": 3,
                "url": "https://invalid.example/fixture", "proxy_url": ""
            }))
            .unwrap()
        })
        .collect();
    message
}

fn live<'a>(message: &'a serenity::Message, uploads: &'a [Upload]) -> LiveText<'a> {
    LiveText {
        channel_id: message.channel_id,
        parent: None,
        message,
        author_is_allowed_automation: false,
        text: &message.content,
        reply_context: None,
        has_reply_boundary: false,
        uploads,
        merge_consecutive: false,
    }
}

async fn seeded_runtime(channel: u64, pool: Option<sqlx::PgPool>) -> (Arc<SharedData>, InjectPane) {
    let shared = register_inject_runtime(&HealthRegistry::new(), &[channel], pool).await;
    shared.restart.reconcile_done.store(true, Relaxed);
    claim_kinded(&shared, channel, ActiveTurnKind::Background).await;
    (shared, InjectPane::new(channel, "all"))
}

async fn runtime(channel: u64) -> (TestPostgresDb, Arc<SharedData>, InjectPane) {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let (shared, pane) = seeded_runtime(channel, Some(pool)).await;
    (database, shared, pane)
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_pane_hands_back_without_losing_discord_input_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (offset, display) in ["exit 0", "printf '1\\n'", "exit 1"]
        .into_iter()
        .enumerate()
    {
        let channel = 7_414_100 + offset as u64;
        let (_database, shared, pane) = runtime(channel).await;
        let _gate = test_support::open_gate(channel);
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
        pane.set(
            "tmux",
            &r#"#!/bin/sh
d='@D@'
echo "$*" >> "$d/log"
case "$2" in
display-message) @DISPLAY@ ;;
capture-pane) exit 1 ;;
paste-buffer|send-keys) echo "$2" >> "$d/keys"; exit 1 ;;
esac
exit 0
"#
            .replace(
                "@D@",
                &pane.path("tmux").parent().unwrap().display().to_string(),
            )
            .replace("@DISPLAY@", display),
        );
        let message = message(channel, "after clear", 0);
        let result = attempt(&shared, &ProviderKind::Claude, &live(&message, &[])).await;
        assert!(
            matches!(
                result,
                Some(InjectAttempt::HandedBack {
                    veto: "pane_unavailable",
                    ..
                })
            ),
            "display={display}: {result:?}"
        );
        assert!(
            pane.keys().is_empty(),
            "unavailable pane must receive no keys"
        );
        let snapshot =
            crate::services::discord::mailbox_snapshot(&shared, message.channel_id).await;
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(snapshot.intervention_queue[0].message_id, message.id);
        assert_eq!(pane.alarm_count("busy_inject_unconfirmed"), 0);
    }
}

#[test]
fn bundle_handback_preserves_the_original_durable_reference_and_source_count() {
    use crate::services::cluster::attachment_transfer::{
        AttachmentMessageIdentity, uploads::BundleRef,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let message = message(7_196_110, "inspect both", 2);
    let uploads = [Upload::Bundle(BundleRef {
        bundle_id: uuid::Uuid::from_u128(7196),
        identity: AttachmentMessageIdentity {
            provider: "claude".into(),
            channel_id: message.channel_id.to_string(),
            user_msg_id: message.id.to_string(),
        },
        source_count: 2,
    })];
    let live = live(&message, &uploads);
    assert_eq!(
        readiness(&live),
        None,
        "one bundle represents both completed files"
    );
    let (queued, _) = handback(&live);
    assert_eq!(
        queued.pending_uploads, uploads,
        "queue keeps portable references"
    );
    assert_eq!(queued.text, message.content);
}
