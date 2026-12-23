use super::*;
use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
use crate::services::discord::{
    native_owners::ChannelOwner, queue_dispatch::persistence_context, shared_state::ChannelOwners,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
use crate::services::turn_orchestrator::{
    BindingIntent, ChannelMailboxHandle, PendingQueueItem,
    native_settlement::{AttemptId, AttemptPhase, boot::ActivationRoot},
    queued_head::v2_types::{AttemptRef, PreparedPayload},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[test]
fn claude_origin_reuses_the_index_until_binding_file_changes() {
    use crate::services::tui_o::{shadow::SourceRange, writer::input_notices::NoticeOrigin};
    use dedupe::binding_events as p5;
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let _root = BindingRoot::enter(Some(dir.path()));
    let channel = 9_054_832;
    let path = p5::log_path(channel).unwrap().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let source = SourceId {
        session_id: "claude-fixture".into(),
        path: dir.path().join("transcript.jsonl"),
        dev: 1,
        ino: 7,
    };
    let origin = NoticeOrigin {
        record: SourceRange {
            source: source.clone(),
            start: 0,
            end: 1,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "fixture-run".into(),
    };
    let at = chrono::Utc::now();
    let event = p5::BindingEvent {
        seq: 1,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: origin.logical_session.clone(),
        execution_nonce: Some(origin.execution_nonce.clone()),
        old: None,
        new: p5::BindingTarget::Source(source.clone()),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: at,
        },
        committed_at: at,
    };
    let line = format!("{}\n", serde_json::to_string(&event).unwrap());
    std::fs::write(&path, &line).unwrap();
    let bindings = ChannelBindingLog::new(channel, ShadowProvider::Claude);
    let check = || super::super::check_origin(&bindings, &ProviderKind::Claude, channel, &origin);
    let first = bindings.native_bindings(channel).unwrap();
    for _ in 0..3 {
        check().unwrap();
        assert!(Arc::ptr_eq(
            &first,
            &bindings.native_bindings(channel).unwrap()
        ));
    }
    let updated = p5::BindingEvent {
        seq: 2,
        old: Some(source.clone()),
        new: p5::BindingTarget::Source(SourceId { dev: 2, ..source }),
        cause: p5::BindingCause::SameSessionVerified,
        evidence: p5::BindingEvidence {
            hook_event: Some("stop".into()),
            received_at: at,
        },
        ..event
    };
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(&updated).unwrap()).unwrap();
    drop(file);
    assert!(check().is_err());

    let appended = std::fs::read_to_string(&path).unwrap();
    let rewritten = appended.replace("\"dev\":2", "\"dev\":1");
    let modified =
        filetime::FileTime::from_last_modification_time(&std::fs::metadata(&path).unwrap());
    assert_ne!(rewritten, appended);
    std::fs::write(&path, rewritten).unwrap();
    filetime::set_file_mtime(&path, modified).unwrap();
    check().unwrap();

    let replacement = path.with_extension("replacement");
    std::fs::write(&replacement, appended).unwrap();
    filetime::set_file_mtime(&replacement, modified).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    assert!(check().is_err());
}

struct Fixture {
    _bindings: BindingRoot,
    shared: Arc<SharedData>,
    owner: Arc<ChannelOwner>,
    id: AttemptId,
    key: AttemptRef,
    ticket: Ticket,
    path: PathBuf,
    nonce: String,
    logical: String,
    _singleton: OwnedRuntimeRoot,
    _root: crate::config::TestRuntimeRootGuard,
}

fn activate(
    root: &Path,
    singleton: &OwnedRuntimeRoot,
    generation: u64,
    pool: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    let data = Arc::get_mut(&mut shared).unwrap();
    data.restart.current_generation = generation;
    let namespace = format!("claude/{}", data.token_hash);
    let active = ActivationRoot::activate(singleton, root, &namespace, || Ok(())).unwrap();
    assert!(
        data.restart
            .native_channel_owners
            .set(ChannelOwners::new(active).unwrap())
            .is_ok()
    );
    shared
}

async fn reserve(
    shared: &Arc<SharedData>,
    channel: u64,
    target: serde_json::Value,
    session: &str,
    path: &Path,
) -> (ChannelMailboxHandle, AttemptRef, PendingQueueItem) {
    let id_channel = ChannelId::new(channel);
    let mailbox = shared.mailbox(id_channel);
    let persistence = persistence_context(shared, &ProviderKind::Claude, id_channel);
    mailbox
        .v2_ensure_channel(&persistence, id_channel)
        .await
        .unwrap();
    let message = 8_000_000_000_081_489_971u64;
    let original: PendingQueueItem = serde_json::from_value(json!({
        "author_id":7,"message_id":message,"channel_id":channel,
        "source_message_ids":[message],"queued_generation":1,"text":"cold request"
    }))
    .unwrap();
    let episode = Episode {
        user_message_id: message,
        turn_nonce: "cold-episode".into(),
        generation: 1,
        extra: Default::default(),
    };
    let intent = Intent::Primary(episode).attribution(&[message.to_string()]);
    let attempt = serde_json::from_value(json!({
        "nonce":"cold-attempt","provider":"claude",
        "target":target,
        "source":{"kind":"pre_source","expected_session_id":session,"expected_transcript":path,"binding_watermark":null}
    }))
    .unwrap();
    let item = original.clone();
    let key = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.enqueue(&item)?);
            owner.reserve(
                attempt,
                PreparedPayload {
                    frame: "cold request".into(),
                    digest: hex::encode(Sha256::digest(b"cold request")),
                    attribution: intent,
                    followers: Vec::new(),
                },
            )
        })
        .await
        .unwrap();
    (mailbox, key, original)
}

