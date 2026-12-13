//! Restart settles an admitted Herdr terminal from its persisted kind without inventing one; a prior
//! process's unadmitted turn ends as a restart without settlement ends it.
use crate::services::agent_protocol::{NativeTerminalKind, RuntimeHandoffKind};
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{busy_turn, channel_key};
use crate::services::discord::inflight::{
    InflightTurnState, inflight_runtime_root, inflight_state_path,
};
use crate::services::discord::recovery_engine::completion_delivery::RECOVERY_NEUTRAL_NOTICE;
use crate::services::discord::recovery_engine::herdr_admitted_restart::ADMITTED_ABORT_NOTICE;
use crate::services::discord::recovery_engine::herdr_admitted_restart::test_hooks::STOP_AFTER_ACK;
use crate::services::discord::recovery_engine::o_cut_recorder::DiscordRecorder;
use crate::services::provider::ProviderKind;
use crate::services::provider::cancel_token_claude_interrupt::{
    HERDR_SETTLEMENT_OVERRIDE, HerdrSubmission,
};
use crate::services::session_host::test_support::{InjectedLivenessGuard, InjectedPresenceGuard};
use crate::services::session_host::{self, HostLiveness, HostPresence, HostSessionRef};
use serenity::all::ChannelId;
use std::sync::Arc;
use std::sync::atomic::Ordering;

const FILTER: &str = "a_restart_settles_admitted_kinds_and_leaves_other_turns_as_before_pg";
const ACK_FILTER: &str = "an_admitted_ack_outlives_a_stop_before_cleanup_pg";
const HOLD_FILTER: &str = "restart_preserves_execution_nonce_input_hold_pg";
const BASE: u64 = 1_479_671_301_387_160_000;
const ACK_BASE: u64 = 1_479_671_301_387_180_000;
const QUOTA: &str = "ADK_ACT7_QUOTA";
const HOLD_BASE: u64 = 1_479_671_301_387_190_000;
/// Set on a reference restart: it restores with settlement off, as production did before it.
const REFERENCE: &str = "ADK_ACT7_REFERENCE";

/// Case `n`'s canonical execution nonce: its own, and never its inflight turn nonce.
fn execution_nonce(n: usize) -> String {
    format!("act7-execution-{n:02}")
}

/// Case `n`'s transcript result, distinct per case so a delivery names its row.
fn body(n: usize) -> String {
    format!("restart-kind-body-{n}-end")
}

/// Case `n`'s stored answer, distinct from its transcript so a completion shows which it read.
fn stored(n: usize) -> String {
    format!("restart-kind-stored-{n}-end")
}

/// Runs this binary's test `filter` as `phase` in a new process; returns the pid it printed on the
/// line holding `marker`.
fn run_phase(filter: &str, phase: &str, marker: &str, env: &[(&str, &std::ffi::OsStr)]) -> u32 {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args([filter, "--test-threads=1", "--nocapture"]);
    command.env("ADK_ACT7_PHASE", phase);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{phase}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = stdout
        .lines()
        .find(|line| line.contains(marker))
        .unwrap_or_else(|| panic!("{phase} printed no {marker}: {stdout}"));
    let pid = line
        .split("pid=")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert_ne!(pid, std::process::id());
    pid
}

/// A prior process and its restart, each in a new process of `filter`; a `reference` restart runs
/// without settlement. Returns the root the restart wrote each case's outcome under.
async fn restart_run(filter: &str, reference: bool) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    db.connect_and_migrate().await.close().await;
    let mut env = vec![
        ("ADK_ACT7_ROOT", root.path().as_os_str()),
        ("ADK_ACT7_DB", std::ffi::OsStr::new(&db.database_url)),
    ];
    env.extend(reference.then_some((REFERENCE, std::ffi::OsStr::new("1"))));
    let persist = run_phase(filter, "PERSIST", "ACT7_PHASE PERSIST", &env);
    let restore = run_phase(filter, "RESTORE", "ACT7_RESTORE_RETURNED", &env);
    assert_ne!(persist, restore);
    db.drop().await;
    root
}

/// A restarted turn this process never started is no turn of its own: each case whose outcome the
/// reference restart wrote ended the same way, and exactly `legacy` of them did.
async fn legacy_matches_reference(filter: &str, cases: usize, legacy: usize) {
    let restarted = restart_run(filter, false).await;
    let reference = restart_run(filter, true).await;
    let outcome = |root: &tempfile::TempDir, n| {
        std::fs::read_to_string(root.path().join(format!("{n}.outcome"))).ok()
    };
    let mut compared = 0;
    for n in 0..cases {
        if let Some(expected) = outcome(&reference, n) {
            assert_eq!(outcome(&restarted, n), Some(expected), "case={n}");
            compared += 1;
        }
    }
    assert_eq!(
        compared, legacy,
        "every restarted turn of a prior process was compared"
    );
}

