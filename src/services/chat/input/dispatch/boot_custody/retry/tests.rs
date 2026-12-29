use crate::config::TestRuntimeRootGuard;
use crate::domain::human_input::native_source::Source as NativeSource;
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::input::dispatch::boot_custody::test_support::*;
use crate::services::chat::{
    ProviderKind, SharedData, mailbox_ops::mailbox_custody_pending as still_pending,
};
use crate::services::chat::{make_shared_data_for_tests, terminal::relay_e2e::discord_mock};
use crate::services::cluster::intake_router_hook::TransientIntake;
use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    native_settlement::{AttemptId, Receipt, ReceiptKind},
    queued_head::v2_types::PreparedPayload,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU8},
    time::Duration,
};

const FRAME: &str = "held original";

struct Fixture {
    shared: Arc<SharedData>,
    mailbox: ChannelMailboxHandle,
    channel: ChannelId,
    input: MessageId,
    item: PendingQueueItem,
    journal: PathBuf,
    _rest: crate::services::chat::shared_state::test_rest::Guard,
    state: discord_mock::DiscordMockState,
    _server: tokio::task::JoinHandle<()>,
    _runtime: TestRuntimeRootGuard,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self._server.abort();
    }
}

impl Fixture {
    async fn new(provider: ProviderKind, id: u64, thread: bool) -> Self {
        use crate::services::turn_orchestrator::test_support::queue_item;
        let runtime = TestRuntimeRootGuard::with_isolated_config();
        let mut shared = make_shared_data_for_tests();
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = provider.clone();
        data.restart.current_generation = 1;
        let channel = ChannelId::new(id);
        let input = MessageId::new(940_487_400_000_000 + id % 10);
        let item: PendingQueueItem = queue_item(id, input.get(), 7, 1, FRAME);
        let persistence =
            crate::services::chat::queue_dispatch::persistence_context(&shared, &provider, channel);
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let queued = item.clone();
        mailbox
            .v2_request(move |slot| {
                assert!(slot.as_mut().unwrap().enqueue(&queued)?);
                Ok(())
            })
            .await
            .unwrap();
        let journal = journal_path(&shared, &provider, channel, input).unwrap();
        update_notice(&journal, |_| false).await.unwrap();
        let state = discord_mock::DiscordMockState::new();
        if thread {
            state.allow_guild_channel(id - 1, "parent");
            state.add_thread(id, id - 1);
        } else {
            state.allow_guild_channel(id, "custody");
        }
        let (proxy, _, server) = discord_mock::start(state.clone()).await;
        let http = poise::serenity_prelude::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build();
        Self {
            _runtime: runtime,
            shared,
            mailbox,
            channel,
            input,
            item,
            journal,
            _rest: crate::services::chat::shared_state::test_rest::install(Arc::new(http)),
            state,
            _server: server,
        }
    }

