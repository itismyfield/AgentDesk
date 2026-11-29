use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::{
    inflight,
    outbound::{
        completed_turn_ledger::o_pending,
        native_reaction::store,
        o_delivery_evidence::tests::{Alarms, Lease},
        o_writer_io::GatewayPort,
    },
    placeholder_sweeper::run_first_tick_for_test,
    restart_report::{self, RestartAttempt, RestartFailure, RestartReportState},
    tmux::tmux_watcher::path_b_complete_for_test,
    tui_prompt_relay::relay_e2e::discord_mock::{self, BOT_ID, DiscordMockState},
    turn_view_reconciler::{self as reactions, TurnViewTarget},
};
use crate::services::tui_o::{
    ownership::OwnershipGate,
    shadow::{
        CaptureOutcome, CaptureSource, UnitKind, binding_reader::source_id_for,
        capture::SourceCapture,
    },
    store::{InitSource, Initialized, OStore, StoreConfig},
    writer::{
        deliver::{ChannelWriter, Step},
        pieces::{Derived, UnitDeriver},
    },
};
use serde_json::{Value, json};
use std::{fs, io::Write, path::PathBuf};

const NS: &str = "native-fixture";
const EPOCH: i64 = 1_420_070_400_000;
const PREFIX_CAP: u64 = 64 * 1024 * 1024;

fn answer(id: &str) -> Value {
    json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
        "message":{"id":id,"role":"assistant","content":[{"type":"text","text":id}]}})
}

fn user(id: &str, prompt: &str) -> Value {
    json!({"type":"user","uuid":id,"sessionId":"native","message":{"content":prompt}})
}

fn result(is_error: bool) -> Value {
    json!({"type":"result","subtype":if is_error { "error_during_execution" } else { "success" },
        "is_error":is_error,"sessionId":"native"})
}

struct Lane {
    runtime: TestRuntimeRootGuard,
    server: tokio::task::JoinHandle<()>,
    discord: DiscordMockState,
    http: Arc<serenity::Http>,
    input: Fixture,
    shared: Arc<SharedData>,
}