fn launch(root: &Path, channel: u64) -> (String, String, String, PathBuf) {
    let logical = format!("cold-source-{}", uuid::Uuid::new_v4().simple());
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let session = uuid::Uuid::new_v4().to_string();
    let projects = root.join("projects");
    let path = projects.join("project").join(format!("{session}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let context = binding_context::BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: logical.clone(),
        channel_id: Some(channel),
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: binding_context::stable_host_identity(),
        expected_native_session_id: Some(session.clone()),
        launch_mode: "fresh".into(),
        provider_root: Some(projects),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    };
    binding_context::PreparedIncarnation::create(context).unwrap();
    let marker = std::path::PathBuf::from(session_host::session_temp_path(&logical, "spawn_nonce"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    dedupe::register_tmux_channel(&logical, channel);
    session_host::with_tmux_source_authority(&logical, |authority| {
        assert!(
            dedupe::pane_registration::register_claude_pane_under_source_authority(
                authority,
                channel,
                dedupe::TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    session_id: Some(session.clone()),
                    last_offset: 0,
                    relay_output_path: None,
                    input_fifo_path: None,
                    relay_last_offset: None,
                },
                dedupe::Record::Stat,
            )
            .is_some_and(dedupe::Persisted::published)
        );
    });
    (logical, nonce, session, path)
}

fn write_transcript(path: &Path, session: &str) {
    let user = json!({"type":"user","uuid":"cold-user","sessionId":session,"message":{"content":"cold request"}});
    let end = json!({"type":"system","subtype":"turn_duration"});
    std::fs::write(path, format!("{user}\n{end}\n")).unwrap();
}

impl Fixture {
    async fn new() -> Self {
        Self::for_host(crate::config::TestRuntimeRootGuard::new(), None, "herdr").await
    }

    async fn for_host(
        root: crate::config::TestRuntimeRootGuard,
        pool: Option<sqlx::PgPool>,
        host: &str,
    ) -> Self {
        let base = root.path().canonicalize().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let shared = activate(&base, &singleton, 1, pool);
        let bindings = BindingRoot::enter(Some(root.path()));
        let channel = 81_489_971;
        let (logical, nonce, session, path) = launch(root.path(), channel);
        let target_root = match host {
            "tmux" => session_host::current_tmux_owner_marker(),
            _ => "test-socket".to_owned(),
        };
        let target =
            json!({"host": host, "owner": logical, "root": target_root, "execution_nonce": nonce});
        if host == "herdr"
            && let Some(pool) = shared.pg_pool.as_ref()
        {
            use crate::db::dispatched_sessions::hosted_execution::test_support;
            let provider = shared.provider.as_str();
            test_support::insert_herdr_target(pool, provider, &shared.token_hash, channel, &target)
                .await;
        }
        let (mailbox, key, original) = reserve(&shared, channel, target, &session, &path).await;
        let owner = shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(channel)
            .await
            .unwrap();
        let (id, permit) = owner
            .lock()
            .await
            .prepare_first_key(&mailbox, &key, &original, 1)
            .await
            .unwrap();
        drop(permit.consume(&key).unwrap());
        let ticket = owner.lock().await.native_ticket(&id).unwrap();
        Self {
            _bindings: bindings,
            shared,
            owner,
            id,
            key,
            ticket,
            path,
            nonce,
            logical,
            _singleton: singleton,
            _root: root,
        }
    }

    fn mailbox(&self) -> ChannelMailboxHandle {
        self.shared.mailbox(ChannelId::new(self.ticket.channel_id))
    }

    fn bindings(&self) -> ChannelBindingLog {
        ChannelBindingLog::new(self.ticket.channel_id, ShadowProvider::Claude)
    }

    fn owners(&self) -> &ChannelOwners {
        self.shared.restart.native_channel_owners.get().unwrap()
    }

    async fn pin(&self) {
        pin_channel_source(&self.shared, &self.id.namespace, &self.ticket, &self.owner)
            .await
            .unwrap();
    }

    async fn bind(&self) -> Result<(), String> {
        bind_channel_pending(
            &self.shared,
            &self.bindings(),
            &self.id,
            &self.ticket,
            false,
        )
        .await
    }

    async fn keyed(&self) {
        let key = self.key.clone();
        let mailbox = self.mailbox();
        mailbox
            .v2_request(move |slot| slot.as_mut().unwrap().approve_native_first_key(&key, &|| 1))
            .await
            .unwrap();
        let mut owner = self.owner.lock().await;
        owner.authorize_first_key(&self.id).await.unwrap();
        owner
            .retain_native_custody(&mailbox, &self.id)
            .await
            .unwrap();
    }

    fn transcript(&self) {
        let session = self.ticket.key.session().unwrap();
        write_transcript(&self.path, session);
    }

    async fn intent(&self) -> Option<BindingIntent> {
        let ticket = self.ticket.clone();
        self.mailbox()
            .v2_request(move |slot| slot.as_ref().unwrap().source_binding(&ticket))
            .await
            .unwrap()
    }

    async fn stage(&self) -> Source {
        let intent = self.intent().await.unwrap();
        let bindings = self.bindings();
        resolve_pending(self.ticket.channel_id, &bindings, &self.ticket, &intent.pin).unwrap();
        let events = bindings
            .binding_events_since(self.ticket.channel_id, 0)
            .unwrap();
        let verified = bound_source(&events, &self.ticket, &intent.pin).unwrap();
        let source = Source {
            target: self.ticket.key.target(),
            provider: "claude".into(),
            session_id: verified.session_id,
            transcript: verified.path,
            file: [verified.dev, verified.ino],
            offset: intent.pin.offset,
            binding_watermark: None,
        };
        let (ticket, selected) = (self.ticket.clone(), source.clone());
        self.mailbox()
            .v2_request(move |slot| slot.as_mut().unwrap().select_source(&ticket, &selected))
            .await
            .unwrap();
        source
    }

    async fn saved(&self) -> Ticket {
        self.owner.lock().await.native_ticket(&self.id).unwrap()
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

    async fn assert_bound(&self) {
        let source = self.saved().await.source.unwrap();
        assert_eq!(source.offset, 0);
        assert_eq!(source.target, self.ticket.key.target());
        assert!(self.intent().await.is_none());
    }

    async fn reopen(self) -> Self {
        let Self {
            _bindings,
            shared,
            owner,
            id,
            key,
            ticket,
            path,
            nonce,
            logical,
            _singleton,
            _root,
        } = self;
        let pool = shared.pg_pool.clone();
        drop(owner);
        drop(shared);
        let base = _root.path().canonicalize().unwrap();
        let shared = activate(&base, &_singleton, 2, pool);
        let owner = shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(ticket.channel_id)
            .await
            .unwrap();
        Self {
            _bindings,
            shared,
            owner,
            id,
            key,
            ticket,
            path,
            nonce,
            logical,
            _singleton,
            _root,
        }
    }

    fn store_path(&self) -> PathBuf {
        self._root
            .path()
            .canonicalize()
            .unwrap()
            .join("runtime/native-settlement")
            .join(self.id.namespace.replace('/', "~"))
            .join(format!("{}.json", self.ticket.channel_id))
    }
}

#[tokio::test]
async fn native_8148_coldsource_binding_ack_refines_a_still_live_head_without_any_key() {
    let f = Fixture::new().await;
    f.pin().await;
    f.transcript();
    std::fs::write(
        f.store_path().with_file_name("42.json"),
        b"unrelated unreadable channel",
    )
    .unwrap();
    f.bind().await.unwrap();
    assert!(matches!(f.phase().await, AttemptPhase::Bound { .. }));
    f.mailbox()
        .v2_request(|slot| {
            assert!(
                slot.as_ref()
                    .unwrap()
                    .snapshot
                    .head_injection
                    .as_ref()
                    .unwrap()
                    .resolved_source
                    .is_some()
            );
            Ok(())
        })
        .await
        .unwrap();
    f.assert_bound().await;
}

#[tokio::test]
async fn native_8148_coldsource_history_ack_loss_then_control_is_idempotent() {
    for exact in [true, false] {
        let f = Fixture::new().await;
        f.pin().await;
        f.keyed().await;
        f.transcript();
        let source = f.stage().await;
        let seq = f.intent().await.unwrap().pin.binding_seq;
        let moved = f.path.with_extension("held");
        std::fs::rename(&f.path, &moved).unwrap();
        assert!(f.bind().await.is_err());
        assert!(f.intent().await.unwrap().selected.is_some());
        std::fs::rename(&moved, &f.path).unwrap();
        f.owners()
            .bind_source_for_tests(f.ticket.channel_id, &f.id, source, seq + u64::from(!exact))
            .await
            .unwrap();
        std::fs::rename(&f.path, &moved).unwrap();
        let before = f.owner.lock().await.settlement().revision();
        if exact {
            f.bind().await.unwrap();
            f.bind().await.unwrap();
            f.assert_bound().await;
        } else {
            assert!(f.bind().await.is_err());
            assert!(f.intent().await.unwrap().selected.is_some());
        }
        assert_eq!(f.owner.lock().await.settlement().revision(), before);
        assert!(matches!(
            f.phase().await,
            AttemptPhase::Keyed {
                source: Some(_),
                ..
            }
        ));
    }
}

#[tokio::test]
async fn native_8148_coldsource_foreign_lineage_is_rejected() {
    let f = Fixture::new().await;
    f.pin().await;
    f.transcript();
    let source = f.stage().await;
    let intent = f.intent().await.unwrap();
    let events = f
        .bindings()
        .binding_events_since(f.ticket.channel_id, 0)
        .unwrap();
    let mut wrong_nonce = f.ticket.clone();
    let mut key = wrong_nonce.key.to_value();
    key["attempt"]["target"]["execution_nonce"] = json!("foreign");
    wrong_nonce.key = key.into();
    assert!(bound_source(&events, &wrong_nonce, &intent.pin).is_err());
    let mut foreign = Vec::new();
    for (pointer, value) in [
        ("/attempt/nonce", json!("stale-attempt")),
        ("/attempt/target/root", json!("foreign-root")),
        ("/identity/sources/0/queued_generation", json!(2)),
        ("/identity/sources/0/message_id", json!(777)),
    ] {
        let mut ticket = f.ticket.clone();
        let mut key = ticket.key.to_value();
        *key.pointer_mut(pointer).unwrap() = value;
        ticket.key = key.into();
        foreign.push(ticket);
    }
    let mut ticket = f.ticket.clone();
    ticket.owning_episode.as_mut().unwrap().generation += 1;
    foreign.push(ticket);
    f.mailbox()
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let before = owner.json()?;
            for ticket in foreign {
                assert!(owner.select_source(&ticket, &source).is_err());
            }
            assert_eq!(owner.json()?, before);
            Ok(())
        })
        .await
        .unwrap();
    assert!(f.saved().await.source.is_none());
}

#[tokio::test]
async fn native_8148_coldsource_pending_successor_is_untouched() {
    let f = Fixture::new().await;
    f.pin().await;
    f.keyed().await;
    f.transcript();
    let marker = session_host::session_temp_path(&f.logical, "spawn_nonce");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let session = uuid::Uuid::new_v4().to_string();
    let path = f.path.with_file_name(format!("{session}.jsonl"));
    let mut context = binding_context::execution_context("claude", &f.nonce).unwrap();
    context.execution_nonce = nonce.clone();
    context.expected_native_session_id = Some(session.clone());
    binding_context::PreparedIncarnation::create(context).unwrap();
    std::fs::write(&marker, &nonce).unwrap();
    session_host::with_tmux_source_authority(&f.logical, |authority| {
        assert!(
            dedupe::pane_registration::register_claude_pane_under_source_authority(
                authority,
                f.ticket.channel_id,
                dedupe::TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    session_id: Some(session.clone()),
                    last_offset: 0,
                    relay_output_path: None,
                    input_fifo_path: None,
                    relay_last_offset: None,
                },
                dedupe::Record::Stat
            )
            .is_some_and(dedupe::Persisted::published)
        );
    });
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        "successor-episode".into(),
    )));
    let id = f.ticket.owning_episode.as_ref().unwrap().user_message_id + 1;
    f.shared
        .mailbox(ChannelId::new(f.ticket.channel_id))
        .restore_active_turn(
            actor.clone(),
            poise::serenity_prelude::UserId::new(7),
            id.into(),
        )
        .await;
    let mut row = crate::services::discord::inflight::InflightTurnState::new(
        ProviderKind::Claude,
        f.ticket.channel_id,
        None,
        7,
        id,
        id,
        "successor".into(),
        Some(session.clone()),
        Some(f.logical.clone()),
        Some(path.display().to_string()),
        None,
        0,
    );
    row.born_generation = 2;
    row.turn_nonce = Some("successor-episode".into());
    row.hosted_execution_nonce = Some(nonce.clone());
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    let runtime_before = dedupe::runtime_binding_for_tmux_session(&f.logical)
        .map(|b| (b.session_id, b.output_path, b.last_offset));
    let row_before = serde_json::to_value(
        crate::services::discord::inflight::load_inflight_state_read_only(
            &ProviderKind::Claude,
            f.ticket.channel_id,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(f.bind().await.is_err());
    assert_eq!(std::fs::read_to_string(marker).unwrap(), nonce);
    assert_eq!(
        dedupe::runtime_binding_for_tmux_session(&f.logical).map(|b| (
            b.session_id,
            b.output_path,
            b.last_offset
        )),
        runtime_before
    );
    assert!(Arc::ptr_eq(
        f.shared
            .mailbox(ChannelId::new(f.ticket.channel_id))
            .snapshot()
            .await
            .cancel_token
            .as_ref()
            .unwrap(),
        &actor
    ));
    assert_eq!(
        serde_json::to_value(
            crate::services::discord::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                f.ticket.channel_id
            )
            .unwrap()
        )
        .unwrap(),
        row_before
    );
    assert!(f.saved().await.source.is_none());
    assert!(f.intent().await.unwrap().selected.is_none());
}

