use super::*;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, InflightTurnIdentity, load_inflight_state_read_only, save_inflight_state,
    save_stream_tick_state_if_bridge_authority,
};
use crate::services::tui_prompt_dedupe as dedupe;
use std::sync::atomic::AtomicUsize;

const SESSION: &str = "AgentDesk-codex-5755-idempotency";
const CHANNEL: u64 = 5755;

thread_local! { static BOOTSTRAP_PAUSE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }

pub(super) fn bootstrap_pause(_tmux: &str) {
    BOOTSTRAP_PAUSE.with(|pause| {
        if let Some(action) = pause.borrow_mut().take() {
            action();
        }
    });
}

fn fixture(test: impl FnOnce(&Path)) {
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(temp.path());
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    dedupe::reset_state_for_tests();
    test(temp.path());
    dedupe::reset_state_for_tests();
}

fn rollout(root: &Path, id: &str) -> PathBuf {
    let path = root.join(format!("{id}.jsonl"));
    std::fs::write(
        &path,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
    )
    .unwrap();
    crate::services::codex_tui::session::write_codex_tui_rollout_marker(SESSION, &path, Some(id))
        .unwrap();
    path
}

#[test]
fn deferred_codex_pane_blocks_markerless_rollout_publication() {
    fixture(|root| {
        let tmux = crate::services::discord::host_defer_gate::tests::ScriptedTmux::install();
        let (deferred, admitted) = ("AgentDesk-codex-deferred", SESSION);
        let cwd = root.join("repo");
        let home = root.join("codex");
        let sessions_dir = home.join("sessions");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CODEX_HOME",
            &home,
        );
        let rollout_of = |at| {
            let id = uuid::Uuid::new_v4().to_string();
            let path = sessions_dir.join(format!("rollout-2026-10-01T00-00-00-{id}.jsonl"));
            let header = serde_json::json!({"type": "session_meta",
                "payload": {"id": id, "cwd": cwd, "originator": "codex-tui", "source": "cli"}});
            std::fs::write(&path, format!("{header}\n")).unwrap();
            std::fs::File::open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
            path
        };
        let recent = std::time::SystemTime::now();
        rollout_of(recent - Duration::from_secs(5));
        let deferred_rollout = rollout_of(recent);
        assert_eq!(
            crate::services::codex_tui::rollout_tail::latest_unclaimed_rollout_for_cwd_since(
                &cwd,
                std::time::SystemTime::UNIX_EPOCH,
                &sessions_dir,
                &HashSet::new(),
            ),
            Some(deferred_rollout.clone()),
        );
        tmux.live(deferred);
        tmux.live(admitted);
        tmux.cwd(&cwd);
        let names = [deferred.to_owned(), admitted.to_owned()];
        for name in &names {
            crate::services::tmux_common::write_tmux_runtime_kind_marker(
                name,
                RuntimeHandoffKind::CodexTui,
            )
            .unwrap();
        }
        let mut hosts = HashMap::from([
            (
                names[0].clone(),
                super::super::super::host_defer_gate::MirrorHost::Deferred,
            ),
            (
                names[1].clone(),
                MirrorHost::Tmux(TmuxMirrorEpoch::capture(admitted).unwrap()),
            ),
        ]);
        let plan = codex_tui_rehydrate_plan(&names, &mut hosts);
        let published = rehydrate_codex_tui_binding_transaction(
            (admitted, &TmuxMirrorEpoch::capture(admitted).unwrap()),
            CHANNEL,
            &HashSet::new(),
            &plan.reserved_rollout_paths,
            &plan.duplicate_marker_paths,
            plan.markerless_fallback_allowed_sessions.contains(admitted),
            || {},
        );
        let calls = tmux.take_calls();
        assert!(
            calls.iter().all(|call| !call.contains(deferred)),
            "{calls:?}"
        );
        assert!(!plan.markerless_fallback_allowed_sessions.contains(admitted));
        assert!(
            published.is_none(),
            "A's newest rollout must never become B's source"
        );
        assert!(dedupe::runtime_binding_for_tmux_session(admitted).is_none());

        let control = rehydrate_codex_tui_binding_transaction(
            (admitted, &TmuxMirrorEpoch::capture(admitted).unwrap()),
            CHANNEL,
            &HashSet::new(),
            &plan.reserved_rollout_paths,
            &plan.duplicate_marker_paths,
            true,
            || {},
        )
        .expect("the legacy fallback would otherwise publish A's rollout for B");
        assert_eq!(Path::new(&control.output_path), deferred_rollout);
    });
}