impl Lane {
    async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::with_isolated_config();
        let message = ((chrono::Utc::now().timestamp_millis() - EPOCH) as u64) << 22;
        let input = Fixture::at(
            runtime.path().join("runtime/injected_frames.json"),
            message - 1,
            true,
        );
        let discord = DiscordMockState::new();
        discord.allow_channel(input.ticket.channel_id);
        let (proxy, _, server) = discord_mock::start(discord.clone()).await;
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        let shared = b2b_shared(None);
        Self {
            runtime,
            server,
            discord,
            http,
            input,
            shared,
        }
    }

    fn target(&self) -> TurnViewTarget {
        TurnViewTarget::intake_user_message(
            ChannelId::new(self.input.ticket.channel_id),
            serenity::MessageId::new(
                self.input
                    .ticket
                    .owning_episode
                    .as_ref()
                    .unwrap()
                    .user_message_id,
            ),
        )
    }

    fn work_path(&self) -> PathBuf {
        let episode = self.input.ticket.owning_episode.as_ref().unwrap();
        store::path(
            self.runtime.path(),
            self.input.ticket.channel_id,
            episode.user_message_id,
            &episode.turn_nonce,
        )
    }

    fn work(&self) -> store::Work {
        serde_json::from_slice(
            &fs::read(self.work_path()).expect("native b2b owes a durable reaction"),
        )
        .unwrap()
    }

    fn transcript(&self, large: bool, before_opener: &[Value], after_opener: &[Value]) -> u64 {
        let path = &self.input.ticket.source.as_ref().unwrap().transcript;
        let mut file = fs::File::create(path).unwrap();
        let mut opener = 0;
        if large {
            // Full capture sees valid records, while O only spools the new run.
            let padding = format!(
                "{}\n",
                json!({"type":"file-history-snapshot","data":"x".repeat(512 * 1024)})
            );
            while opener <= PREFIX_CAP {
                file.write_all(padding.as_bytes()).unwrap();
                opener += padding.len() as u64;
            }
        }
        for row in before_opener {
            let line = format!("{row}\n");
            file.write_all(line.as_bytes()).unwrap();
            opener += line.len() as u64;
        }
        writeln!(file, "{}", user("own", "한국어 원본 입력")).unwrap();
        for row in after_opener {
            writeln!(file, "{row}").unwrap();
        }
        opener
    }

    async fn admit(&self, opener: u64) -> NativeCleanup {
        let target = self.target();
        let start = reactions::note_intake_turn_started_current_with_attempt(
            &self.shared,
            &self.http,
            target.channel_id,
            target.message_id,
            "intake_start",
        )
        .await;
        assert!(
            start.attempt().is_some(),
            "intake registered its start attempt"
        );
        let (key, actor) = b2b_active(&self.input, &self.shared).await;
        b2b_row(&self.input);
        let prepared = NativePrepared::capture(
            &self.input.history,
            NS,
            self.input.ticket.clone(),
            key,
            Some(actor),
            &self.shared,
        )
        .await
        .unwrap();
        prepared.any_key(&self.input.history).unwrap();
        let batch = b2b_observation(&self.input, opener);
        let work = prepared
            .admit(
                &batch,
                &batch,
                0,
                &self.input.ticket.source.as_ref().unwrap().target,
                &self.input.history,
                &self.shared,
            )
            .await
            .unwrap();
        let pending = reactions::capture_intake_pending(
            &self.shared,
            target.channel_id,
            target.message_id,
            "native_b2b_fixture",
        )
        .await
        .unwrap();
        let pending = serde_json::to_value(pending).unwrap();
        let episode = work
            .admission
            .evidence
            .ticket
            .owning_episode
            .as_ref()
            .unwrap();
        assert_eq!(pending["owner_generation"], json!(episode.generation));
        assert_eq!(episode.generation, self.shared.restart.current_generation);
        assert_eq!(pending["start_attempt"], json!(start.attempt().unwrap()));
        work
    }

    async fn submit(&self, work: NativeCleanup) {
        assert!(
            b2b_submit(&self.shared, work, &self.input.history)
                .await
                .unwrap()
        );
        let saved = self
            .input
            .history
            .try_native_settlement(NS, &self.input.ticket)
            .unwrap();
        assert!(saved.cleanup_complete);
        assert!(
            inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                self.input.ticket.channel_id
            )
            .is_none()
        );
    }

    async fn post(&self, opener: u64, fail_last: bool) -> Vec<String> {
        let source = self.input.ticket.source.as_ref().unwrap();
        let source_id = source_id_for(&source.session_id, &source.transcript).unwrap();
        let mut capture = SourceCapture::open(source_id.clone(), opener).unwrap();
        let channel = self.input.ticket.channel_id;
        let spec = Initialized {
            policy_parent: None,
            channel,
            sources: vec![InitSource {
                source_id,
                delivery_start: opener,
                prefix_hash: capture.prefix_hash(),
            }],
            initial_anchor: 0,
            build_digest: "native-b2b".into(),
            at: chrono::Utc::now(),
        };
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, self.runtime.path())
            .unwrap()
            .unwrap();
        store.init_fixture_channel(&spec).unwrap();
        store
            .begin_fixture_era(&[channel], chrono::Utc::now(), |_| Ok(spec.clone()))
            .unwrap();
        let era = store.read_era().unwrap().unwrap();
        let mut output = store.open_channel(&era, channel).unwrap().unwrap();
        let mut derive = UnitDeriver::new(channel, ShadowProvider::Claude);
        let mut pieces = Vec::new();
        let end = fs::metadata(&source.transcript).unwrap().len();
        while capture.captured_through() < end {
            let CaptureOutcome::Batch(batch) = capture.poll(16 * 1024 * 1024) else {
                panic!("O did not capture the b2b transcript");
            };
            output.append_spool(&batch, &capture.prefix_hash()).unwrap();
            pieces.extend(batch.records.iter().flat_map(|row| derive.derive(row)).filter(
                |derived| matches!(derived, Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body)
            ));
        }
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let port = Arc::new(GatewayPort::new(self.http.clone(), BOT_ID));
        let mut writer = ChannelWriter::new(output, gate, port, Lease, Alarms);
        let mut posted = Vec::new();
        for (index, derived) in pieces.iter().enumerate() {
            let Derived::Piece(piece) = derived else {
                unreachable!()
            };
            let fail = fail_last && index + 1 == pieces.len();
            self.discord.refuse_message_writes(fail);
            let step = Box::pin(writer.deliver(derived)).await;
            if fail {
                assert_eq!(step, Step::Stopped);
                assert!(self.discord.refused_texts().contains(&piece.payload));
            } else {
                assert_eq!(step, Step::Done);
                posted.push(piece.payload.clone());
            }
        }
        self.discord.refuse_message_writes(false);
        posted
    }

    async fn tick(&self, shared: &Arc<SharedData>) {
        let _rest = crate::services::discord::rest_for_test(self.http.clone());
        Box::pin(run_first_tick_for_test(&self.http, shared)).await;
    }

    fn marks(&self, shared: &SharedData, mark: char) -> usize {
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .filter(|op| op.target == self.target() && op.add && op.emoji == mark)
            .count()
    }

    fn assert_mark(&self, shared: &SharedData, mark: char) {
        assert_eq!(
            (self.marks(shared, '✅'), self.marks(shared, '⚠')),
            if mark == '✅' { (1, 0) } else { (0, 1) }
        );
        assert!(matches!(
            self.work().state,
            store::State::Done {
                outcome: reactions::TurnViewTerminalOutcome::Applied,
                ..
            }
        ));
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn settles(large: bool, before: &[Value], rows: &[Value], body: &[&str], mark: char) {
    let lane = Lane::new().await;
    let opener = lane.transcript(large, before, rows);
    let work = lane.admit(opener).await;
    assert_eq!(work.admission.evidence.disposition, Disposition::Executed);
    assert_eq!(work.admission.evidence.run.as_ref().unwrap().start, opener);
    lane.submit(work).await;
    assert_eq!(lane.marks(&lane.shared, '✅'), 0);
    assert_eq!(lane.post(opener, false).await, body);
    lane.tick(&lane.shared).await;
    lane.assert_mark(&lane.shared, mark);
}

#[tokio::test]
async fn native_reaction_b2b_two_followers() {
    Box::pin(settles(
        false,
        &[],
        &[
            answer("primary body"),
            user("first", "joined one"),
            answer("first follower body"),
            user("second", "joined two"),
            answer("second follower body"),
            result(false),
        ],
        &[
            "primary body",
            "first follower body",
            "second follower body",
        ],
        '✅',
    ))
    .await;
}

#[tokio::test]
async fn native_reaction_b2b_tool_only() {
    Box::pin(settles(false, &[], &[
        json!({"type":"assistant","uuid":"tool","sessionId":"native",
            "message":{"id":"tool","role":"assistant","content":[{"type":"tool_use","id":"tool1","name":"Read","input":{}}]}}),
        json!({"type":"user","uuid":"tool-result","sessionId":"native",
            "message":{"content":[{"type":"tool_result","tool_use_id":"tool1","content":"read"}]}}),
        result(false),
    ], &[], '✅')).await;
}

#[tokio::test]
async fn native_reaction_b2b_is_error() {
    Box::pin(settles(
        false,
        &[],
        &[answer("body before error"), result(true)],
        &["body before error"],
        '⚠',
    ))
    .await;
}

#[tokio::test]
async fn native_reaction_b2b_source_beyond_prefix_cap() {
    Box::pin(settles(
        true,
        &[],
        &[answer("body in large session"), result(false)],
        &["body in large session"],
        '✅',
    ))
    .await;
}

#[tokio::test]
async fn native_reaction_b2b_body_after_stop_hook() {
    let lane = Lane::new().await;
    let opener = lane.transcript(
        false,
        &[],
        &[
            answer("in-range body"),
            json!({"type":"system","subtype":"stop_hook_summary","sessionId":"native"}),
            answer("late body after the settled closer"),
            result(false),
        ],
    );
    let work = lane.admit(opener).await;
    assert!(
        work.admission.evidence.range.1
            < fs::metadata(&lane.input.ticket.source.as_ref().unwrap().transcript)
                .unwrap()
                .len()
    );
    lane.submit(work).await;
    assert_eq!(lane.post(opener, true).await, ["in-range body"]);
    lane.tick(&lane.shared).await;
    lane.assert_mark(&lane.shared, '✅');
}

#[tokio::test]
async fn native_reaction_b2b_last_piece_refused_leaves_owed() {
    let lane = Lane::new().await;
    let opener = lane.transcript(
        false,
        &[],
        &[answer("first"), answer("refused"), result(false)],
    );
    let work = lane.admit(opener).await;
    lane.submit(work).await;
    assert_eq!(lane.post(opener, true).await, ["first"]);
    lane.tick(&lane.shared).await;
    assert_eq!(lane.work().state, store::State::Owed);
    assert!(
        lane.work().attempts > 0,
        "the tick attempted to prove the run"
    );
    assert_eq!(lane.marks(&lane.shared, '✅'), 0);
}

#[tokio::test]
async fn native_reaction_b2b_posted_work_survives_two_restarts() {
    let lane = Lane::new().await;
    let opener = lane.transcript(false, &[], &[answer("durable body"), result(false)]);
    let work = lane.admit(opener).await;
    lane.submit(work).await;
    assert_eq!(lane.post(opener, false).await, ["durable body"]);
    assert_eq!(lane.work().state, store::State::Owed);
    assert_eq!(lane.marks(&lane.shared, '✅'), 0);
    let restarted = b2b_shared(None);
    lane.tick(&restarted).await;
    lane.assert_mark(&restarted, '✅');
    let restarted_again = b2b_shared(None);
    lane.tick(&restarted_again).await;
    assert_eq!(lane.marks(&restarted_again, '✅'), 0);
    assert_eq!(
        lane.discord
            .post_count(lane.input.ticket.channel_id, "durable body"),
        1
    );
}

#[tokio::test]
async fn native_reaction_b2b_recovers_failed_capture() {
    let lane = Lane::new().await;
    let blocked = lane.runtime.path().join("runtime/discord_native_reactions");
    fs::write(&blocked, "unwritable work directory").unwrap();
    let opener = lane.transcript(false, &[], &[answer("recover me"), result(false)]);
    let work = lane.admit(opener).await;
    let watcher_pin = work.row.clone().unwrap();
    lane.submit(work).await;
    fs::remove_file(blocked).unwrap();
    assert!(!lane.work_path().exists());
    path_b_complete_for_test(
        &lane.shared,
        &lane.http,
        lane.target().channel_id,
        &watcher_pin,
    )
    .await;
    assert_eq!(
        lane.marks(&lane.shared, '✅'),
        0,
        "the registry still holds custody"
    );
    assert_eq!(lane.post(opener, false).await, ["recover me"]);
    let restarted = b2b_shared(None);
    lane.tick(&restarted).await;
    lane.assert_mark(&restarted, '✅');
    assert!(lane.work().recovered);
}

#[tokio::test]
async fn native_reaction_b2b_clear_stays_cleared() {
    let lane = Lane::new().await;
    let opener = lane.transcript(false, &[], &[answer("answer before clear"), result(false)]);
    let work = lane.admit(opener).await;
    lane.submit(work).await;
    assert_eq!(lane.post(opener, false).await, ["answer before clear"]);
    let target = lane.target();
    assert!(
        reactions::note_intake_turn_cleared(
            &lane.shared,
            &lane.http,
            target.channel_id,
            target.message_id,
            1,
            "native_b2b_watchdog"
        )
        .await
    );
    let restarted = b2b_shared(None);
    lane.tick(&restarted).await;
    assert_eq!(lane.marks(&restarted, '✅'), 0);
    assert!(matches!(
        lane.work().state,
        store::State::Done {
            outcome: reactions::TurnViewTerminalOutcome::Absent,
            ..
        }
    ));
}

#[tokio::test]
async fn native_reaction_b2b_cancelled_has_no_reaction_work() {
    let lane = Lane::new().await;
    // Claude's typed interrupted prompt is a strict cancelled closer.
    let opener = lane.transcript(
        false,
        &[],
        &[json!({"type":"user","uuid":"cancel","sessionId":"native",
        "message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}})],
    );
    let work = lane.admit(opener).await;
    assert_eq!(work.admission.evidence.disposition, Disposition::Cancelled);
    let watcher_pin = work.row.clone().unwrap();
    lane.submit(work).await;
    path_b_complete_for_test(
        &lane.shared,
        &lane.http,
        lane.target().channel_id,
        &watcher_pin,
    )
    .await;
    lane.tick(&lane.shared).await;
    assert!(!lane.work_path().exists());
    assert_eq!(lane.marks(&lane.shared, '✅'), 0);
    assert_eq!(lane.marks(&lane.shared, '⚠'), 0);
}

#[tokio::test]
async fn native_reaction_b2b_legacy_projection_cannot_consume_work() {
    let lane = Lane::new().await;
    let opener = lane.transcript(false, &[], &[answer("rollback body"), result(false)]);
    let mut work = lane.admit(opener).await;
    let row = work.row.as_mut().unwrap();
    row.user_text = "한국어 원본 입력".into();
    row.turn_start_offset = Some(opener);
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    inflight::save_inflight_state(row).unwrap();
    let row = row.clone();
    assert_eq!(lane.post(opener, false).await, ["rollback body"]);
    let legacy_file = lane.runtime.path().join(format!(
        "runtime/discord_pending_o_deliveries/claude/{}.json",
        row.channel_id
    ));
    let _rest = crate::services::discord::rest_for_test(lane.http.clone());
    let _route = crate::services::tui_o::cutover::test_override::force_channels(&[(
        row.channel_id,
        row.runtime_kind.unwrap(),
    )]);
    lane.submit(work).await;
    o_pending::capture(&ProviderKind::Claude, &row).await;
    assert!(
        legacy_file.is_file(),
        "rollback sees a real legacy pending entry"
    );
    o_pending::project(&lane.shared, &ProviderKind::Claude, row.channel_id).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&legacy_file).unwrap()).unwrap(),
        json!([])
    );
    assert_eq!(lane.work().state, store::State::Owed);
    let restarted = b2b_shared(None);
    lane.tick(&restarted).await;
    lane.assert_mark(&restarted, '✅');
    assert_eq!(lane.discord.post_count(row.channel_id, "rollback body"), 1);
}

#[tokio::test]
async fn native_reaction_b2b_path_b_before_post() {
    for is_error in [false, true] {
        let lane = Lane::new().await;
        let opener = lane.transcript(false, &[], &[answer("owned body"), result(is_error)]);
        let work = lane.admit(opener).await;
        let watcher_pin = work.row.clone().unwrap();
        lane.submit(work).await;
        path_b_complete_for_test(
            &lane.shared,
            &lane.http,
            lane.target().channel_id,
            &watcher_pin,
        )
        .await;
        assert_eq!(
            lane.marks(&lane.shared, '✅'),
            0,
            "Path B ran before O posted"
        );
        assert_eq!(lane.marks(&lane.shared, '⚠'), 0);
        assert!(lane.discord.delivered_texts().is_empty());
        assert_eq!(lane.post(opener, false).await, ["owned body"]);
        lane.tick(&lane.shared).await;
        lane.assert_mark(&lane.shared, if is_error { '⚠' } else { '✅' });
    }
}

#[tokio::test]
async fn native_reaction_b2b_path_b_preserves_non_native_marks() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    for (provider, runtime, selected) in [
        (ProviderKind::Claude, Some(ClaudeTui), true),
        (ProviderKind::Codex, Some(CodexTui), true),
        (ProviderKind::Claude, None, false),
    ] {
        let lane = Lane::new().await;
        let target = lane.target();
        assert!(
            reactions::note_intake_turn_started(
                &lane.shared,
                &lane.http,
                target.channel_id,
                target.message_id,
                1,
                "intake_start"
            )
            .await
        );
        let mut row = b2b_row(&lane.input);
        row.provider = provider.as_str().into();
        row.runtime_kind = runtime;
        let channels = if selected {
            vec![(row.channel_id, runtime.unwrap())]
        } else {
            Vec::new()
        };
        let _routing = crate::services::tui_o::cutover::test_override::force_channels(&channels);
        path_b_complete_for_test(&lane.shared, &lane.http, target.channel_id, &row).await;
        assert_eq!(
            lane.marks(&lane.shared, '✅'),
            1,
            "{provider:?} {runtime:?}"
        );
    }
}