#[tokio::test]
async fn native_8148_coldsource_selected_intent_retires_on_exact_not_sent() {
    let f = Fixture::new().await;
    f.pin().await;
    f.transcript();
    f.stage().await;
    let mut target = f.ticket.key.target();
    target["_attempt"] = f.ticket.key.to_value();
    let (_, proof) = crate::services::claude_tui::owner_input::capture_scope(
        "claude".into(),
        target,
        f.ticket.channel_id,
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| Ok(())),
        Arc::new(|_| Ok(())),
        || crate::services::claude_tui::owner_input::vetoed("fixture cold input withheld"),
    );
    let proof = proof.unwrap();
    f.owner
        .lock()
        .await
        .confirm_no_first_key(&f.id, &proof)
        .await
        .unwrap();
    let (key, ticket) = (f.key.clone(), f.ticket.clone());
    f.mailbox()
        .v2_request(move |slot| {
            let queue = slot.as_mut().unwrap();
            queue.ack_source(&ticket, None)?;
            queue.hold_not_sent(&key, proof)
        })
        .await
        .unwrap();
    f.owner.lock().await.ack_no_first_key(&f.id).await.unwrap();
    assert!(matches!(f.phase().await, AttemptPhase::NotSent { .. }));
    assert!(f.saved().await.source.is_none());
    assert!(f.intent().await.is_none());
    assert!(
        f.owner
            .lock()
            .await
            .authorize_first_key(&f.id)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn native_8148_coldsource_owner_only_and_unflushed_history_recover_after_restart() {
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Plan, Step, Watch,
    };

    for step in [Step::CreateTemp, Step::ParentSync] {
        let f = Fixture::new().await;
        f.pin().await;
        f.keyed().await;
        f.transcript();
        {
            let watch = Watch::new(
                &f.store_path(),
                Plan {
                    fail: vec![step],
                    ..Default::default()
                },
            );
            assert!(f.bind().await.is_err());
            assert!(watch.events().iter().any(|event| !event.ok));
            assert!(f.intent().await.unwrap().selected.is_some());
        }
        let f = f.reopen().await;
        f.owners()
            .recover_source_grants(f.ticket.channel_id, &f.owner)
            .await
            .unwrap();
        f.bind().await.unwrap();
        f.assert_bound().await;
        assert!(matches!(
            f.phase().await,
            AttemptPhase::Keyed {
                source: Some(_),
                ..
            }
        ));
    }
}