fn rehydrate(observe: impl FnOnce()) -> Option<dedupe::TuiRuntimeBinding> {
    rehydrate_codex_tui_binding_transaction(
        (SESSION, &TmuxMirrorEpoch::capture(SESSION).unwrap()),
        CHANNEL,
        &claimed_codex_tui_rollout_paths(),
        &HashSet::new(),
        &HashSet::new(),
        false,
        observe,
    )
}

#[test]
fn codex_idle_scanner_requires_the_user_record_newline() {
    fixture(|root| {
        let path = rollout(root, "partial");
        let boundary = std::fs::metadata(&path).unwrap().len();
        let partial = "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"next prompt\"}]}}";
        let header = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{header}{partial}")).unwrap();
        let scan =
            super::super::idle_transcript_scan::scan_codex_idle_rollout_for_prompt(&path, boundary)
                .unwrap();
        assert!(
            matches!(scan, CodexIdleRolloutScan::NoPrompt { offset, .. } if offset == boundary),
            "unsealed prompt was admitted: {scan:?}"
        );
        std::fs::write(&path, format!("{header}{partial}\n")).unwrap();
        let scan =
            super::super::idle_transcript_scan::scan_codex_idle_rollout_for_prompt(&path, boundary)
                .unwrap();
        assert!(
            matches!(scan, CodexIdleRolloutScan::Prompt { prompt, .. } if prompt == "next prompt")
        );
    });
}

#[test]
fn second_rehydration_is_noop_and_preserves_stream_row_identity() {
    fixture(|root| {
        let path = rollout(root, "first");
        let first = rehydrate(|| {}).expect("initial restore");
        let mut progressed = first.clone();
        progressed.last_offset = std::fs::metadata(&path).unwrap().len();
        progressed.relay_last_offset = Some(11);
        dedupe::register_tmux_runtime_binding(SESSION, progressed.clone());
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            CHANNEL,
            None,
            123,
            456,
            789,
            "working".into(),
            Some("first".into()),
            Some(SESSION.into()),
            Some(path.display().to_string()),
            None,
            progressed.last_offset,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        state.full_response = "partial answer".into();
        save_inflight_state(&state).unwrap();
        let before = load_inflight_state_read_only(&ProviderKind::Codex, CHANNEL).unwrap();
        let second = rehydrate(|| panic!("valid binding must not be re-registered"));
        let after = load_inflight_state_read_only(&ProviderKind::Codex, CHANNEL)
            .expect("active stream row must survive rehydration");
        assert_eq!(
            InflightTurnIdentity::from_state(&after),
            InflightTurnIdentity::from_state(&before)
        );
        assert_eq!(
            serde_json::to_value(&after).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
        assert_eq!(
            dedupe::runtime_binding_for_tmux_session(SESSION),
            Some(progressed)
        );
        assert!(
            second.is_none(),
            "second successful observation must be a no-op, not another rehydration"
        );
        let identity = InflightTurnIdentity::from_state(&before);
        let (msg, len) = (before.current_msg_id, before.current_msg_len);
        let mut baseline = before.clone();
        let mut streaming = before;
        streaming.full_response.push_str(" continues");
        assert_eq!(
            save_stream_tick_state_if_bridge_authority(
                &mut baseline,
                &mut streaming,
                &identity,
                msg,
                len,
                "rehydration::idempotency_tests::streaming_edit",
            ),
            GuardedSaveOutcome::Saved,
            "the active bridge must retain its guarded streaming save authority"
        );
    });
}

#[test]
fn codex_6903_raw_marker_migrates_once_without_sealing_the_suffix() {
    fixture(|root| {
        let path = rollout(root, "raw-marker");
        let boundary = std::fs::metadata(&path).unwrap().len();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"partial\"}]}}");
        std::fs::write(&path, &bytes).unwrap();
        crate::services::codex_tui::session::write_codex_tui_rollout_marker_with_start_offset(
            SESSION,
            &path,
            Some("raw-marker"),
            Some(bytes.len() as u64),
        )
        .unwrap();
        let binding = rehydrate(|| {}).unwrap();
        assert_eq!(binding.last_offset, boundary);
        assert_eq!(
            crate::services::codex_tui::session::read_codex_tui_rollout_marker(SESSION)
                .unwrap()
                .rollout_start_offset,
            Some(boundary)
        );
        let observed = dedupe::codex_restore_observation_for_tests(SESSION).unwrap();
        assert_eq!(observed.3.source_bytes, boundary);
        assert!(rehydrate(|| panic!("repeat publication")).is_none());
        assert_eq!(
            dedupe::codex_restore_observation_for_tests(SESSION)
                .unwrap()
                .3,
            observed.3
        );
    });
}