    async fn keyed(&self, retained: bool) -> (AttemptId, u64) {
        let root = self._runtime.path().canonicalize().unwrap();
        crate::services::chat::finish::native_prepare::fixtures::activate(&self.shared, &root);
        let transcript = root.join("receipt-fixture.jsonl");
        let row = match self.shared.provider {
            ProviderKind::Codex => {
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":FRAME}]}})
            }
            _ => json!({"type":"user","uuid":"own","message":{"content":FRAME}}),
        };
        let row = format!("{row}\n");
        std::fs::write(&transcript, &row).unwrap();
        let meta = std::fs::metadata(&transcript).unwrap();
        let source = NativeSource {
            origin: NativeSource::origin(
                json!({"host":"herdr_core","owner":"fixture-pane","root":root,"execution_nonce":"fixture-run"}),
                self.shared.provider.as_str().into(),
                "fixture-session".into(),
                transcript,
            ),
            file: [meta.dev(), meta.ino()],
            offset: 0,
            binding_watermark: None,
        };
        let attempt = serde_json::from_value(
            json!({"nonce":"fixture-attempt", "provider":source.provider,
            "target":source.target,"source":{"kind":"existing","session_id":source.session_id,
            "transcript":source.transcript,"file":source.file,"offset":0}}),
        )
        .unwrap();
        let intent = Intent::Primary(Episode {
            user_message_id: self.input.get(),
            generation: 1,
            turn_nonce: "fixture-turn".into(),
            extra: Default::default(),
        });
        let key = self
            .mailbox
            .v2_request(move |slot| {
                slot.as_mut().unwrap().reserve(
                    attempt,
                    PreparedPayload {
                        frame: FRAME.into(),
                        digest: format!("{:x}", Sha256::digest(FRAME.as_bytes())),
                        attribution: intent.attribution(&[]),
                        followers: Vec::new(),
                    },
                )
            })
            .await
            .unwrap();
        let owners = self.shared.restart.native_channel_owners.get().unwrap();
        let owner = owners.channel(self.channel.get()).await.unwrap();
        let mut store = owner.lock().await;
        let (id, permit) = store
            .prepare_first_key(&self.mailbox, &key, &self.item, 10_000)
            .await
            .unwrap();
        drop(permit.consume(&key).unwrap());
        let end = row.len() as u64;
        drop(store);
        owners
            .bind_source(self.channel.get(), &id, source, 1)
            .await
            .unwrap();
        self.mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .approve_native_first_key(&key, &|| 10_000)
            })
            .await
            .unwrap();
        let mut store = owner.lock().await;
        store.authorize_first_key(&id).await.unwrap();
        if retained {
            store
                .retain_native_custody(&self.mailbox, &id)
                .await
                .unwrap();
        }
        (id, end)
    }

    async fn receive(&self, id: &AttemptId, end: u64) {
        let owner = self
            .shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .existing(self.channel.get())
            .await
            .unwrap()
            .unwrap();
        let mut store = owner.lock().await;
        let ticket = store.native_ticket(id).unwrap();
        let bound = store
            .settlement()
            .attempt(id)
            .unwrap()
            .phase
            .source()
            .unwrap();
        let receipt = Receipt {
            source: bound.source.clone(),
            generation: bound.generation,
            kind: ReceiptKind::User,
            row: 0,
            end,
        };
        assert!(
            store
                .record_exact_receipt(
                    id,
                    &ticket,
                    receipt,
                    "own",
                    &format!("{:x}", Sha256::digest(FRAME.as_bytes())),
                    end
                )
                .await
                .unwrap()
        );
        assert!(
            store
                .settlement()
                .attempt(id)
                .unwrap()
                .phase
                .outcome()
                .is_none()
        );
    }

    async fn post(&self, reason: TransientIntake) -> bool {
        deliver_notice(
            &self.journal,
            &self.shared,
            &self.shared.provider,
            (self.channel, self.input, Some(reason)),
        )
        .await
        .unwrap()
    }

    async fn clear(&self) -> bool {
        clear_notice(&self.journal, &self.shared, self.channel, self.input)
            .await
            .unwrap()
    }

    fn visible(&self) -> usize {
        self.state.visible_delivery_count(NOTICE_TEXT)
            + self.state.visible_delivery_count(STARTING_NOTICE_TEXT)
    }

    async fn restart(&mut self) {
        let mut fresh = make_shared_data_for_tests();
        let data = Arc::get_mut(&mut fresh).unwrap();
        data.provider = self.shared.provider.clone();
        data.token_hash = self.shared.token_hash.clone();
        data.restart.current_generation = 2;
        self.shared.mailboxes.remove_fixture_for_test(self.channel);
        self.mailbox = fresh.mailbox(self.channel);
        self.shared = fresh;
        let root = self._runtime.path().canonicalize().unwrap();
        crate::services::chat::finish::native_prepare::fixtures::activate(&self.shared, &root);
        let persistence = crate::services::chat::queue_dispatch::persistence_context(
            &self.shared,
            &self.shared.provider,
            self.channel,
        );
        assert_eq!(
            self.mailbox
                .v2_adopt_kept_file(&persistence, self.channel)
                .await,
            Ok(true)
        );
    }

    async fn resumed(&self) {
        let mode = AtomicU8::new(NOTICE_ONLY);
        let source = (self.channel, self.input, None);
        assert!(
            !tokio::time::timeout(
                Duration::from_secs(5),
                retry(
                    &self.shared,
                    &self.shared.provider,
                    source,
                    Some(self.journal.clone()),
                    &mode
                )
            )
            .await
            .unwrap()
        );
    }
}

