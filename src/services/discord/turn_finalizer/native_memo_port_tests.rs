use super::native_redesign_red::{r3_keyed, r3_reserve};
use super::{Fixture, SupplyCapture, b2b_active, b2b_row, b2b_shared, supply_rows};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::discord::{
    SharedData, shared_state::ChannelOwners,
    turn_completion_events::subscribe_turn_completion_events,
    turn_finalizer::native_effects::port_for_tests,
};
use crate::services::tui_input::human_frame::history::v2::{Registry, Source};
use crate::services::tui_o::{
    shadow::{SourceId, SourceRange},
    writer::{actor::native_input::NativePort, input_notices::NoticeOrigin},
};
use crate::services::turn_orchestrator::{
    native_settlement::{AttemptId, AttemptPhase, Disposition, boot::ActivationRoot},
    queued_head::v2_types::AttemptRef,
};
use adk_discord::services::discord::native_owners::ChannelOwner;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Write, os::unix::fs::MetadataExt, path::Path, sync::Arc};

fn activate(runtime: &Path, pool: Option<sqlx::PgPool>) -> (OwnedRuntimeRoot, Arc<SharedData>) {
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let mut shared = b2b_shared(pool);
    let namespace = format!("claude/{}", shared.token_hash);
    let root = ActivationRoot::activate(&singleton, runtime, &namespace, || Ok(())).unwrap();
    assert!(
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .native_channel_owners
            .set(ChannelOwners::new(root).unwrap())
            .is_ok()
    );
    (singleton, shared)
}

struct Rig {
    owner: Arc<ChannelOwner>,
    fixture: Fixture,
    id: AttemptId,
    key: AttemptRef,
    capture: SupplyCapture,
    port: NativePort,
}

impl Rig {
    async fn new(root: &Path, shared: &Arc<SharedData>, channel: u64, withdraw: bool) -> Self {
        let transcript = root.join(format!("{channel}.jsonl"));
        std::fs::write(&transcript, b"").unwrap();
        let metadata = std::fs::metadata(&transcript).unwrap();
        let source = Source {
            target: json!({
                "host":"herdr", "root":root, "owner":"fixture-pane", "execution_nonce":"incarnation-1"
            }),
            provider: "claude".into(),
            session_id: "native".into(),
            transcript,
            file: [metadata.dev(), metadata.ino()],
            offset: 0,
            binding_watermark: None,
        };
        super::terminal::bound_herdr_session(shared, channel, &source.target).await;
        let (id, key) = r3_reserve(
            shared,
            channel,
            &format!("native-port-{channel}"),
            &source,
            true,
            true,
        )
        .await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners
            .bind_source_for_tests(channel, &id, source, 1)
            .await
            .unwrap();
        let owner = owners.channel(channel).await.unwrap();
        let ticket = owner.lock().await.native_ticket(&id).unwrap();
        let fixture = Fixture {
            history: Registry::at(root.join("frames.json")),
            ticket,
            input: Value::Null,
        };
        supply_rows(&fixture, withdraw, true);
        b2b_active(&fixture, shared).await;
        b2b_row(&fixture);
        let capture = SupplyCapture::new(&fixture, &root.join(format!("capture-{channel}")), true);
        let port = port_for_tests(channel, shared.clone(), capture.bindings.clone());
        Self {
            owner,
            fixture,
            id,
            key,
            capture,
            port,
        }
    }

    async fn phase(&self) -> AttemptPhase {
        self.owner
            .lock()
            .await
            .settlement()
            .attempt(&self.id)
            .unwrap()
            .phase
            .clone()
    }

    async fn receipts(&self) -> Vec<String> {
        self.owner
            .lock()
            .await
            .native_evidence_registrations()
            .into_iter()
            .find(|registration| registration.ticket.key == self.fixture.ticket.key)
            .unwrap()
            .receipts
            .clone()
    }
}