#[test]
fn live_marker_rotation_replaces_even_when_old_rollout_still_exists() {
    fixture(|root| {
        let old = rollout(root, "old");
        rehydrate(|| {}).unwrap();
        let new = rollout(root, "new");
        let replaced = AtomicUsize::new(0);
        let fresh = rehydrate(|| {
            replaced.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert!(old.exists());
        assert_eq!(fresh.output_path, new.display().to_string());
        assert_eq!(fresh.session_id.as_deref(), Some("new"));
        assert_eq!(replaced.load(Ordering::SeqCst), 1);
        assert!(rehydrate(|| panic!("same replacement must settle")).is_none());
    });
}

#[derive(Clone, Default)]
struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = LogSink;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Pins the Codex periodic pass's tmux view for this thread and clears it on unwind.
struct PinnedTmuxView;

impl PinnedTmuxView {
    fn live(sessions: &[&str]) -> Self {
        CODEX_PASS_TMUX_VIEW.set(Some(sessions.iter().map(ToString::to_string).collect()));
        Self
    }
}

impl Drop for PinnedTmuxView {
    fn drop(&mut self) {
        CODEX_PASS_TMUX_VIEW.set(None);
    }
}

fn capture_pass_logs(level: tracing::Level, pass: impl FnOnce()) -> String {
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .without_time()
        .with_writer(sink.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, pass);
    let bytes = std::mem::take(&mut *sink.0.lock().unwrap());
    String::from_utf8(bytes).unwrap()
}

/// Runs one production periodic pass and counts its success logs.
fn entry_pass_recoveries(shared: &Arc<SharedData>) -> usize {
    capture_pass_logs(tracing::Level::INFO, || {
        rehydrate_existing_codex_tui_bindings(shared);
    })
    .matches("rehydrated Codex TUI direct relay binding from live rollout")
    .count()
}

#[test]
fn rehydrate_mirror_timeout_warns_once_per_pass_pg() {
    use super::super::source_tick::rehydrate_codex_source_bindings;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::discord::host_defer_gate::tests::ScriptedTmux;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    fixture(|root| {
        let _tmux = ScriptedTmux::install();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let db = await_within(TestPostgresDb::create(), WAIT_CAP).await;
            let pool = await_within(db.connect_and_migrate_with_max_connections(1), WAIT_CAP).await;
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            let names = [
                "AgentDesk-codex-mirror-timeout-a",
                "AgentDesk-codex-mirror-timeout-b",
            ];
            let binding = dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: root.join("unavailable.jsonl").display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            };
            let register = || {
                for name in names {
                    dedupe::register_tmux_runtime_binding(name, binding.clone());
                }
            };
            let assert_mirrors = |expected| {
                for name in names {
                    assert_eq!(
                        dedupe::runtime_binding_for_tmux_session(name).as_ref(),
                        expected,
                        "{name}"
                    );
                }
            };
            let tick = async || {
                let shared = shared.clone();
                let pass = tokio::task::spawn_blocking(move || {
                    capture_pass_logs(tracing::Level::WARN, || {
                        rehydrate_codex_source_bindings(&shared)
                    })
                });
                await_within(pass, WAIT_CAP)
                    .await
                    .expect("rehydrate pass")
                    .lines()
                    .filter(|line| line.contains("host check timed out; mirror kept"))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            let assert_summary = |warnings: Vec<String>| {
                assert_eq!(warnings.len(), 1, "one warning per pass: {warnings:?}");
                assert!(warnings[0].contains("timed_out_sessions=2"), "{warnings:?}");
            };

            register();
            let held = await_within(pool.acquire(), WAIT_CAP).await.unwrap();
            let first = tick().await;
            assert_mirrors(Some(&binding));
            assert_summary(first);
            assert!(tick().await.is_empty(), "unchanged timeouts must settle");
            assert_mirrors(Some(&binding));

            drop(held);
            assert!(tick().await.is_empty());
            assert_mirrors(None); // A recovered lookup admits eviction of the dead pane.
            register();
            let held = await_within(pool.acquire(), WAIT_CAP).await.unwrap();
            assert_summary(tick().await);
            assert_mirrors(Some(&binding));
            drop(held);
            await_within(pool.close(), WAIT_CAP).await;
            await_within(db.drop(), WAIT_CAP).await;
        });
    });
}

