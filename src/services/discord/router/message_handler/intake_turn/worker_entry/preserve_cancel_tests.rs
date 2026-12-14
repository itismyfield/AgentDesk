//! A claimed intake's preservation decision reaches the turn it executes: a start called off after
//! it claimed the channel hands its input back to the queue still marked to outlive a cancel.

use crate::services::discord::router::message_handler::provider_dispatch::producer_error_test_support::{
    block_on_foreign_row, blocked_pipe_root, pipe_shared,
};
use super::*;
use crate::services::discord::admin_host_guard::tests::api_child;
use crate::services::discord::inflight;
use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
use axum::http::Method;
use std::sync::atomic::{AtomicU64, Ordering};

const TS: &str = "2026-11-05T00:00:00+00:00";

fn child(test: &str) -> bool {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    api_child(
        test.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap_or(test),
    )
}

/// What the queue holds for `message` after its start was called off: in memory, and as a
/// restart reads it back from disk. `None` when the input is gone.
struct Handback {
    live: Option<bool>,
    persisted: Option<bool>,
}

/// Claude pipe channels whose durable inflight row belongs to an external turn, so a start there
/// claims the channel, is refused by that row, and hands its input back.
struct Host {
    discord: MockDiscord,
    shared: Arc<SharedData>,
    _workspace: tempfile::TempDir,
    _env: [crate::config::TestEnvVarGuard; 3],
    _root: crate::config::TestRuntimeRootGuard,
}

impl Host {
    async fn new(channels: &[ChannelId]) -> Self {
        let (root, env) = blocked_pipe_root();
        let next = AtomicU64::new(980_001);
        let discord = MockDiscord::start_with(Arc::new(move |method: &Method, path: &str| {
            let channel: u64 = path
                .strip_prefix("/api/v10/channels/")?
                .strip_suffix("/messages")?
                .parse()
                .ok()?;
            (*method == Method::POST).then(|| {
                let id = next.fetch_add(1, Ordering::SeqCst);
                (200, message_json(id, channel, 1, "", TS))
            })
        }))
        .await;
        let shared = pipe_shared(discord.port).await;
        let workspace = tempfile::tempdir().unwrap();
        for &channel in channels {
            block_on_foreign_row(
                &shared,
                channel,
                format!("preserve-cancel-{channel}"),
                workspace.path(),
            )
            .await;
        }
        Self {
            discord,
            shared,
            _workspace: workspace,
            _env: env,
            _root: root,
        }
    }

    /// The claimed request through the real worker entry, then what its queue keeps.
    async fn refused_start(&self, channel: ChannelId, preserve_on_cancel: bool) -> Handback {
        let message = MessageId::new(channel.get() + 1);
        let request = IntakeRequest {
            intake_outbox_id: None,
            channel_id: channel,
            user_msg_id: message,
            source_message_ids: vec![message],
            busy_followup_retry_user_msg_id: message,
            request_owner: UserId::new(7),
            request_owner_name: "owner".into(),
            user_text: "keep this instruction".into(),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: Some(false),
            turn_kind: TurnKind::Foreground,
            preserve_on_cancel,
        };
        let entry =
            execute_intake_turn_core(&self.discord.http, &self.shared, "", request, Vec::new());
        tokio::time::timeout(std::time::Duration::from_secs(30), entry)
            .await
            .expect("intake returns")
            .expect("a called-off start keeps its input instead of failing");
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get());
        assert!(
            row.is_some_and(|row| row.turn_source == inflight::TurnSource::ExternalInput),
            "the start was called off by the external row"
        );
        let marked = |queue: &[crate::services::turn_orchestrator::Intervention]| {
            let [item] = queue else {
                panic!("the input is queued once: {queue:?}")
            };
            assert_eq!(item.message_id, message);
            Some(item.preserve_on_cancel())
        };
        let live = crate::services::discord::mailbox_snapshot(&self.shared, channel)
            .await
            .intervention_queue;
        let (disk, _) = crate::services::turn_orchestrator::load_pending_queues(
            &ProviderKind::Claude,
            &self.shared.token_hash,
        );
        Handback {
            live: marked(&live),
            persisted: disk.get(&channel).and_then(|queue| marked(queue)),
        }
    }
}

async fn preserved_and_unpreserved_handbacks() {
    let (kept, plain) = (ChannelId::new(7_344_701), ChannelId::new(7_344_711));
    let host = Host::new(&[kept, plain]).await;
    let preserved = host.refused_start(kept, true).await;
    assert_eq!(
        (preserved.live, preserved.persisted),
        (Some(true), Some(true)),
        "a preserved input stays marked to outlive a cancel, in memory and on disk"
    );
    let unpreserved = host.refused_start(plain, false).await;
    assert_eq!(
        (unpreserved.live, unpreserved.persisted),
        (Some(false), Some(false)),
        "an unpreserved input keeps the plain cancel behavior"
    );
    for channel in [kept, plain] {
        host.shared.mailboxes.remove_fixture_for_test(channel);
    }
}

#[tokio::test]
async fn a_called_off_start_requeues_its_input_with_the_preservation_it_was_claimed_with() {
    let name = concat!(
        module_path!(),
        "::a_called_off_start_requeues_its_input_with_the_preservation_it_was_claimed_with"
    );
    if !child(name) {
        return;
    }
    preserved_and_unpreserved_handbacks().await;
}