#[tokio::test]
async fn a_front_that_may_have_been_sent_is_never_listed_or_cancelled_as_waiting() {
    use crate::services::discord::queue_io::{
        mailbox_cancel_all_waiting, mailbox_cancel_queued_primary_message, waiting_inputs,
    };
    for bound in [false, true] {
        let f = Fixture::new().await;
        f.pin().await;
        if bound {
            f.transcript();
            f.bind().await.unwrap();
        }
        let (mailbox, channel) = (f.mailbox(), ChannelId::new(f.ticket.channel_id));
        let follower = serde_json::from_value(json!({
            "author_id":7,"message_id":2,"channel_id":channel.get(),
            "queued_generation":1,"text":"a waiting follower"
        }))
        .unwrap();
        let queued =
            mailbox.v2_request(move |slot| Ok(slot.as_mut().unwrap().enqueue(&follower)?));
        assert!(queued.await.unwrap());
        let listed = waiting_inputs::list_waiting_inputs(&mailbox).await.unwrap();
        assert_eq!(listed.iter().map(|i| i.message_id).collect::<Vec<_>>(), [2]);

        let front = poise::serenity_prelude::MessageId::new(f.key.identity.primary);
        let provider = ProviderKind::Claude;
        let single =
            mailbox_cancel_queued_primary_message(&f.shared, &provider, channel, front).await;
        assert!(single.removed.is_none() && single.persistence_error.is_none());
        let all = mailbox_cancel_all_waiting(&f.shared, &provider, channel).await;
        assert_eq!((all.queued.len(), all.kept, all.error), (1, 1, None));
        assert!(!matches!(f.phase().await, AttemptPhase::Abandoned { .. }));
        f.keyed().await;
        assert!(f.phase().await.may_have_sent(), "bound={bound}");
    }
}