#[test]
fn periodic_entry_pass_reports_one_recovery_then_settles() {
    fixture(|root| {
        let session = "adk-rehydrate-entry";
        let _tmux = PinnedTmuxView::live(&[session]);
        crate::services::tmux_common::write_tmux_runtime_kind_marker(
            session,
            RuntimeHandoffKind::CodexTui,
        )
        .unwrap();
        let path = root.join("entry.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"entry\"}}\n",
        )
        .unwrap();
        crate::services::codex_tui::session::write_codex_tui_rollout_marker(
            session,
            &path,
            Some("entry"),
        )
        .unwrap();
        dedupe::register_tmux_channel(session, CHANNEL);
        let shared = crate::services::discord::make_shared_data_for_tests();

        assert_eq!(
            entry_pass_recoveries(&shared),
            1,
            "missing binding restores"
        );
        let mut progressed =
            dedupe::runtime_binding_for_tmux_session(session).expect("restored binding");
        assert_eq!(progressed.output_path, path.display().to_string());
        progressed.last_offset = std::fs::metadata(&path).unwrap().len();
        progressed.relay_last_offset = Some(11);
        dedupe::register_tmux_runtime_binding(session, progressed.clone());
        let written = dedupe::runtime_binding_recorded_at_for_tests(session);

        for _ in 0..3 {
            assert_eq!(
                entry_pass_recoveries(&shared),
                0,
                "a valid binding must not be reported as rehydrated again"
            );
        }
        assert_eq!(
            dedupe::runtime_binding_recorded_at_for_tests(session),
            written,
            "a settled pass must not rewrite the binding, even with the same value"
        );
        assert_eq!(
            dedupe::runtime_binding_for_tmux_session(session),
            Some(progressed)
        );
    });
}

#[test]
fn codex_6903_restore_without_a_floor_preserves_the_complete_boundary_and_ttl() {
    fixture(|root| {
        let path = rollout(root, "floor-pending");
        let b = std::fs::metadata(&path).unwrap().len();
        std::mem::forget(dedupe::reserve_discord_handoff("codex", SESSION, "origin"));
        assert_eq!(
            dedupe::observe_codex_prompt_in_turn_at(
                SESSION,
                "parked",
                None,
                Some("turn-p"),
                chrono::Utc::now()
            ),
            crate::services::tui_prompt_dedupe::PromptObservation::ParkedForHandoff
        );
        let held = root
            .join("runtime/codex_handoff_held")
            .join(format!("codex-{SESSION}.json"));
        let before: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&held).unwrap()).unwrap();
        dedupe::reset_state_for_tests();
        let binding = rehydrate(|| {}).unwrap();
        assert_eq!(binding.last_offset, b);
        assert_eq!(
            dedupe::codex_restore_observation_for_tests(SESSION)
                .unwrap()
                .2,
            Some(b)
        );
        assert_eq!(
            dedupe::held_handoff_inputs_for_tests("codex", SESSION),
            Some(1)
        );
        dedupe::drain_expired_handoffs();
        assert_eq!(
            dedupe::held_handoff_inputs_for_tests("codex", SESSION),
            Some(1)
        );
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(held).unwrap()).unwrap();
        assert_eq!(
            after["expires_at"], before["expires_at"],
            "restore must not renew remaining TTL"
        );
    });
}