/// What a restart left of case `n` that a reference restart must leave the same.
async fn write_outcome(
    phase: &Phase,
    n: usize,
    channel: ChannelId,
    shown: &[String],
    before: &[u8],
) {
    let row = std::fs::read(phase.path(channel)).ok();
    let session = phase
        .shared
        .core
        .lock()
        .await
        .sessions
        .contains_key(&channel);
    let outcome = format!(
        "shown={shown:?} row={} unchanged={} session={session} mailbox={}",
        row.is_some(),
        row.as_deref() == Some(before),
        phase.shared.mailbox_peek(channel).is_some(),
    );
    std::fs::write(phase.root.join(format!("{n}.outcome")), outcome).unwrap();
}

/// One child phase's runtime: the shared root and database the parent made.
struct Phase {
    name: String,
    root: std::path::PathBuf,
    _root: crate::config::test_env::TestEnvVarGuard,
    _legacy_output: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    pool: sqlx::PgPool,
    shared: Arc<crate::services::discord::SharedData>,
    provider: ProviderKind,
}

impl Phase {
    async fn open() -> Option<Self> {
        let name = std::env::var("ADK_ACT7_PHASE").ok()?;
        let root = std::path::PathBuf::from(std::env::var_os("ADK_ACT7_ROOT").unwrap());
        let root_guard = crate::config::set_agentdesk_root_for_test(&root);
        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        // A reference restart runs as production did before settlement existed.
        let reference = name == "RESTORE" && std::env::var_os(REFERENCE).is_some();
        HERDR_SETTLEMENT_OVERRIDE.set(!reference);
        let pool = crate::db::postgres::connect_test_pool_with_max_connections(
            &std::env::var("ADK_ACT7_DB").unwrap(),
            "act7 restart",
            4,
        )
        .await
        .unwrap();
        let shared = shared_on(&pool).await;
        Some(Self {
            name,
            root,
            _root: root_guard,
            _legacy_output: legacy,
            pool,
            shared,
            provider: ProviderKind::Claude,
        })
    }

    fn path(&self, channel: ChannelId) -> std::path::PathBuf {
        inflight_state_path(
            &inflight_runtime_root().unwrap(),
            &self.provider,
            channel.get(),
        )
    }

    fn durable(&self, channel: ChannelId) -> Option<InflightTurnState> {
        crate::services::discord::inflight::load_inflight_state(&self.provider, channel.get())
    }

    /// Seeds case `n` as a prior process left it: a busy Herdr turn whose row `edit` shapes.
    async fn persist(
        &self,
        n: usize,
        channel: ChannelId,
        name: &str,
        edit: impl FnOnce(&mut InflightTurnState),
    ) -> Arc<crate::services::provider::CancelToken> {
        let shared = &self.shared;
        let key = channel_key(shared, name);
        // The session's canonical Bound record names this case's own execution and pane.
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        let mut owner = test_support::owner(&channel.get().to_string());
        owner.logical_key = name.to_owned();
        let record = test_support::record(&owner, &execution_nonce(n), HostedState::Bound);
        let seed = crate::services::discord::inflight::seed_session_row_keyed;
        seed(
            &self.pool,
            &key,
            channel.get(),
            Some(test_support::wire(&record)),
        )
        .await;
        let marker = session_host::session_temp_path(name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, "herdr").unwrap();
        let token = busy_turn(shared, channel, name).await;
        let source = self.root.join(format!("{}.jsonl", channel.get()));
        std::fs::write(
            &source,
            format!(
                "{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"{}\"}}\n",
                body(n)
            ),
        )
        .unwrap();
        let mut row = self.durable(channel).unwrap();
        row.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
        row.output_path = Some(source.display().to_string());
        edit(&mut row);
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        token
    }

    /// Runs restart recovery against a fresh fake Discord; the markers show it entered and returned.
    async fn restore(&self) -> DiscordRecorder {
        let discord = crate::services::discord::recovery_engine::o_cut_recorder::start(BASE).await;
        println!("ACT7_RESTORE_ENTERED pid={}", std::process::id());
        crate::services::discord::recovery_engine::restore_inflight_turns(
            &discord.http,
            &self.shared,
            &self.provider,
        )
        .await;
        println!("ACT7_RESTORE_RETURNED pid={}", std::process::id());
        discord
    }