#[tokio::test]
async fn native_8148_coldsource_cap_preserves_debt_and_reclaims_only_after_ack() {
    use crate::services::tui_input::human_frame::history::CAPACITY;
    let f = Fixture::new().await;
    f.pin().await;
    let intent = f.intent().await.unwrap();
    let ticket = f.ticket.clone();
    let pin = intent.pin.clone();
    f.mailbox()
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner.snapshot.source_bindings = (0..CAPACITY)
                .map(|n| {
                    let mut old = intent.clone();
                    let mut key = old.ticket.key.to_value();
                    key["attempt"]["nonce"] = json!(format!("old-debt-{n}"));
                    old.ticket.key = key.into();
                    old
                })
                .collect();
            assert!(
                owner
                    .pin_source(ticket.clone(), pin.clone())
                    .unwrap_err()
                    .contains("debt full")
            );
            assert_eq!(owner.snapshot.source_bindings.len(), CAPACITY);
            owner.snapshot.source_bindings[0] = BindingIntent {
                ticket: ticket.clone(),
                pin: pin.clone(),
                selected: None,
            };
            owner.pin_source(ticket.clone(), pin)?;
            assert_eq!(owner.snapshot.source_bindings.len(), CAPACITY);
            let queued = serde_json::from_value(json!({
                "author_id":7,"message_id":2,"channel_id":ticket.channel_id,
                "queued_generation":1,"text":"a separate original"
            }))
            .unwrap();
            assert!(owner.enqueue(&queued)?);
            Ok(())
        })
        .await
        .unwrap();
    f.owner
        .lock()
        .await
        .release_unissued(&f.mailbox(), &f.key)
        .await
        .unwrap();
    assert!(matches!(f.phase().await, AttemptPhase::Abandoned { .. }));
    assert!(f.intent().await.is_none());
    f.mailbox()
        .v2_request(|slot| {
            assert_eq!(
                slot.as_ref().unwrap().snapshot.source_bindings.len(),
                CAPACITY - 1
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn native_8148_coldsource_actual_o_empty_owner_boot_receipt_cleans_row_pg() {
    use crate::services::discord::turn_finalizer::native_prepare::adopt_legacy;
    use crate::services::turn_orchestrator::{queued_head::v2::Owner, v2_queue};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let base = runtime.path().canonicalize().unwrap();
    let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let channel = 81_489_973;
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let path = base.join("old-cold-source.jsonl");
    let (mailbox, key, original) = reserve(
        &shared,
        channel,
        json!({"host":"herdr","owner":"old-cold","root":"test-socket","execution_nonce":"old-execution"}),
        "old-session",
        &path,
    )
    .await;
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            drop(owner.arm_bootstrap(&key, 1)?);
            Ok(())
        })
        .await
        .unwrap();
    let channel = ChannelId::new(channel);
    let (queue_path, scope) = v2_queue(
        &persistence_context(&shared, &ProviderKind::Claude, channel),
        channel,
    )
    .unwrap();
    let active = ActivationRoot::activate_with(&root, &base, &scope, adopt_legacy).unwrap();
    assert!(active.protected_channels().unwrap().is_empty());
    let restored = Owner::adopt(queue_path, scope).unwrap();
    assert!(restored.front().is_none());
    assert!(
        restored
            .snapshot
            .retained_inputs
            .iter()
            .any(|held| held.holds_custody(original.message_id))
    );
}

struct FixtureBindingLog {
    root: std::path::PathBuf,
    inner: ChannelBindingLog,
}

impl BindingEvents for FixtureBindingLog {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        let _root = BindingRoot::enter(Some(&self.root));
        self.inner.binding_events_since(channel, after)
    }

    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        let _root = BindingRoot::enter(Some(&self.root));
        self.inner.binding_history(channel)
    }

    fn subscribe(&self, channel: u64) -> tokio::sync::watch::Receiver<u64> {
        let _root = BindingRoot::enter(Some(&self.root));
        self.inner.subscribe(channel)
    }
}

