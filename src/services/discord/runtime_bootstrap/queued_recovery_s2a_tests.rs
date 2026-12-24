use super::*;
use crate::services::discord::runtime_bootstrap::test_fixture::queued_intervention as item;
use crate::services::discord::{make_shared_data_for_tests, runtime_store};
use crate::services::turn_orchestrator as queues;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn s2a_actual_boot_reports_quarantined_channels_with_no_restorable_queue() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let shared = {
        let _entered = runtime.enter();
        crate::services::discord::make_shared_data_for_tests()
    };
    let provider = ProviderKind::Claude;
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(&shared.token_hash);
    std::fs::create_dir_all(&dir).unwrap();
    let cases = [
        (6_813_261_u64, "[{"),
        (6_813_262, "{\"version\":1,\"items\":["),
        (6_813_263, "{\"version\":2,\"items\":[]}"),
    ];
    for (channel, body) in cases {
        std::fs::write(dir.join(format!("{channel}.json")), body).unwrap();
    }
    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = CapturedLogs(logs.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            restore_queued_work(&http, &shared, &provider).await;
            assert!(shared.mailboxes.snapshot_all().await.is_empty());
        });
    });
    let captured = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    let summaries: Vec<_> = captured
        .lines()
        .filter(|line| line.contains("pending queue recovery kept quarantined channels"))
        .collect();
    assert_eq!(summaries.len(), 1, "{captured}");
    assert!(
        summaries[0].contains("quarantined_channels=3"),
        "{captured}"
    );
    let errors: Vec<_> = captured
        .lines()
        .filter(|line| line.contains("pending queue recovery quarantined channel"))
        .collect();
    assert_eq!(errors.len(), 3, "{captured}");
    for (channel, body) in cases {
        let field = format!("channel_id={channel}");
        let matching: Vec<_> = errors.iter().filter(|line| line.contains(&field)).collect();
        assert_eq!(matching.len(), 1, "{captured}");
        let (_, error) = matching[0]
            .split_once("error=")
            .expect("channel error must be reported");
        assert!(!error.trim().is_empty(), "{captured}");
        assert_eq!(
            std::fs::read(dir.join(format!("{channel}.json"))).unwrap(),
            body.as_bytes()
        );
    }
}

/// Adopts the channel's own V2 queue file with a scratch owner, as a live turn would.
#[cfg(unix)]
async fn owner_file(
    shared: &SharedData,
    channel: u64,
) -> (
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    std::path::PathBuf,
) {
    let channel = ChannelId::new(channel);
    let context = super::super::queue_dispatch::persistence_context;
    let persistence = context(shared, &shared.provider, channel);
    let queue = crate::services::turn_orchestrator::v2_queue(&persistence, channel);
    let (path, namespace) = queue.unwrap();
    let scratch = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let handle = scratch.handle(channel);
    handle.v2_adopt(path.clone(), namespace).await.unwrap();
    (handle, path)
}

#[cfg(unix)]
fn queued(channel: u64, n: u64) -> crate::services::turn_orchestrator::PendingQueueItem {
    let id = 1_490_000_000_000_008_000_u64 + channel % 1_000 * 10 + n;
    serde_json::from_value(
        serde_json::json!({"author_id":7,"message_id":id,"channel_id":channel,
        "source_message_ids":[id],"queued_generation":5,"text":format!("input {n}"),
        "reply_context":null}),
    )
    .unwrap()
}

/// Queues `item` without a ticket, reserves and arms it; `Some(at)` settles it as submitted at
/// `at`, `None` lets its confirmation window lapse so the original is retained.
#[cfg(unix)]
async fn attempted(
    handle: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    item: Option<crate::services::turn_orchestrator::PendingQueueItem>,
    settled_at: Option<Option<u64>>,
) {
    let attempt = serde_json::json!({"nonce":"boot","provider":"claude",
        "target":{"host":"tmux","owner":"boot","root":"/test","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,
            "binding_watermark":null}});
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            if let Some(item) = item {
                owner.enqueue_fixture(&item).map_err(|e| format!("{e:?}"))?;
            }
            let Some(settled_at) = settled_at else {
                return Ok(());
            };
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let key =
                owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
            drop(owner.arm(&key, 1)?);
            match settled_at {
                Some(at) => owner.settle(&key, true, at),
                None => owner.tick(40_000),
            }
        })
        .await
        .unwrap();
}