pub(super) fn origin(fixture: &Fixture, end: u64) -> NoticeOrigin {
    let source = fixture.ticket.source.as_ref().unwrap();
    NoticeOrigin {
        record: SourceRange {
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
            start: 0,
            end,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "incarnation-1".into(),
    }
}

async fn poll(capture: &mut SupplyCapture, port: &NativePort) {
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(port).await;
}

#[tokio::test(start_paused = true)]
async fn idle_native_retries_skip_the_mailbox_observation_without_custody() {
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::ChannelId;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let (singleton, shared) = activate(&root, None);
    let channel = ChannelId::new(73369830);
    let owner = shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .channel(channel.get())
        .await
        .unwrap();
    let revision = owner.lock().await.settlement().revision();
    assert!(owner.lock().await.settlement().attempts().next().is_none());
    drop(shared.mailbox(channel));
    let mut barrier = shared.mailboxes.install_health_barrier_for_test(channel);
    await_within(shared.mailbox(channel).try_snapshot(), WAIT_CAP)
        .await
        .unwrap();
    barrier.first_answered().await;

    let bindings = ChannelBindingLog::new(channel.get(), ShadowProvider::Claude);
    let port = port_for_tests(channel.get(), shared, Arc::new(bindings));
    for _ in 0..2 {
        await_within(port.inner.retry(), WAIT_CAP).await;
    }
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    drop(port);
    drop(barrier);
    drop(owner);
    drop(singleton);
}

#[tokio::test]
async fn a_cleanup_left_by_a_failed_submit_is_finished_by_the_kept_ports_retry_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, Some(pool.clone()));
    let channel = 83_850_022;
    let mut rig = Rig::new(&root, &shared, channel, true).await;
    r3_keyed(&shared, channel, &rig.id, &rig.key).await;
    let mut events = subscribe_turn_completion_events(&shared);

    sqlx::query(
        "ALTER TABLE message_outbox ADD CONSTRAINT reject_fixture_notice \
         CHECK (source <> 'retained_input_notice')",
    )
    .execute(&pool)
    .await
    .unwrap();
    poll(&mut rig.capture, &rig.port).await;
    let AttemptPhase::OutcomeCommitted {
        outcome,
        withdrawal_notice_acked: false,
        ..
    } = rig.phase().await
    else {
        panic!("the withdrawal must stay durably owed");
    };
    assert_eq!(outcome.disposition, Disposition::Withdrawn);
    assert!(events.try_recv().is_err());

    sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT reject_fixture_notice")
        .execute(&pool)
        .await
        .unwrap();
    poll(&mut rig.capture, &rig.port).await;
    assert!(matches!(
        rig.phase().await,
        AttemptPhase::Retired {
            disposition: Disposition::Withdrawn,
            ..
        }
    ));
    assert!(events.try_recv().unwrap().queue_is_eligible());
    poll(&mut rig.capture, &rig.port).await;
    assert!(events.try_recv().is_err());
    let notices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM message_outbox WHERE target = $1 AND source = 'retained_input_notice'",
    )
    .bind(format!("channel:{channel}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notices, 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_cut_source_submits_nothing_until_a_reopened_seed_reads_new_rows_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, Some(pool.clone()));
    let channel = 83_850_021;
    let mut rig = Rig::new(&root, &shared, channel, false).await;
    poll(&mut rig.capture, &rig.port).await;
    assert!(rig.capture.sources.native_reductions() > 0 && rig.receipts().await.is_empty());
    r3_keyed(&shared, channel, &rig.id, &rig.key).await;

    let path = rig
        .fixture
        .ticket
        .source
        .as_ref()
        .unwrap()
        .transcript
        .clone();
    let bytes = std::fs::read(&path).unwrap();
    let kept = bytes
        .iter()
        .enumerate()
        .filter_map(|(at, byte)| (*byte == b'\n').then_some(at + 1))
        .nth(1)
        .unwrap();
    let mut file = std::fs::File::options().append(true).open(path).unwrap();
    file.set_len(kept as u64).unwrap();
    let before = rig.owner.lock().await.settlement().revision();
    let capture = &mut rig.capture;
    capture.sources.follow(&mut capture.writer).unwrap();
    let read =
        capture
            .sources
            .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed);
    assert!(read.is_err());
    capture.sources.offer_native(&rig.port).await;
    assert_eq!(rig.owner.lock().await.settlement().revision(), before);
    assert!(rig.receipts().await.is_empty());

    let user = json!({"type":"user","uuid":"again","sessionId":"native","message":{"content":"한국어 원본 입력"}});
    let end = json!({"type":"system","subtype":"turn_duration"});
    write!(file, "{user}\n{end}\n").unwrap();
    let prefix = hex::encode(Sha256::digest(&bytes[..kept]));
    let mut reopened = SupplyCapture::resume_at(
        &rig.fixture,
        &root.join("reopened-store"),
        true,
        kept as u64,
        prefix,
    );
    let port = port_for_tests(channel, shared, reopened.bindings.clone());
    poll(&mut reopened, &port).await;
    assert_eq!(rig.receipts().await, ["again"]);
    assert!(matches!(
        rig.phase().await,
        AttemptPhase::Retired {
            disposition: Disposition::Executed,
            ..
        }
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn the_ports_registry_generation_holds_while_idle_and_moves_on_a_write() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let (_singleton, shared) = activate(&root, None);
    let channel = 83_850_061;
    let rig = Rig::new(&root, &shared, channel, false).await;
    let origin = origin(&rig.fixture, 0);
    let initial = rig.port.inner.snapshot(origin.clone()).await.unwrap();
    assert_eq!(initial.registrations.len(), 1);
    assert_eq!(initial.registry_revisions.len(), 1);
    let again = rig.port.inner.snapshot(origin.clone()).await.unwrap();
    assert!(Arc::ptr_eq(&initial.registrations, &again.registrations));
    let known = Some(initial.registry_revisions.as_slice());
    let work_stamp = || rig.port.inner.work_stamp();
    let first = std::task::Poll::Ready(Some(initial.registry_revisions[0]));
    assert_eq!(work_stamp(), first);
    for _ in 0..3 {
        assert!(
            rig.port
                .inner
                .snapshot_since(origin.clone(), known)
                .await
                .unwrap()
                .is_none()
        );
    }

    let other = Rig::new(&root, &shared, channel + 1, false).await;
    r3_keyed(&shared, channel + 1, &other.id, &other.key).await;
    assert_eq!(work_stamp(), first);
    assert!(
        rig.port
            .inner
            .snapshot_since(origin.clone(), known)
            .await
            .unwrap()
            .is_none()
    );

    r3_keyed(&shared, channel, &rig.id, &rig.key).await;
    let owner = shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .opened(channel)
        .unwrap();
    let lock = owner.lock().await;
    assert!(work_stamp().is_pending());
    drop(lock);
    let next = rig
        .port
        .inner
        .snapshot_since(origin, known)
        .await
        .unwrap()
        .expect("this channel has new committed evidence");
    assert_ne!(next.registry_revisions, initial.registry_revisions);
    assert_eq!(
        work_stamp(),
        std::task::Poll::Ready(Some(next.registry_revisions[0]))
    );
    assert!(!Arc::ptr_eq(&initial.registrations, &next.registrations));
    assert!(!initial.registrations[0].candidate && next.registrations[0].candidate);
    assert_eq!(next.registrations.len(), 1);
    assert_eq!(next.registrations[0].ticket, rig.fixture.ticket);
}

#[tokio::test]
async fn direct_safety_observations_without_tickets_post_and_retire_one_mock_card() {
    use crate::services::discord::shared_state::test_rest;
    use crate::services::tui_o::{
        shadow::ShadowProvider,
        writer::{
            actor::native_input::SafetyObservation,
            binding::{
                BindingCause, BindingEvent, BindingEvents, BindingEvidence, BindingRecord,
                BindingTarget,
            },
        },
    };

    struct Bound(BindingEvent);

    impl BindingEvents for Bound {
        fn binding_events_since(&self, _: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
            Ok((after < self.0.seq)
                .then(|| self.0.clone())
                .into_iter()
                .collect())
        }

        fn subscribe(&self, _: u64) -> tokio::sync::watch::Receiver<u64> {
            tokio::sync::watch::channel(self.0.seq).1
        }
    }

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().canonicalize().unwrap();
    let (_authority, shared) = activate(&root, None);
    let owners = shared.restart.native_channel_owners.get().unwrap();
    let channel = 88_808;
    let source = SourceId {
        path: root.join("direct.jsonl"),
        session_id: "direct".into(),
        dev: 1,
        ino: 1,
    };
    let now = chrono::Utc::now();
    let bindings = Arc::new(Bound(BindingEvent {
        seq: 1,
        channel_id: channel,
        provider: ShadowProvider::Claude,
        tmux_session: "pane".into(),
        execution_nonce: "direct".into(),
        record: BindingRecord::Bound {
            old: None,
            new: BindingTarget::Source(source.clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: "startup".into(),
                received_at: now,
                reclaims: false,
            },
        },
        committed_at: now,
    }));
    let observation = |at, key: Option<&str>| SafetyObservation {
        origin: NoticeOrigin {
            record: SourceRange {
                source: source.clone(),
                start: at,
                end: at + 1,
            },
            logical_session: "pane".into(),
            binding_seq: 1,
            execution_nonce: "direct".into(),
        },
        refusal_key: key.map(str::to_owned),
    };
    let (requests, _mock) = test_rest::recording_mock(80_001, channel).await;
    let port = port_for_tests(channel, shared.clone(), bindings);
    let invalidated = port.inner.safety_epoch().unwrap();
    drop(crate::services::herdr_launch::clear_epoch::begin_clear(
        "claude",
        &shared.token_hash,
        channel,
    ));
    port.inner
        .safety_observations(
            invalidated,
            vec![observation(0, Some("stale#safety_classifier"))],
        )
        .await;
    assert!(!owners.knows(channel));
    port.inner
        .safety_observations(
            port.inner.safety_epoch().unwrap(),
            vec![observation(1, Some("a#safety_classifier"))],
        )
        .await;
    let owner = owners
        .opened(channel)
        .expect("direct observation opens its channel");
    assert!(owner.lock().await.settlement().attempts().next().is_none());
    assert!(requests.lock().unwrap().is_empty());
    port.inner
        .safety_observations(
            port.inner.safety_epoch().unwrap(),
            vec![
                observation(1, Some("a#safety_classifier")),
                observation(2, Some("b#safety_classifier")),
            ],
        )
        .await;
    let wait_for = |n| {
        let requests = requests.clone();
        async move {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while requests.lock().unwrap().len() < n {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait_for(1).await;
    port.inner
        .safety_observations(
            port.inner.safety_epoch().unwrap(),
            vec![observation(3, None)],
        )
        .await;
    wait_for(2).await;
    assert_eq!(
        *requests.lock().unwrap(),
        [("POST".into(), 80_001), ("PATCH".into(), 80_001)]
    );
    assert!(owner.lock().await.settlement().attempts().next().is_none());
}