async fn finish_with_o(f: &Fixture) {
    use crate::services::discord::inflight;
    use crate::services::discord::turn_finalizer::native_effects::port_for_tests;
    use crate::services::tui_o::{
        ownership::OwnershipGate,
        store::{Initialized, OStore, StoreConfig},
        writer::{
            deliver::ChannelWriter,
            host::test_io::{Alarms, AnyLease, Posts},
            pieces::UnitDeriver,
            rotation::Sources,
        },
    };
    use crate::services::turn_orchestrator::native_settlement::Disposition;
    let root = f._root.path().join("cold-source-test-store");
    std::fs::create_dir_all(&root).unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root)
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[f.ticket.channel_id], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                initial_binding_seq: None,
                channel,
                sources: Vec::new(),
                initial_anchor: 100,
                build_digest: "cold-source-test".into(),
                at: chrono::Utc::now(),
                policy_parent: None,
            })
        })
        .unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writer = ChannelWriter::new(
        store
            .open_channel(&era, f.ticket.channel_id)
            .unwrap()
            .unwrap(),
        gate,
        Arc::new(Posts::default()),
        AnyLease,
        Alarms::default(),
    );
    let bindings = Arc::new(FixtureBindingLog {
        root: f._root.path().to_path_buf(),
        inner: ChannelBindingLog::new(f.ticket.channel_id, ShadowProvider::Claude),
    });
    let mut sources = Sources::new(
        f.ticket.channel_id,
        ShadowProvider::Claude,
        bindings.clone(),
    )
    .with_native_inputs(true);
    let mut deriver = UnitDeriver::new(f.ticket.channel_id, ShadowProvider::Claude);
    let mut owed = std::collections::VecDeque::new();
    let port = port_for_tests(f.ticket.channel_id, f.shared.clone(), bindings);
    for _ in 0..4 {
        sources.follow(&mut writer).unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        sources.offer_native(&port).await;
    }
    assert!(matches!(
        f.phase().await,
        AttemptPhase::Retired {
            disposition: Disposition::Executed,
            ..
        }
    ));
    let inputs = f.owner.lock().await.native_evidence_registrations();
    let input = inputs
        .iter()
        .find(|input| input.ticket.key == f.ticket.key)
        .unwrap();
    assert_eq!(input.receipts, ["cold-user"]);
    assert!(
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, f.ticket.channel_id)
            .is_none()
    );
    assert!(f.mailbox().snapshot().await.cancel_token.is_none());
    assert!(f.intent().await.is_none());
}