#[tokio::test]
async fn claude_received_head_cannot_post_when_notice_is_due() {
    let f = Fixture::new(ProviderKind::Claude, 73679101, false).await;
    let (id, end) = f.keyed(false).await;
    assert_eq!(
        still_pending(&f.shared, f.channel, f.input).await,
        Some(true)
    );
    f.receive(&id, end).await;
    assert!(
        f.mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.head_injection.is_some()))
            .await
            .unwrap()
    );
    assert_eq!(
        still_pending(&f.shared, f.channel, f.input).await,
        Some(false)
    );
    assert!(!f.post(TransientIntake::WriterStarting).await);
    f.resumed().await;
    assert!(f.state.channel_posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn codex_received_retained_input_clears_the_restored_post_before_turn_end() {
    for (channel, card) in [(73679102, false), (73679105, true)] {
        let mut f = Fixture::new(ProviderKind::Codex, channel, false).await;
        let (id, end) = f.keyed(true).await;
        assert!(f.post(TransientIntake::WriterStarting).await);
        assert_eq!(f.visible(), 1);
        let (notice, _) = update_notice(&f.journal, |_| false).await.unwrap();
        let Delivery::Posted(posted) = notice.delivery else {
            panic!("notice not recorded")
        };
        let mut visible = discord_mock::history_message_json(posted, STARTING_NOTICE_TEXT, true);
        visible["channel_id"] = json!(f.channel.to_string());
        if card {
            visible["message_reference"] = json!({"type":0,"message_id":f.input.to_string(),"channel_id":f.channel.to_string()});
            visible["content"] = json!("");
            visible["components"] =
                json!([{"type":17,"components":[{"type":10,"content":STARTING_NOTICE_TEXT}]}]);
            let mut other = visible.clone();
            other["id"] = json!((posted + 1).to_string());
            other["components"][0]["components"][0]["content"] = json!("다른 답글");
            f.state.seed_history_message(other);
            let mut foreign = visible.clone();
            foreign["id"] = json!((posted + 2).to_string());
            foreign["author"]["id"] = json!("10002");
            f.state.seed_history_message(foreign);
        } else {
            visible["embeds"] = json!([{"footer":{"text":format!("hold-{}", f.input)}}]);
        }
        f.state.seed_history_message(visible);
        update_notice(&f.journal, |notice| {
            notice.delivery = Delivery::ReservedMarked;
            true
        })
        .await
        .unwrap();
        f.receive(&id, end).await;
        f.restart().await;
        assert!(
            f.mailbox
                .v2_request(|slot| Ok(!slot.as_ref().unwrap().snapshot.retained_inputs.is_empty()))
                .await
                .unwrap()
        );
        f.resumed().await;
        assert_eq!(f.visible(), 0);
        assert_eq!(f.state.deleted(), vec![posted]);
    }
}

#[tokio::test]
async fn agy_writer_starting_notice_is_posted_once_and_cleared_on_handoff() {
    let f = Fixture::new(ProviderKind::Antigravity, 73679103, false).await;
    assert!(f.post(TransientIntake::WriterStarting).await);
    assert!(f.post(TransientIntake::WriterStarting).await);
    assert_eq!(
        f.state.channel_posts.lock().unwrap().as_slice(),
        &[(f.channel.get(), STARTING_NOTICE_TEXT.to_owned())]
    );
    f.mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            assert!(owner.grant_front(&front)?);
            owner.claim_turn(front.1.message_id, &front).unwrap();
            owner
                .hand_off_claimed((&front, owner.claim_number()), 0)
                .map_err(String::from)
        })
        .await
        .unwrap();
    assert!(f.clear().await);
    assert_eq!(f.visible(), 0);
}

#[tokio::test]
async fn thread_without_a_receipt_still_posts_one_writer_starting_notice() {
    let f = Fixture::new(ProviderKind::Claude, 73679104, true).await;
    f.keyed(true).await;
    assert_eq!(
        still_pending(&f.shared, f.channel, f.input).await,
        Some(true)
    );
    assert!(f.post(TransientIntake::WriterStarting).await);
    assert!(f.post(TransientIntake::WriterStarting).await);
    assert!(!f.clear().await);
    assert_eq!(
        f.state.channel_posts.lock().unwrap().as_slice(),
        &[(f.channel.get(), STARTING_NOTICE_TEXT.to_owned())]
    );
    assert_eq!(f.visible(), 1);
}