#[tokio::test]
async fn native_reaction_b2b_restart_report_preserves_its_own_marks() {
    for (native, state, delivery_refused, expected_done) in [
        (true, RestartReportState::Succeeded, false, 0),
        (
            true,
            RestartReportState::Failed(RestartFailure::Unverified),
            false,
            0,
        ),
        (false, RestartReportState::Succeeded, false, 1),
        (
            false,
            RestartReportState::Failed(RestartFailure::RolledBack),
            false,
            1,
        ),
        (
            false,
            RestartReportState::Failed(RestartFailure::Unverified),
            true,
            0,
        ),
    ] {
        let lane = Lane::new().await;
        let target = lane.target();
        lane.discord.name_channel(target.channel_id.get(), "adk-cc");
        if native {
            let opener =
                lane.transcript(false, &[], &[answer("unposted native body"), result(false)]);
            let work = lane.admit(opener).await;
            lane.submit(work).await;
        } else {
            assert!(
                reactions::note_intake_turn_started(
                    &lane.shared,
                    &lane.http,
                    target.channel_id,
                    target.message_id,
                    1,
                    "explicit_restart"
                )
                .await
            );
        }
        let provider = ProviderKind::Claude;
        let path = restart_report::restart_report_path(
            &lane.runtime.path().join("runtime/discord_restart_reports"),
            &provider,
            target.channel_id.get(),
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            json!({
                "version": 2, "provider": "claude", "channel_id": target.channel_id.get(),
                "attempt": RestartAttempt::new(), "state": state,
                "created_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                "channel_name": "adk-cc", "user_msg_id": target.message_id.get(), "generation": 1,
            })
            .to_string(),
        )
        .unwrap();
        lane.discord.refuse_message_writes(delivery_refused);
        Box::pin(restart_report::flush_restart_reports(
            &lane.http,
            &lane.shared,
            &provider,
        ))
        .await;
        if delivery_refused {
            assert_eq!(
                lane.discord.refused_texts().len(),
                1,
                "the report attempted a POST"
            );
        } else {
            assert_eq!(
                lane.discord.delivered_texts().len(),
                1,
                "the report was posted"
            );
            assert!(!path.exists(), "the accepted report was consumed");
        }
        assert_eq!(
            lane.marks(&lane.shared, '✅'),
            expected_done,
            "{native} {state:?}"
        );
    }
}