#[tokio::test]
async fn native_9737_busy_modal_not_sent_bind_before_cold_presource_still_receipts_and_completes() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::claude_tui::owner_input;

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::for_host(root, Some(pool.clone()), "herdr").await;
    let channel = f.ticket.channel_id;
    f.pin().await;
    key_witness::start_primary(&f).await;
    f.keyed().await;
    f.transcript();

    let pin = f.intent().await.unwrap().pin;
    assert_eq!(pin.offset, 0);
    assert_eq!(pin.binding_seq, 1);
    let bindings = f.bindings();
    resolve_pending(channel, &bindings, &f.ticket, &pin).unwrap();
    let events = bindings.binding_events_since(channel, 0).unwrap();
    let verified = bound_source(&events, &f.ticket, &pin).unwrap();
    let resolved = events.last().unwrap();
    assert!(matches!(
        &resolved.record,
        BindingRecord::Resolved { resolves_seq: 1, source } if *source == verified
    ));
    let ordinal = resolved.seq;
    assert_eq!(ordinal, 2);
    let source = Source {
        target: f.ticket.key.target(),
        provider: "claude".into(),
        session_id: verified.session_id,
        transcript: verified.path,
        file: [verified.dev, verified.ino],
        offset: std::fs::metadata(&f.path).unwrap().len(),
        binding_watermark: None,
    };
    assert!(source.offset > 0);
    assert!(matches!(
        f.phase().await,
        AttemptPhase::Keyed { source: None, .. }
    ));

    let message = f.ticket.owning_episode.as_ref().unwrap().user_message_id + 1;
    let original: PendingQueueItem = serde_json::from_value(json!({
        "author_id": 7, "message_id": message, "channel_id": channel,
        "source_message_ids": [message], "queued_generation": 1, "text": "busy request"
    }))
    .unwrap();
    let attempt = serde_json::from_value(json!({
        "nonce": "busy-attempt", "provider": "claude", "target": source.target,
        "source": {"kind": "existing", "session_id": source.session_id,
            "transcript": source.transcript, "file": source.file, "offset": source.offset}
    }))
    .unwrap();
    let mailbox = f.mailbox();
    let item = original.clone();
    let key = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.enqueue(&item)?);
            owner.reserve(
                attempt,
                PreparedPayload {
                    frame: "busy request".into(),
                    digest: hex::encode(Sha256::digest(b"busy request")),
                    attribution: Intent::Follower.attribution(&[message.to_string()]),
                    followers: Vec::new(),
                },
            )
        })
        .await
        .unwrap();
    let (busy, permit) = f
        .owner
        .lock()
        .await
        .prepare_first_key(&mailbox, &key, &original, 1)
        .await
        .unwrap();
    drop(permit.consume(&key).unwrap());
    f.owners()
        .bind_source(channel, &busy, source.clone(), ordinal)
        .await
        .unwrap();
    let (physical, binding) =
        SourceBinding::for_source(&f.id.namespace, channel, &source, ordinal).unwrap();
    {
        let owner = f.owner.lock().await;
        let route = owner.source_route(&physical).unwrap();
        assert_eq!(route.serial, 1);
        assert_eq!(route.binding, binding);
        assert!(route.from.is_none());
        assert!(matches!(
            owner.settlement().attempt(&busy).unwrap().phase,
            AttemptPhase::Bound { .. }
        ));
    }

    let mut target = source.target;
    target["_attempt"] = serde_json::to_value(&key).unwrap();
    let (_, proof) = owner_input::capture_scope(
        "claude".into(),
        target,
        channel,
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| Ok(())),
        Arc::new(|_| Ok(())),
        || owner_input::vetoed("Modal"),
    );
    let proof = proof.unwrap();
    assert_eq!(proof.reason(), "vetoed: Modal");
    f.owner
        .lock()
        .await
        .confirm_no_first_key(&busy, &proof)
        .await
        .unwrap();
    let busy_key = key.clone();
    mailbox
        .v2_request(move |slot| slot.as_mut().unwrap().hold_not_sent(&busy_key, proof))
        .await
        .unwrap();
    f.owner.lock().await.ack_no_first_key(&busy).await.unwrap();
    assert!(f.owner.lock().await.settlement().input_not_sent(message));
    assert!(f.saved().await.source.is_none());

    finish_with_o(&f).await;

    {
        let owner = f.owner.lock().await;
        let route = owner.source_route(&physical).unwrap();
        assert_eq!(route.floor, 0);
        assert_eq!(route.binding, binding);
        assert!(owner.settlement().input_not_sent(message));
        assert!(matches!(
            owner.settlement().attempt(&busy).unwrap().phase,
            AttemptPhase::NotSent { .. }
        ));
        let inputs = owner.native_evidence_registrations();
        let busy_key = serde_json::to_value(&key).unwrap();
        let not_sent = inputs
            .iter()
            .find(|input| input.ticket.key.to_value() == busy_key)
            .unwrap();
        assert!(not_sent.not_sent && not_sent.receipts.is_empty());
    }
    pool.close().await;
    db.drop().await;
}

mod activation {
    use super::*;
    use crate::services::discord::{inflight, turn_finalizer::native_prepare::adopt_legacy};
    use crate::services::tui_input::human_frame::history::v2::{Registry, native::RestoredRecord};
    use crate::services::turn_orchestrator::{
        DecisionHeld, native_settlement::StoreError, queued_head::v2::Owner, v2_queue,
    };
    use std::{cell::OnceCell, fs};