    async fn close(self, cases: usize) {
        println!(
            "ACT7_PHASE {} pid={} cases={cases}",
            self.name,
            std::process::id()
        );
        self.pool.close().await;
        HERDR_SETTLEMENT_OVERRIDE.set(true);
    }
}

/// What `discord` was asked to write to `channel`.
fn written(discord: &DiscordRecorder, channel: ChannelId) -> Vec<String> {
    let path = format!("/channels/{}/messages", channel.get());
    discord
        .calls()
        .into_iter()
        .filter(|call| {
            (call.route.starts_with("POST ") || call.route.starts_with("PATCH "))
                && call.route.contains(&path)
        })
        .map(|call| call.content.unwrap_or_default())
        .collect()
}

/// What restart must leave for each admitted case.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Expect {
    /// Unadmitted: no turn of this process, so restart takes it as a reference restart does.
    Legacy,
    /// Shows `text` on its channel, never the transcript body, and its row is cleared.
    Settled(&'static str),
    /// Its delivery was already recorded: nothing written, row cleared.
    CleanupOnly,
    /// Unsettleable here: nothing written, row byte-for-byte.
    Kept,
}

/// The two phases run in different processes; the persisted bytes outlive token and registry state,
/// and a reference pair restores without settlement for the turns no process here started.
#[tokio::test(flavor = "current_thread")]
async fn a_restart_settles_admitted_kinds_and_leaves_other_turns_as_before_pg() {
    if std::env::var("ADK_ACT7_PHASE").is_err() {
        legacy_matches_reference(FILTER, RESTART_CASES, REFERENCE_CASES).await;
        return;
    }
    let phase = Phase::open().await.unwrap();
    let cases = restart_cases(&phase).await;
    phase.close(cases).await;
}

const RESTART_CASES: usize = 16;
const REFERENCE_CASES: usize = 9;