#[test]
fn codex_6903_floor_appended_after_bootstrap_starts_at_the_fixed_boundary() {
    fixture(|root| {
        let path = rollout(root, "future-floor");
        let b = std::fs::metadata(&path).unwrap().len();
        std::mem::forget(dedupe::reserve_discord_handoff("codex", SESSION, "origin"));
        assert_eq!(
            dedupe::observe_codex_prompt_in_turn_at(
                SESSION,
                "parked",
                None,
                Some("turn-p"),
                chrono::Utc::now()
            ),
            crate::services::tui_prompt_dedupe::PromptObservation::ParkedForHandoff
        );
        dedupe::reset_state_for_tests();
        let append = path.clone();
        BOOTSTRAP_PAUSE.with(|pause| *pause.borrow_mut() = Some(Box::new(move || {
            use std::io::Write;
            let pad = serde_json::json!({"type":"padding"}).to_string() + "\n";
            let user = serde_json::json!({"timestamp":chrono::Utc::now().to_rfc3339(),"type":"response_item",
                "payload":{"type":"message","role":"user","turn_id":"origin-turn","content":[{"type":"input_text","text":"origin"}]}}).to_string() + "\n";
            std::fs::OpenOptions::new().append(true).open(append).unwrap().write_all((pad + &user).as_bytes()).unwrap();
        })));
        let binding = rehydrate(|| {}).unwrap();
        assert_eq!(
            binding.last_offset, b,
            "future floor must not skip the newly appended prefix"
        );
        let seen = dedupe::codex_restore_observation_for_tests(SESSION).unwrap();
        assert_eq!(seen.0, b);
        assert_eq!(seen.2, Some(b));
        assert_eq!(seen.3.source_bytes, b);
    });
}

#[test]
fn codex_6903_truncate_and_conflicting_custody_source_stay_pending() {
    fixture(|root| {
        let path = rollout(root, "source-pending");
        let replace = path.clone();
        BOOTSTRAP_PAUSE.with(|pause| {
            *pause.borrow_mut() = Some(Box::new(move || {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(replace)
                    .unwrap()
                    .set_len(0)
                    .unwrap();
            }))
        });
        assert!(rehydrate(|| {}).is_none());
        assert!(dedupe::runtime_binding_for_tmux_session(SESSION).is_none());
    });
    fixture(|root| {
        let path = rollout(root, "source-conflict");
        std::mem::forget(dedupe::reserve_discord_handoff("codex", SESSION, "origin"));
        dedupe::observe_codex_prompt_in_turn_at(
            SESSION,
            "parked",
            None,
            Some("turn-p"),
            chrono::Utc::now(),
        );
        let other = root.join("other.jsonl");
        std::fs::copy(&path, &other).unwrap();
        let row = crate::services::discord::inflight::InflightTurnState::new(
            ProviderKind::Codex,
            CHANNEL,
            None,
            123,
            456,
            789,
            "origin".into(),
            Some("source-conflict".into()),
            Some(SESSION.into()),
            Some(other.display().to_string()),
            None,
            0,
        );
        save_inflight_state(&row).unwrap();
        assert!(
            rehydrate(|| {}).is_none(),
            "another known custody source cannot bind this rollout"
        );
        assert!(dedupe::runtime_binding_for_tmux_session(SESSION).is_none());
        assert!(dedupe::durable_handoff_present_for_tests("codex", SESSION));
    });
}

fn append_cold_boot_completion(path: &Path, row: &str, turn: &str, prompt: &str) -> u64 {
    use std::io::Write;
    let start = std::fs::metadata(path).unwrap().len();
    let record = serde_json::json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "item_completed",
            "turn_id": turn,
            "item": {
                "type": "UserMessage",
                "id": row,
                "content": [{"type": "text", "text": prompt, "text_elements": []}]
            }
        }
    });
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path).unwrap(),
        "{record}"
    )
    .unwrap();
    start
}