    async fn legacy_turn(
        base: &Path,
        shared: &Arc<SharedData>,
        channel: u64,
    ) -> (PathBuf, RestoredRecord, RestoredRecord) {
        let (logical, nonce, session, path) = launch(base, channel);
        let (mailbox, key, _) = reserve(
            shared,
            channel,
            json!({"host":"herdr","owner":logical,"root":"test-socket","execution_nonce":nonce}),
            &session,
            &path,
        )
        .await;
        let id = ChannelId::new(channel);
        let (queue, namespace) =
            v2_queue(&persistence_context(shared, &ProviderKind::Claude, id), id).unwrap();
        let input = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                drop(owner.arm_bootstrap(&key, 1)?);
                Ok(serde_json::to_value(owner.snapshot.head_injection.as_ref().unwrap()).unwrap())
            })
            .await
            .unwrap();
        let history = Registry::at(base.join("runtime").join(format!("prior-{channel}.json")));
        let key = json!({"identity":input["identity"], "attempt":input["attempt"]});
        let intent =
            serde_json::from_value(input["payload"]["attribution"]["native_intent"].clone())
                .unwrap();
        history.prepare(&namespace, &input).unwrap();
        history
            .prepare_native_intent(&namespace, &key, channel, &intent)
            .unwrap();
        let ticket = history.native_ticket(&namespace, &key).unwrap();
        let bindings = ChannelBindingLog::new(channel, ShadowProvider::Claude);
        let events = bindings.binding_history(channel).unwrap();
        let (pin, _) = verified_pin(&ticket, &events).unwrap();
        let early = history.native_boot_record(&namespace, &ticket).unwrap();
        history.note_native_any_key(&namespace, &ticket).unwrap();
        write_transcript(&path, &session);
        resolve_pending(channel, &bindings, &ticket, &pin).unwrap();
        let verified =
            bound_source(&bindings.binding_history(channel).unwrap(), &ticket, &pin).unwrap();
        let source = Source {
            target: key["attempt"]["target"].clone(),
            provider: "claude".into(),
            session_id: session.clone(),
            transcript: path.clone(),
            file: [verified.dev, verified.ino],
            offset: pin.offset,
            binding_watermark: None,
        };
        history
            .bind_native_source(&namespace, &ticket, &source)
            .unwrap();
        let ticket = history.native_ticket(&namespace, &key).unwrap();
        let episode = ticket.owning_episode.as_ref().unwrap();
        let mut row = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            episode.user_message_id,
            episode.user_message_id,
            "cold request".into(),
            Some(session),
            Some(logical),
            Some(path.display().to_string()),
            None,
            0,
        );
        row.born_generation = episode.generation;
        row.turn_nonce = Some(episode.turn_nonce.clone());
        row.hosted_execution_nonce = Some(nonce);
        inflight::save_inflight_state(&row).unwrap();
        (
            queue,
            early,
            history.native_boot_record(&namespace, &ticket).unwrap(),
        )
    }

    #[tokio::test]
    async fn native_9837_later_busy_channel_preserves_rollback_and_retry() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let base = runtime.path().canonicalize().unwrap();
        let _bindings = BindingRoot::enter(Some(&base));
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let mut inputs = std::collections::BTreeMap::new();
        for channel in [91, 92] {
            let (queue, _, record) = legacy_turn(&base, &shared, channel).await;
            let bytes = fs::read(&queue).unwrap();
            let evidence = record.evidence().unwrap();
            let ordinal = legacy_ordinal(&evidence.ticket).unwrap();
            inputs.insert(channel, (queue, bytes, (evidence, ordinal)));
        }
        let namespace = format!("claude/{}", shared.token_hash);
        drop(shared);
        let first = OnceCell::new();
        let result = ActivationRoot::activate_with(&root, &base, &namespace, |active| {
            active.adopt_legacy_queues(
                |channel| *first.get_or_init(|| channel) != channel,
                |channel| Some(inputs[&channel].2.clone()),
            )
        });
        assert!(matches!(result, Err(StoreError::Unconfirmed(_))));
        let (queue, before, (reg, _)) = &inputs[first.get().unwrap()];
        let ino = reg.ticket.source.as_ref().unwrap().file[1];
        let directory = base.join("runtime/native-settlement");
        let preserved = fs::read(queue).unwrap() == *before;
        let pinned = directory
            .join("source-addresses")
            .join(ino.to_string())
            .exists();
        assert!(
            !directory
                .join(namespace.replace('/', "~"))
                .join("activation")
                .exists()
        );
        let active = ActivationRoot::activate_with(&root, &base, &namespace, |active| {
            active.adopt_legacy_queues(|_| false, |_| None)
        })
        .unwrap();
        assert!(active.protected_channels().unwrap().is_empty());
        let restored = Owner::adopt(queue.clone(), namespace).unwrap();
        let message = reg.ticket.owning_episode.as_ref().unwrap().user_message_id;
        assert_eq!(
            (preserved, pinned, restored.decision_held(message, "")),
            (true, false, DecisionHeld::Unconfirmed)
        );
    }

    #[tokio::test]
    async fn native_9837_latest_custody_revision_recovers_a_keyed_primary() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let base = runtime.path().canonicalize().unwrap();
        let _bindings = BindingRoot::enter(Some(&base));
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let (queue, early, late) = legacy_turn(&base, &shared, 91).await;
        let (_, _, control) = legacy_turn(&base, &shared, 92).await;
        drop(shared);
        for (revision, record) in [(1, &early), (2, &late), (1, &control)] {
            let ticket = &record.settlement.ticket;
            let key = json!({
                "provider":"claude", "channel_id":ticket.channel_id,
                "anchor_id":ticket.owning_episode.as_ref().unwrap().user_message_id,
                "anchorless":null
            });
            let dir = base
                .join("runtime/discord_custody/claude")
                .join(format!("{:x}", Sha256::digest(key.to_string().as_bytes())))
                .join(format!("rev-{revision}"));
            fs::create_dir_all(&dir).unwrap();
            let bytes = serde_json::to_vec(record).unwrap();
            let copy = "0-native_input.json";
            let manifest = json!({"complete":true, "entries":[{
                "kind":"native_input","copy":copy,"sha256":format!("{:x}", Sha256::digest(&bytes))
            }]});
            fs::write(dir.join(copy), bytes).unwrap();
            fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        }
        let active =
            ActivationRoot::activate_with(&root, &base, &late.namespace, adopt_legacy).unwrap();
        let protected = active.protected_channels().unwrap();
        assert!(
            protected.contains(&92),
            "single custody revision did not transfer"
        );
        assert!(
            protected.contains(&91),
            "earlier custody revision hid the keyed primary"
        );
        let ticket = &late.settlement.ticket;
        let source = ticket.source.as_ref().unwrap();
        let (id, _) =
            SourceBinding::for_source(&late.namespace, 91, source, legacy_ordinal(ticket).unwrap())
                .unwrap();
        let route = active
            .source_route(&id, source.file[0], &source.session_id)
            .unwrap()
            .unwrap();
        assert_eq!(route.1.binding.channel, 91);
        let restored = Owner::adopt(queue, late.namespace.clone()).unwrap();
        let message = ticket.owning_episode.as_ref().unwrap().user_message_id;
        assert_eq!(restored.decision_held(message, ""), DecisionHeld::InFlight);
    }

    #[test]
    fn native_9837_first_activation_with_finder_metadata_is_restartable() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let base = runtime.path().canonicalize().unwrap();
        let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        let dir = base.join("runtime/native-settlement/claude~finder");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".DS_Store"), b"finder").unwrap();
        let activate =
            || ActivationRoot::activate_with(&root, &base, "claude/finder", adopt_legacy).unwrap();
        drop(activate().open(91).unwrap());
        assert_eq!(activate().channels().unwrap(), [91]);
    }
}

#[path = "native_key_tests.rs"]
pub(super) mod key_witness;