#[cfg(test)]
async fn restart_cases(phase: &Phase) -> usize {
    use NativeTerminalKind::{Aborted, Completed};
    // (kind, expectation): 3/10 Aborted (10 un-anchored), 4 a stored body, 7 a recorded delivery,
    // 8 no stored body, 9 a drain restart's body, 15 a hot swap's handoff (row kept, no receipt).
    let cases = [
        (None, Expect::Legacy),
        (None, Expect::Legacy),
        (None, Expect::Legacy),
        (Some(Aborted), Expect::Settled(ADMITTED_ABORT_NOTICE)),
        // Unpinned answers on a TUI channel O has not adopted end with the neutral notice.
        (Some(Completed), Expect::Settled(RECOVERY_NEUTRAL_NOTICE)),
        (None, Expect::Legacy),
        (None, Expect::Legacy),
        (Some(Completed), Expect::CleanupOnly),
        (Some(Completed), Expect::Kept),
        (Some(Completed), Expect::Settled(RECOVERY_NEUTRAL_NOTICE)),
        (Some(Aborted), Expect::Settled(ADMITTED_ABORT_NOTICE)),
        (None, Expect::Legacy), // Cold intent before any input or own-start.
        (None, Expect::Legacy), // Source inode replaced after persistence.
        (None, Expect::Legacy), // No source baseline was admitted.
        (None, Expect::Legacy), // Source absent and mailbox not reconstructed.
        (Some(Completed), Expect::Kept),
    ];
    assert_eq!(cases.len(), RESTART_CASES);
    let reference = std::env::var_os(REFERENCE).is_some();
    let expected = if reference {
        REFERENCE_CASES
    } else {
        RESTART_CASES
    };
    // Number the cases before selecting them so both restarts refer to the same rows.
    let selected = cases
        .into_iter()
        .enumerate()
        .filter(|(_, (_, expect))| !reference || *expect == Expect::Legacy);
    let (mut guards, mut warm) = (Vec::new(), Vec::new());
    let mut persisted = 0;
    for (n, (kind, _)) in selected.clone() {
        let channel = ChannelId::new(BASE + n as u64);
        let name = phase
            .provider
            .build_tmux_session_name(&format!("act7-held-{n}"));
        let session = HostSessionRef::tmux(&name);
        guards.push((
            InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(session, HostPresence::Present),
        ));
        let before_path = phase.root.join(format!("{n}.before"));
        if phase.name == "PERSIST" {
            let token = phase
                .persist(n, channel, &name, |row| {
                    row.tui_terminal_kind = kind;
                    if kind.is_some() && n != 8 {
                        row.full_response = stored(n);
                    }
                    if kind.is_some() {
                        row.input_origin_ids = vec![format!("G-act7-{n}")];
                    }
                    if n == 15 {
                        row.set_restart_mode(
                            crate::domain::lifecycle::InflightRestartMode::HotSwapHandoff,
                        );
                    }
                    // Case 7 stopped after its delivery was recorded, before its row was cleared.
                    row.terminal_delivery_committed = n == 7;
                    if n == 9 {
                        row.set_restart_mode(
                            crate::domain::lifecycle::InflightRestartMode::DrainRestart,
                        );
                    }
                    if n == 13 || n == 14 {
                        row.output_path = None;
                    }
                    if n == 0 || n == 10 {
                        row.current_msg_id = 0;
                    }
                })
                .await;
            let owner = crate::db::dispatched_sessions::hosted_execution::HostedOwner {
                provider: phase.provider.as_str().into(),
                channel_id: channel.to_string(),
                discord_token_hash: phase.shared.token_hash.clone(),
                logical_key: name.clone(),
                owner_node: "test".into(),
                runtime_root: phase.root.display().to_string(),
            };
            let intent = token.prepare_herdr_interrupt(phase.provider.clone(), &owner);
            intent.submission.lock().unwrap().submission = if n == 11 {
                HerdrSubmission::Unsubmitted
            } else if n == 2 {
                HerdrSubmission::Unknown
            } else {
                HerdrSubmission::Submitted
            };
            intent.user_stop.store(n < 3 || n == 11, Ordering::Release);
            if n == 1 || n == 2 {
                token.bind_claude_tmux_session(&name);
                assert!(token.claim_claude_interrupt());
                let guard = token.lock_current_claude_interrupt_session(&name);
                guard
                    .expect("the seeded turn owns its delivery")
                    .commit_success(Ok::<_, String>(()))
                    .unwrap();
                assert!(
                    !token.claim_claude_interrupt(),
                    "Sent and Indeterminate spend the claim"
                );
            }
            if n == 5 {
                let mut legacy: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(phase.path(channel)).unwrap()).unwrap();
                legacy.as_object_mut().unwrap().remove("tui_terminal_kind");
                std::fs::write(phase.path(channel), serde_json::to_vec(&legacy).unwrap()).unwrap();
            }
            std::fs::write(&before_path, std::fs::read(phase.path(channel)).unwrap()).unwrap();
            if n == 6 {
                std::fs::write(phase.root.join(format!("{}.jsonl", channel.get())), "").unwrap();
            }
            if n == 12 {
                let source = phase.root.join(format!("{}.jsonl", channel.get()));
                let old = std::fs::metadata(&source).unwrap();
                let replacement = phase.root.join("replacement.jsonl");
                std::fs::write(&replacement, body(n)).unwrap();
                std::fs::rename(&replacement, &source).unwrap();
                assert_ne!(
                    crate::services::tui_o::shadow::capture::file_identity(&old),
                    crate::services::tui_o::shadow::capture::file_identity(
                        &std::fs::metadata(&source).unwrap()
                    ),
                );
            }
            if n == 14 {
                std::fs::remove_file(phase.root.join(format!("{}.jsonl", channel.get()))).unwrap();
            }
            let source = phase.root.join(format!("{}.jsonl", channel.get()));
            if source.exists() {
                std::fs::write(
                    phase.root.join(format!("{n}.source-before")),
                    std::fs::read(&source).unwrap(),
                )
                .unwrap();
            }
            assert!(token.herdr_interrupt_state().is_some());
            if n == 11 {
                assert_eq!(
                    intent.submission.lock().unwrap().submission,
                    HerdrSubmission::Unsubmitted
                );
                assert!(intent.user_stop.load(Ordering::Acquire));
                assert!(intent.turn_start.get().is_none());
                assert!(intent.seen_turn_id().is_none());
                assert!(token.claim_claude_interrupt());
                assert!(token.release_claude_interrupt_claim());
            }
            persisted += 1;
        } else {
            // Judged after the restore effects, so a warm restart fails there first.
            warm.extend(phase.shared.mailbox_peek(channel).map(|_| n));
        }
    }
    if phase.name == "PERSIST" {
        assert_eq!(
            persisted, expected,
            "cases persisted (reference={reference})"
        );
    }
    if phase.name == "RESTORE" {
        let rig = session_host::herdr_socket_rig_tests::HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let discord = phase.restore().await;
        assert!(
            rig.sends().is_empty(),
            "restart must not replay Escape or another input"
        );
        for (n, (kind, expect)) in selected {
            let channel = ChannelId::new(BASE + n as u64);
            let shown = written(&discord, channel);
            let before = std::fs::read(phase.root.join(format!("{n}.before"))).unwrap();
            let case = format!("case={n} kind={kind:?} expect={expect:?} shown={shown:?}");
            if expect == Expect::Legacy {
                write_outcome(phase, n, channel, &shown, &before).await;
                continue;
            }
            assert!(
                shown.iter().all(|text| !text.contains(&body(n))),
                "{case}: a transcript result is never the restart terminal"
            );
            match expect {
                Expect::Settled(text) => {
                    assert_eq!(
                        shown.iter().filter(|c| c.contains(text)).count(),
                        1,
                        "{case}"
                    );
                    assert!(phase.durable(channel).is_none(), "{case}");
                }
                Expect::CleanupOnly => {
                    assert!(shown.is_empty(), "{case}");
                    assert!(phase.durable(channel).is_none(), "{case}");
                }
                Expect::Legacy => unreachable!("written as an outcome above"),
                Expect::Kept => {
                    assert!(shown.is_empty(), "{case}");
                    let row = phase
                        .durable(channel)
                        .unwrap_or_else(|| panic!("the row stays {case}"));
                    assert_eq!(row.tui_terminal_kind, kind);
                    assert_eq!(
                        std::fs::read(phase.path(channel)).unwrap(),
                        before,
                        "{case}"
                    );
                }
            }
            // A settled terminal records its own end under the execution id; a kept row none.
            let seeded: InflightTurnState = serde_json::from_slice(&before).unwrap();
            let ended = match (expect, kind) {
                (Expect::Kept, _) => None,
                (_, Some(Aborted)) => Some("cancelled".to_string()),
                (Expect::Settled(RECOVERY_NEUTRAL_NOTICE), _) => Some("failed".to_string()),
                _ => Some("completed".to_string()),
            };
            let receipt: Option<(Vec<String>, String)> = sqlx::query_as(
                "SELECT consumed_origin_ids, terminal_outcome FROM turns
                 WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
            )
            .bind(format!("discord:{}:{}", channel.get(), seeded.user_msg_id))
            .fetch_optional(&phase.pool)
            .await
            .unwrap();
            let origins = seeded.input_origin_ids;
            assert_eq!(receipt, ended.map(|end| (origins, end)), "{case}");
            let source = phase.root.join(format!("{}.jsonl", channel.get()));
            let source_before = phase.root.join(format!("{n}.source-before"));
            assert_eq!(
                std::fs::read(source).ok(),
                std::fs::read(source_before).ok(),
                "{case}: source cursor evidence stays unchanged"
            );
        }
        assert!(warm.is_empty(), "a process restart has no warm mailbox");
    }
    drop(guards);
    expected
}