/// A restart re-adopts only V2 queue files that still hold an input; an input-free file mints no
/// mailbox for health to judge and stays on disk for the next input's owner with its history.
#[cfg(unix)]
#[test]
fn boot_readopts_only_v2_queue_files_that_still_hold_an_input() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (shared, previous) = {
        let _entered = runtime.enter();
        let make = crate::services::discord::make_shared_data_for_tests;
        (make(), make())
    };
    let provider = shared.provider.clone();
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let (fresh, drained, cleared) = (6_813_301_u64, 6_813_302_u64, 6_813_306_u64);
    let (pending, retained, settled) = (6_813_303_u64, 6_813_304_u64, 6_813_305_u64);
    let files = runtime.block_on(async {
        let mut files = Vec::new();
        // Adopted for an input that never came: the file a first routine adoption writes.
        files.push(owner_file(&shared, fresh).await.1);
        // Admitted by ticket, delivered and aged out: only the receipt and sequence remain.
        let (handle, path) = owner_file(&shared, drained).await;
        let ticket = "drained-ticket".to_string();
        handle
            .v2_admit_ticket(queued(drained, 1), ticket)
            .await
            .unwrap();
        attempted(&handle, None, Some(Some(2))).await;
        let aged = handle.v2_request(move |slot| slot.as_mut().ok_or("no owner")?.tick(now));
        aged.await.unwrap();
        files.push(path);
        // One input each, queued, retained or settled, with no ticket bound to it.
        let shapes = [
            (pending, None),
            (retained, Some(None)),
            (settled, Some(Some(now))),
        ];
        for (channel, settle) in shapes {
            let (handle, path) = owner_file(&shared, channel).await;
            attempted(&handle, Some(queued(channel, 1)), settle).await;
            files.push(path);
        }
        // Admitted by ticket, held by a modal before any key, then discarded by /clear in the
        // previous run: a queued bind outlives its item.
        let channel = ChannelId::new(cleared);
        let persistence = super::super::queue_dispatch::persistence_context;
        let persistence = persistence(&previous, &provider, channel);
        let handle = previous.mailbox(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let ticket = "cleared-ticket".to_string();
        let admitted = handle.v2_admit_ticket(queued(cleared, 1), ticket).await;
        admitted.unwrap();
        let attempt = serde_json::json!({"nonce":"cleared","provider":"claude",
            "target":{"host":"tmux","owner":"cleared","root":"/test","execution_nonce":"e"},
            "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,
                "binding_watermark":null}});
        let payload = serde_json::json!({"frame":"frame","digest":"digest","attribution":{}});
        let reserved = handle.v2_request(move |slot| {
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.reserve(attempt, payload).map(drop)
        });
        reserved.await.unwrap();
        use crate::services::discord::queue_io::input_owner::effect;
        use crate::services::discord::queue_io::input_owner::refusal::{Cause, NoKey};
        let modal: effect::Leaf = Box::new(|_| {
            crate::services::claude_tui::owner_input::vetoed(effect::MODAL);
            Ok(effect::Completion::Held(NoKey::new(
                Cause::Modal,
                effect::MODAL,
            )))
        });
        let held = effect::run(&handle, Arc::new(|| 1), modal).await;
        assert_eq!(
            held,
            Ok(effect::Completion::NotSent(NoKey::new(
                Cause::Modal,
                effect::MODAL
            )))
        );
        let state = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        let kinds: Vec<_> = (state["admission_binds"].as_array().unwrap().iter())
            .map(|bind| bind["at"]["kind"].as_str().unwrap().to_string())
            .collect();
        assert!(state["head_injection"].is_null(), "{state}");
        assert_eq!(state["items"].as_array().map(Vec::len), Some(1), "{state}");
        assert_eq!(
            kinds,
            ["queued"],
            "the hold keeps the queued bind alone: {state}"
        );
        crate::services::discord::mailbox_clear_channel(&previous, &provider, channel).await;
        files.push(
            crate::services::turn_orchestrator::v2_queue(&persistence, channel)
                .unwrap()
                .0,
        );
        files
    });
    let before: Vec<_> = files.iter().map(|f| std::fs::read(f).unwrap()).collect();
    // Each one-input file keeps that input in one field alone, so none rides on a bind.
    for bytes in &before[2..5] {
        let json: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert!(json.get("admission_binds").is_none(), "{json}");
    }
    let drained_file: serde_json::Value = serde_json::from_slice(&before[1]).unwrap();
    assert_eq!(
        drained_file["terminal_identities"],
        serde_json::json!([]),
        "{drained_file}"
    );
    assert!(
        drained_file.get("admission_binds").is_none(),
        "{drained_file}"
    );
    // The settled input is delivered: only its terminal identity remains.
    let settled_file: serde_json::Value = serde_json::from_slice(&before[4]).unwrap();
    for field in ["items", "retained_inputs"] {
        assert_eq!(settled_file[field], serde_json::json!([]), "{settled_file}");
    }
    assert!(settled_file["head_injection"].is_null(), "{settled_file}");
    let terminal = settled_file["terminal_identities"].clone();
    assert_eq!(terminal.as_array().map(Vec::len), Some(1), "{settled_file}");
    let cleared_file: serde_json::Value = serde_json::from_slice(&before[5]).unwrap();
    for field in ["items", "retained_inputs", "terminal_identities"] {
        assert_eq!(cleared_file[field], serde_json::json!([]), "{cleared_file}");
    }
    assert!(cleared_file["head_injection"].is_null(), "{cleared_file}");
    assert_eq!(cleared_file["admission_binds"][0]["at"]["kind"], "queued");
    assert_eq!(cleared_file["admission_sequence"], 1, "{cleared_file}");
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    runtime.block_on(async {
        restore_queued_work(&http, &shared, &provider).await;
        let mut minted: Vec<u64> = (shared.mailboxes.snapshot_all().await)
            .into_keys()
            .map(|channel| channel.get())
            .collect();
        minted.sort_unstable();
        assert_eq!(
            minted,
            [pending, retained],
            "only a file that holds an input gets a mailbox at boot"
        );
        for channel in [pending, retained] {
            let owned = shared.mailbox_peek(ChannelId::new(channel)).unwrap();
            let owned = owned.v2_request(|slot| Ok(slot.is_some())).await;
            assert_eq!(owned, Ok(true), "channel {channel} is re-adopted");
        }
        for skipped in [0, 1, 4, 5] {
            assert_eq!(std::fs::read(&files[skipped]).unwrap(), before[skipped]);
        }
        // The next input adopts the kept file: its admission history carries over.
        let channel = ChannelId::new(drained);
        let context = super::super::queue_dispatch::persistence_context;
        let persistence = context(&shared, &provider, channel);
        let handle = shared.mailbox(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let state = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        assert_eq!(state["admission_sequence"], 1, "{state}");
        let receipts = state["admission_receipts"].as_array().map(Vec::len);
        assert_eq!(receipts, Some(1), "{state}");
        // The settled input's terminal identity carries over to the next input's owner.
        let channel = ChannelId::new(settled);
        let persistence = context(&shared, &provider, channel);
        let handle = shared.mailbox(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let state = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        assert_eq!(state["terminal_identities"], terminal, "{state}");
        // The cleared input's ticket stays spent, and a new ticket queues a new input.
        let channel = ChannelId::new(cleared);
        let persistence = context(&shared, &provider, channel);
        let handle = shared.mailbox(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let again = "cleared-ticket".to_string();
        handle
            .v2_admit_ticket(queued(cleared, 1), again)
            .await
            .unwrap();
        let state = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        assert_eq!(state["items"], serde_json::json!([]), "{state}");
        assert_eq!(state["admission_sequence"], 1, "{state}");
        let next = "cleared-next".to_string();
        handle
            .v2_admit_ticket(queued(cleared, 2), next)
            .await
            .unwrap();
        let state = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let state = state.await.unwrap();
        assert_eq!(state["items"].as_array().map(Vec::len), Some(1), "{state}");
        assert_eq!(state["admission_sequence"], 2, "{state}");
    });
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_boot_keeps_native_settlement_and_queue_file_without_input_owners() {
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

    let root = crate::config::TestRuntimeRootGuard::new();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Antigravity;
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    let native = ChannelId::new(6_813_361);
    let kept = ChannelId::new(6_813_362);
    let base = root.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let activate = || ActivationRoot::activate(&authority, &base, &namespace, || Ok(())).unwrap();
    {
        let previous = activate();
        drop(previous.open(native.get()).unwrap());
    }
    let owners = ChannelOwners::new(activate()).unwrap();
    assert!(owners.recovery_channels().any(|id| id == native.get()));
    assert!(shared.restart.native_channel_owners.set(owners).is_ok());
    let (scratch, path) = owner_file(&shared, kept.get()).await;
    attempted(&scratch, Some(queued(kept.get(), 1)), None).await;
    let before = std::fs::read(&path).unwrap();
    register_candidates(&shared, &provider, Default::default());
    let owner_work = shared.remaining_restart_work(RestartWork::Owner);
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    restore_queued_work(&http, &shared, &provider).await;
    for channel in [native, kept] {
        assert_eq!(
            shared
                .mailbox(channel)
                .v2_request(|slot| Ok(slot.is_some()))
                .await,
            Ok(false)
        );
    }
    assert!(owner_work.is_empty());
    let (_, adopted) = crate::services::discord::queue_io::waiting_inputs::adopt_waiting_queue(
        &shared, &provider, kept,
    )
    .await
    .unwrap();
    assert!(!adopted);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let cleared = shared
        .mailbox(kept)
        .clear_or_refused(shared.queue_persistence_context(&provider, kept))
        .await
        .unwrap();
    assert!(
        cleared.persistence.failed.is_empty(),
        "{:?}",
        cleared.persistence.failed
    );
    assert_eq!(
        cleared.discarded_message_ids,
        [MessageId::new(queued(kept.get(), 1).message_id)]
    );
    if path.exists() {
        let emptied: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(emptied["items"], serde_json::json!([]));
    }
    assert!(
        shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .knows(native.get())
    );
}

#[cfg(unix)]
fn legacy_fifo_item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("input {id}"),
        mode: crate::services::turn_orchestrator::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn queued_recovery_legacy_preserves_fifo() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 891_601;
    let _boot = crate::config::session_hosts::force_for_test(Some("node"), &[]);
    let root = crate::config::runtime_root().unwrap();
    let config = crate::runtime_layout::config_file_path(&root);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, format!("server:\n  port: 8791\nagents:\n  - id: queue-legacy\n    name: queue-legacy\n    provider: claude\n    channels:\n      claude:\n        id: \"{channel}\"\n        name: queue-legacy\n")).unwrap();
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let items = [legacy_fifo_item(channel + 1), legacy_fifo_item(channel + 2)];
    crate::services::turn_orchestrator::save_channel_queue(
        &provider,
        &shared.token_hash,
        ChannelId::new(channel),
        &items,
        None,
    )
    .unwrap();
    let http = Arc::new(serenity::Http::new("Bot test-token"));
    restore_queued_work(&http, &shared, &provider).await;
    let live = shared
        .mailbox(ChannelId::new(channel))
        .try_snapshot()
        .await
        .unwrap();
    assert!(
        live.intervention_queue
            .iter()
            .map(|item| item.message_id.get())
            .eq([channel + 1, channel + 2]),
        "legacy_startup_junction_original_fifo_contract"
    );
}

fn fingerprint(path: &Path) -> Option<(Vec<u8>, std::time::SystemTime)> {
    fs::read(path)
        .ok()
        .zip(fs::metadata(path).ok()?.modified().ok())
}

#[tokio::test]
async fn s3act_b1_scoped_readers_preserve_foreign_files_and_mailboxes() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let shared = make_shared_data_for_tests();
    let (target, other) = (ChannelId::new(5340101), ChannelId::new(5340102));
    let (provider, token) = (&shared.provider, &shared.token_hash);
    queues::save_channel_queue(
        provider,
        token,
        target,
        &[item(11, "restored request")],
        Some(99),
    )
    .unwrap();
    queues::save_channel_pending_dispatch_marker(
        provider,
        token,
        target,
        &item(12, "restored request"),
        Some(99),
    )
    .unwrap();
    let tmp = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(token)
        .join(format!(".{}.json.stale.tmp", other.get()));
    fs::write(&tmp, "foreign tmp").unwrap();
    // Windows timestamp updates require a writable file handle.
    fs::OpenOptions::new()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
        .unwrap();
    let before = fingerprint(&tmp);
    let (queued, role) =
        queues::test_support::load_channel_pending_queue_checked(provider, token, target).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(role, Some(ChannelId::new(99)));
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(provider, token, target)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        fingerprint(&tmp),
        before,
        "scope must precede foreign cleanup"
    );
    assert!(
        shared.mailboxes.snapshot_all().await.is_empty(),
        "readers install nothing"
    );
}

#[test]
fn s3act_b1_checked_reads_distinguish_absence_from_corruption() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let (provider, target, token) = (ProviderKind::Claude, ChannelId::new(5340111), "scope");
    assert!(
        queues::test_support::load_channel_pending_queue_checked(&provider, token, target)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(
            &provider, token, target
        )
        .unwrap()
        .is_none()
    );
    let dir = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(token);
    fs::create_dir_all(&dir).unwrap();
    for suffix in ["json", "dispatch"] {
        fs::write(dir.join(format!("{}.{}", target.get(), suffix)), "bad").unwrap();
    }
    assert!(
        queues::test_support::load_channel_pending_queue_checked(&provider, token, target).is_err()
    );
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(
            &provider, token, target
        )
        .is_err()
    );
}