#[test]
fn codex_append_cold_boot_without_parked_custody_joins_and_releases_same_frame() {
    use crate::services::tui_input::human_frame::{self, history};
    use history::append::{self, Admission, Decision};

    fixture(|root| {
        let path = rollout(root, "append-cold-boot");
        let frame = human_frame::plain_inject("discord", "7504", "ann", "cold-a", "same body");
        append_cold_boot_completion(
            &path,
            "historical-human",
            "old-human",
            "earlier human input",
        );
        append_cold_boot_completion(&path, "historical-frame", "old-frame", &frame);
        let registration = std::fs::metadata(&path).unwrap().len();
        append::register(
            (SESSION, "cold-a", "7504"),
            &path,
            registration,
            &frame,
            "target-a",
            Some(750401),
            false,
        )
        .unwrap();
        assert!(dedupe::register_injected_steer(
            "codex",
            SESSION,
            "cold-a",
            "target-a",
            Some(750401)
        ));
        append::mark("cold-a", &path, Admission::Admitted).unwrap();

        dedupe::reset_state_for_tests();
        assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());
        let mut rx = dedupe::subscribe_observed_prompts();
        assert_eq!(
            append_cold_boot_completion(&path, "row-a", "target-a", &frame),
            registration
        );
        let source = std::fs::read(&path).unwrap();
        assert_eq!(
            super::codex_marker::bootstrap(SESSION, &path, Some("append-cold-boot".into())),
            Some(registration),
            "the append's own offset is a limited restore admission floor"
        );

        let a = append::projection("codex", SESSION, "cold-a").expect("original durable attempt");
        assert_eq!(a.id, "cold-a");
        assert_eq!(a.target_turn, "target-a");
        assert_eq!(a.message_id, Some(750401));
        assert!(a.admitted && a.bound);
        assert_eq!(a.row.as_deref(), Some("row-a"));
        assert_eq!(a.decision, Some(Decision::Joined));
        assert_eq!(
            history::receipt_row("cold-a", &path).as_deref(),
            Some("row-a")
        );
        assert_eq!(std::fs::read(&path).unwrap(), source);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| event.tmux_session_name == SESSION)
                .count(),
            0,
            "bootstrap must not echo the injected or historical inputs"
        );
        assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());

        let b_offset = std::fs::metadata(&path).unwrap().len();
        append::register(
            (SESSION, "cold-b", "7504"),
            &path,
            b_offset,
            &frame,
            "target-b",
            Some(750402),
            false,
        )
        .expect("bound A no longer blocks an identical frame B");
        append::mark("cold-b", &path, Admission::Admitted).unwrap();
        dedupe::reset_state_for_tests();
        let mut rx = dedupe::subscribe_observed_prompts();
        assert!(
            super::codex_marker::bootstrap(SESSION, &path, Some("append-cold-boot".into()))
                .is_some()
        );
        let a = append::projection("codex", SESSION, "cold-a").unwrap();
        let b = append::projection("codex", SESSION, "cold-b").unwrap();
        assert_eq!(a.row.as_deref(), Some("row-a"));
        assert_eq!(a.decision, Some(Decision::Joined));
        assert_eq!(b.target_turn, "target-b");
        assert_eq!(b.message_id, Some(750402));
        assert!(b.admitted && !b.bound);
        assert_eq!(b.row, None);
        assert_eq!(b.decision, None);
        assert_eq!(history::receipt_row("cold-b", &path), None);
        assert_eq!(std::fs::read(&path).unwrap(), source);
        assert_eq!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| event.tmux_session_name == SESSION)
                .count(),
            0,
            "replaying row-a must not publish or move it to B"
        );
    });
}

#[test]
fn codex_append_cold_boot_keeps_external_and_obligation_message_ids_optional() {
    use crate::services::tui_input::human_frame::{self, history::append};
    use append::{Admission, Decision};

    for source_kind in ["external", "reply-obligation"] {
        fixture(|root| {
            let path = rollout(root, source_kind);
            let target = format!("{source_kind}-target");
            let row = format!("{source_kind}-row");
            let frame =
                human_frame::plain_inject(source_kind, "7504", "ann", "cold-optional", "input");
            let registration = std::fs::metadata(&path).unwrap().len();
            append::register(
                (SESSION, "cold-optional", "7504"),
                &path,
                registration,
                &frame,
                &target,
                None,
                false,
            )
            .unwrap();
            assert!(dedupe::register_injected_steer(
                "codex",
                SESSION,
                "cold-optional",
                &target,
                None
            ));
            append::mark("cold-optional", &path, Admission::Admitted).unwrap();
            dedupe::reset_state_for_tests();
            assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());
            let mut rx = dedupe::subscribe_observed_prompts();
            assert_eq!(
                append_cold_boot_completion(&path, &row, &target, &frame),
                registration
            );

            assert!(
                super::codex_marker::bootstrap(SESSION, &path, Some(source_kind.into())).is_some()
            );
            let restored = append::projection("codex", SESSION, "cold-optional").unwrap();
            assert_eq!(restored.id, "cold-optional");
            assert_eq!(restored.target_turn, target);
            assert_eq!(
                restored.message_id, None,
                "{source_kind} has no Discord message id"
            );
            assert!(restored.admitted && restored.bound);
            assert_eq!(restored.row.as_deref(), Some(row.as_str()));
            assert_eq!(restored.decision, Some(Decision::Joined));
            assert_eq!(
                std::iter::from_fn(|| rx.try_recv().ok())
                    .filter(|event| event.tmux_session_name == SESSION)
                    .count(),
                0,
                "{source_kind} restoration must not publish a new input"
            );
            assert!(!dedupe::codex_restore_has_custody(SESSION).unwrap());
        });
    }
}