/// A restart that stops right after its delivery ack leaves the ack durable; the next process
/// clears the row without writing to Discord again.
#[tokio::test(flavor = "current_thread")]
async fn an_admitted_ack_outlives_a_stop_before_cleanup_pg() {
    if let Ok(ownership) = std::env::var(QUOTA) {
        quota_restart_child(ownership == "O").await;
        return;
    }
    if std::env::var("ADK_ACT7_PHASE").is_err() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        pool.close().await;
        let env = [
            ("ADK_ACT7_ROOT", root.path().as_os_str()),
            ("ADK_ACT7_DB", std::ffi::OsStr::new(&db.database_url)),
        ];
        let stop = [env[0], env[1], (STOP_AFTER_ACK, std::ffi::OsStr::new("1"))];
        let pids = [
            run_phase(ACK_FILTER, "PERSIST", "ACT7_PHASE PERSIST", &env),
            run_phase(
                ACK_FILTER,
                "RESTORE_AFTER_ACK_STOP",
                "RESTART_KIND_ACK_STOP",
                &stop,
            ),
            run_phase(
                ACK_FILTER,
                "RESTORE_CLEANUP",
                "ACT7_PHASE RESTORE_CLEANUP",
                &env,
            ),
        ];
        assert!(pids[0] != pids[1] && pids[1] != pids[2] && pids[0] != pids[2]);
        for ownership in ["legacy", "O"] {
            let quota_root = tempfile::tempdir().unwrap();
            let env = [
                ("ADK_ACT7_ROOT", quota_root.path().as_os_str()),
                env[1],
                (QUOTA, std::ffi::OsStr::new(ownership)),
            ];
            let runs = [
                run_phase(ACK_FILTER, "QUOTA_PERSIST", "QUOTA_ADMISSION_STOP", &env),
                run_phase(ACK_FILTER, "QUOTA_RESTORE", "QUOTA_ACK_STOP", &env),
                run_phase(
                    ACK_FILTER,
                    "QUOTA_CLEANUP",
                    "ACT7_PHASE QUOTA_CLEANUP",
                    &env,
                ),
            ];
            assert!(runs[0] != runs[1] && runs[1] != runs[2] && runs[0] != runs[2]);
        }
        db.drop().await;
        return;
    }
    let phase = Phase::open().await.unwrap();
    let channel = ChannelId::new(ACK_BASE);
    let name = phase.provider.build_tmux_session_name("act7-ack-stop");
    let session = HostSessionRef::tmux(&name);
    let _guards = (
        InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
        InjectedPresenceGuard::set(session, HostPresence::Present),
    );
    match phase.name.as_str() {
        "PERSIST" => {
            phase
                .persist(0, channel, &name, |row| {
                    row.tui_terminal_kind = Some(NativeTerminalKind::Aborted);
                })
                .await;
        }
        "RESTORE_AFTER_ACK_STOP" => {
            phase.restore().await;
            unreachable!("the stop hook ends this process after the ack");
        }
        _ => {
            let row = phase
                .durable(channel)
                .expect("the acked row outlived the stop");
            assert!(row.terminal_delivery_committed, "the ack is durable");
            assert_eq!(row.tui_terminal_kind, Some(NativeTerminalKind::Aborted));
            let discord = phase.restore().await;
            assert!(
                written(&discord, channel).is_empty(),
                "{:?}",
                discord.calls()
            );
            assert!(phase.durable(channel).is_none(), "cleanup clears the row");
        }
    }
    phase.close(1).await;
}

async fn quota_restart_child(owned: bool) {
    use crate::db::turns::TerminalOutcome;
    use crate::services::agent_protocol::CodexTurnError;
    use crate::services::discord::recovery_engine::herdr_admitted_restart::test_hooks;
    let mut phase = Phase::open().await.unwrap();
    phase.provider = ProviderKind::Codex;
    phase.shared.settings.write().await.provider = phase.provider.clone();
    let channel = ChannelId::new(ACK_BASE + if owned { 2 } else { 1 });
    let ownership = [(channel.get(), RuntimeHandoffKind::CodexTui)];
    let _cut = crate::services::tui_o::cutover::test_override::force_channels(if owned {
        &ownership
    } else {
        &[]
    });
    let message = if owned {
        "Usage limit reached. Try again at Dec 13th, 2026 10:29 AM."
    } else {
        "Usage limit reached. Try again at 2026-12-13T10:29:00+09:00."
    };
    let error = CodexTurnError {
        message: message.into(),
        code: "usage_limit_exceeded".into(),
    };
    let name = phase.provider.build_tmux_session_name("act7-quota-stop");
    let session = HostSessionRef::tmux(&name);
    let _host = (
        InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
        InjectedPresenceGuard::set(session, HostPresence::Present),
    );
    if phase.name == "QUOTA_PERSIST" {
        test_hooks::stop_after_admitted_persist(
            channel.get(),
            Box::new(|kind| {
                assert_eq!(kind, Some(NativeTerminalKind::Completed));
                println!("QUOTA_ADMISSION_STOP pid={}", std::process::id());
                std::process::exit(0);
            }),
        );
        admit_quota_rollout(&phase, channel, &name, &error).await;
        unreachable!("the admission must reach the durable stop");
    }

    let row = phase
        .durable(channel)
        .expect("the admitted row survived the process stop");
    assert_eq!(row.tui_terminal_kind, Some(NativeTerminalKind::Completed));
    assert_eq!(row.tui_terminal_error.as_ref(), Some(&error));
    assert!(row.full_response.is_empty());
    assert!(!row.terminal_delivery_committed);
    let discord = Arc::new(
        crate::services::discord::recovery_engine::o_cut_recorder::start(channel.get()).await,
    );
    if phase.name == "QUOTA_RESTORE" {
        assert!(row.terminal_receipt.is_none());
        let recorder = discord.clone();
        test_hooks::set_before_cleanup(Box::new(move || {
            Box::pin(async move {
                let shown = written(&recorder, channel);
                assert_eq!(shown.len(), 1, "{shown:?}");
                assert!(shown[0].contains("Codex 계정 사용량 한도에 도달"));
                assert!(shown[0].contains("2026-12-13 10:29:00 KST"));
                assert!(!shown[0].contains("응답 내용 없이"));
                println!("QUOTA_ACK_STOP pid={}", std::process::id());
                std::process::exit(0);
            })
        }));
    } else {
        let receipt = row
            .terminal_receipt
            .expect("the ACK survived the process stop");
        assert_eq!(receipt.outcome, TerminalOutcome::Failed);
        assert_eq!(receipt.codex_quota_ack.unwrap().message_id.get(), 900_001);
    }
    crate::services::discord::recovery_engine::restore_inflight_turns(
        &discord.http,
        &phase.shared,
        &phase.provider,
    )
    .await;
    assert_eq!(
        phase.name, "QUOTA_CLEANUP",
        "restart never reached the ACK stop"
    );
    assert!(written(&discord, channel).is_empty());
    assert!(phase.durable(channel).is_none());
    let receipt: String =
        sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
            .bind(format!("discord:{}:{}", channel.get(), row.user_msg_id))
            .fetch_one(&phase.pool)
            .await
            .unwrap();
    assert_eq!(receipt, "failed");
    phase.close(1).await;
}

async fn admit_quota_rollout(
    phase: &Phase,
    channel: ChannelId,
    name: &str,
    error: &crate::services::agent_protocol::CodexTurnError,
) {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::discord::inflight::{InflightTurnIdentity, save_inflight_state};
    use crate::services::provider::{
        CancelToken, ReadOutputResult, cancel_token_claude_interrupt::HerdrTurnStart,
    };
    use crate::services::tui_prompt_dedupe::binding_events as events;
    use serde_json::json;

    let marker = session_host::session_temp_path(name, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    let path = phase.root.join("quota.jsonl");
    let complete = |turn: Option<&str>, message: &str, code: &str| {
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,
            "error":{"message":message,"codex_error_info":code}}})
    };
    let rollout = format!(
        "{}\n{}\n{}\n{}\n",
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}),
        complete(Some("t0"), "foreign error", "foreign"),
        complete(None, "anonymous error", "anonymous"),
        complete(Some("t1"), &error.message, &error.code)
    );
    std::fs::write(&path, &rollout).unwrap();
    let path = std::fs::canonicalize(path).unwrap();
    let (dev, ino) = events::file_identity(&std::fs::metadata(&path).unwrap());
    let raw_session = "act7-quota-session";
    let token = Arc::new(CancelToken::new());
    token.bind_unmanaged_session_name(name);
    let owner = HostedOwner {
        provider: phase.provider.as_str().into(),
        discord_token_hash: phase.shared.token_hash.clone(),
        channel_id: channel.to_string(),
        logical_key: name.into(),
        owner_node: "test".into(),
        runtime_root: phase.root.display().to_string(),
    };
    let execution = execution_nonce(42);
    let now = chrono::Utc::now();
    let event = events::BindingEvent {
        seq: 1,
        channel_id: channel.get(),
        provider: owner.provider.clone(),
        tmux_session: name.into(),
        execution_nonce: Some(execution.clone()),
        old: None,
        new: events::BindingTarget::Source(events::SourceId {
            session_id: raw_session.into(),
            path: path.clone(),
            dev,
            ino,
        }),
        cause: events::BindingCause::Startup,
        parent_hint: None,
        evidence: events::BindingEvidence {
            hook_event: None,
            received_at: now,
        },
        committed_at: now,
    };
    events::set_test_root(Some(&phase.root));
    let log = events::log_path(channel.get()).unwrap().unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(log, format!("{}\n", serde_json::to_string(&event).unwrap())).unwrap();
    assert!(
        token
            .prepare_herdr_interrupt(phase.provider.clone(), &owner)
            .record_turn_start(HerdrTurnStart {
                execution_nonce: execution,
                source: path.clone(),
                file: Some((dev, ino)),
                offset: 0,
                submitted_at: None
            })
    );
    let user = serenity::all::MessageId::new(channel.get() + 1);
    let mut row = InflightTurnState::new(
        phase.provider.clone(),
        channel.get(),
        None,
        7,
        user.get(),
        0,
        "quota request".into(),
        Some(raw_session.into()),
        Some(name.into()),
        Some(path.display().to_string()),
        None,
        0,
    );
    row.turn_nonce = token.turn_nonce().map(str::to_owned);
    row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    row.turn_start_offset = Some(0);
    row.anchorless_turn_mode = true;
    row.input_origin_ids.push("act7-quota-origin".into());
    save_inflight_state(&row).unwrap();
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &phase.shared,
            channel,
            token.clone(),
            serenity::all::UserId::new(7),
            user,
        )
        .await
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let result = crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
        &path,
        0,
        Some(raw_session),
        tx,
        Some(token.clone()),
        || false,
    )
    .unwrap();
    let end = rollout.len() as u64;
    assert_eq!(result, ReadOutputResult::Completed { offset: end });
    let frames: Vec<_> = rx
        .try_iter()
        .filter(|frame| {
            matches!(
                frame,
                StreamMessage::CodexTuiTerminalDone { .. }
                    | StreamMessage::Done { .. }
                    | StreamMessage::Error { .. }
            )
        })
        .collect();
    assert_eq!(frames.len(), 1, "{frames:?}");
    let expected = InflightTurnIdentity::from_state(&row);
    let mut baseline = row.clone();
    let outcome = row
        .admit_tui_terminal_frame(
            &mut baseline,
            &expected,
            true,
            (&phase.shared, &token),
            "",
            frames.into_iter().next().unwrap(),
        )
        .await;
    panic!("the admission did not stop: {outcome:?}");
}

/// The canonical Bound record of `name`'s session, as the executor loads it.
async fn canonical_execution(
    phase: &Phase,
    name: &str,
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let key = channel_key(&phase.shared, name);
    let lookup = load_hosted_execution_pg(&phase.pool, HostedLookupKey::SessionKey(&key)).await;
    let HostedLookup::Found(found) = lookup else {
        panic!("{name}: no canonical row: {lookup:?}");
    };
    let HostedRecord::Known(record) = found.record else {
        panic!("{name}: no readable record");
    };
    record
}

const HOLD_CASES: usize = 3;

/// A turn's input hold names its canonical execution nonce, the key the executor checks; a restart
/// keeps that hold, never keys one by the turn nonce, and ends the row as a reference restart does.
#[cfg(test)]
#[tokio::test(flavor = "current_thread")]
async fn restart_preserves_execution_nonce_input_hold_pg() {
    use crate::services::claude::herdr_turn::{hold, input_holds, not_held};
    if std::env::var("ADK_ACT7_PHASE").is_err() {
        legacy_matches_reference(HOLD_FILTER, HOLD_CASES, HOLD_CASES).await;
        return;
    }
    let phase = Phase::open().await.unwrap();
    let holds_before = phase.root.join("holds.before");
    let mut guards = Vec::new();
    let mut nonces = Vec::new();
    for n in 0..HOLD_CASES {
        let channel = ChannelId::new(HOLD_BASE + n as u64);
        let name = phase
            .provider
            .build_tmux_session_name(&format!("act7-hold-{n}"));
        let session = HostSessionRef::tmux(&name);
        guards.push((
            InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(session, HostPresence::Present),
        ));
        if phase.name != "PERSIST" {
            continue;
        }
        phase.persist(n, channel, &name, |_| {}).await;
        let row = phase.durable(channel).unwrap();
        let record = canonical_execution(&phase, &name).await;
        assert_eq!(record.source_ref.execution_nonce, record.execution_nonce);
        assert_eq!(record.owner.channel_id, row.channel_id.to_string());
        assert_eq!(
            Some(&record.owner.logical_key),
            row.tmux_session_name.as_ref()
        );
        let turn = row.turn_nonce.clone().unwrap();
        assert_ne!(
            turn, record.execution_nonce,
            "the turn nonce is not the execution's"
        );
        nonces.push(record.execution_nonce.clone());
        let key = record.execution_nonce;
        hold(&key).unwrap();
        assert_eq!(input_holds().unwrap().len(), n + 1);
        std::fs::write(
            phase.root.join(format!("hold-{n}.before")),
            std::fs::read(phase.path(channel)).unwrap(),
        )
        .unwrap();
    }
    if phase.name == "PERSIST" {
        nonces.sort();
        nonces.dedup();
        assert_eq!(nonces.len(), HOLD_CASES, "each case has its own execution");
        let holds = serde_json::to_vec(&input_holds().unwrap()).unwrap();
        std::fs::write(&holds_before, holds).unwrap();
    } else {
        let rig = session_host::herdr_socket_rig_tests::HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let discord = phase.restore().await;
        assert!(rig.sends().is_empty(), "restart writes nothing to a pane");
        for n in 0..HOLD_CASES {
            let channel = ChannelId::new(HOLD_BASE + n as u64);
            let name = phase
                .provider
                .build_tmux_session_name(&format!("act7-hold-{n}"));
            let before = std::fs::read(phase.root.join(format!("hold-{n}.before"))).unwrap();
            write_outcome(&phase, n, channel, &written(&discord, channel), &before).await;
            let nonce = canonical_execution(&phase, &name).await.execution_nonce;
            assert!(
                not_held(&nonce).is_err(),
                "case={n}: the executor's check of {nonce} still refuses input after restart"
            );
            let row: InflightTurnState = serde_json::from_slice(&before).unwrap();
            let turn = row.turn_nonce.unwrap();
            assert_eq!(not_held(&turn), Ok(()), "case={n}: no hold names the turn");
        }
        let holds = serde_json::to_vec(&input_holds().unwrap()).unwrap();
        assert_eq!(
            holds,
            std::fs::read(&holds_before).unwrap(),
            "holds as recorded"
        );
    }
    drop(guards);
    phase.close(HOLD_CASES).await;
}
