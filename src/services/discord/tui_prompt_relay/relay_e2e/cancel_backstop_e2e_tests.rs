//! Cancelled foreground ownership through real intake, dequeue, provider and relay.

#[path = "cold_start_incident_e2e_tests.rs"]
mod cold_start_incident;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::discord_mock::USER_ID;
use super::stop_command_catch_up_e2e::{hold_a_turn, queued_ids, recent_snowflake_base};
use super::{AbortOnDrop, RelayE2eHarness, wait_until};
use crate::config::test_env_lock::{SharedTestEnvLockGuard, acquire_shared_test_env_lock};
use crate::services::discord::{self as discord, inflight, mailbox_snapshot, queue_io};
use crate::services::provider::{CancelToken, ProviderKind};

const WAIT: Duration = Duration::from_secs(15);
const Q: &str = "i6016 preserved queued question [cancel-reclaim-q]";
const HEAD: &str = "i6016 previous turn head already visible";
const TAIL: &str = "i6016 previous turn undelivered tail";
const CLAUDE: ProviderKind = ProviderKind::Claude;

fn fixture_env_lock() -> SharedTestEnvLockGuard {
    acquire_shared_test_env_lock()
}

fn set_fixture_path(
    _env_lock: &crate::config_live_reload::TestLiveGuard,
    key: &'static str,
    value: &Path,
) -> crate::config::TestEnvVarGuard {
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(key, value)
}

async fn harness() -> RelayE2eHarness {
    let h = RelayE2eHarness::start_inner_with_env_lock(
        super::ProviderStub::Success,
        true,
        std::future::ready(None),
        false,
        fixture_env_lock(),
    )
    .await;
    h.register_channel_in_role_map();
    h.cache_relay_transport();
    h.shared
        .restart
        .reconcile_done
        .store(true, Ordering::SeqCst);
    h.health_registry
        .as_ref()
        .unwrap()
        .register("claude".to_string(), h.shared.clone())
        .await;
    h
}

fn isolated(test: &str) -> bool {
    crate::services::tui_o::cutover::test_override::in_empty_list_process(test)
}

// Debug intake and restore futures need room on both their polling thread and runtime workers.
fn run_with_large_stack<F: std::future::Future<Output = ()> + 'static>(
    scenario: impl FnOnce() -> F + Send + 'static,
) {
    std::thread::Builder::new()
        .name("cancel-backstop-e2e".to_string())
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .thread_stack_size(16 << 20)
                .enable_all()
                .build()
                .unwrap()
                .block_on(scenario());
        })
        .unwrap()
        .join()
        .unwrap();
}

fn seed_row(
    h: &RelayE2eHarness,
    active: u64,
    token: &CancelToken,
    tmux: Option<&str>,
    output: Option<&Path>,
) -> inflight::InflightTurnState {
    let mut row = inflight::InflightTurnState::new(
        CLAUDE,
        h.channel_id.get(),
        None,
        USER_ID,
        active,
        0,
        "previous turn before its bridge disappeared".to_string(),
        None,
        tmux.map(str::to_string),
        output.map(|path| path.display().to_string()),
        None,
        0,
    );
    row.turn_nonce = token.turn_nonce().map(str::to_string);
    row.turn_start_offset = Some(0);
    inflight::save_inflight_state(&row).expect("seed the isolated inflight row");
    inflight::load_inflight_state_read_only(&CLAUDE, h.channel_id.get())
        .expect("the fixture row was persisted")
}

fn write_row(row: &inflight::InflightTurnState) {
    let root = discord::runtime_store::discord_inflight_root().expect("isolated inflight root");
    let path = inflight::inflight_state_path(&root, &CLAUDE, row.channel_id);
    std::fs::write(path, serde_json::to_vec_pretty(row).unwrap()).expect("write fixture row");
}

fn clear_row(h: &RelayE2eHarness, active: u64) {
    assert_eq!(
        inflight::clear_inflight_state_if_matches(&CLAUDE, h.channel_id.get(), active),
        inflight::GuardedClearOutcome::Cleared,
        "only the previous episode's fixture may be removed"
    );
}

// The placeholder rendezvous precedes spawn_turn_bridge; the persisted row is a separate fixture.
async fn abort_held_intake<T>(mut held: AbortOnDrop<T>) {
    let task = held.0.take().expect("placeholder-held intake task");
    task.abort();
    match task.await {
        Err(error) => assert!(error.is_cancelled(), "held intake actually ended"),
        Ok(_) => panic!("the fixture intake exited before the abort"),
    }
}

fn wake_existing(h: &RelayE2eHarness) {
    let before = h
        .shared
        .restart
        .deferred_hook_channels
        .get(&h.channel_id)
        .expect("the production cancel path already armed its backstop")
        .value()
        .clone();
    discord::schedule_deferred_idle_queue_kickoff_immediate(
        h.shared.clone(),
        CLAUDE,
        h.channel_id,
        "cancel_reclaim_e2e_wake",
    );
    let after = h
        .shared
        .restart
        .deferred_hook_channels
        .get(&h.channel_id)
        .expect("the wake reuses the existing task")
        .value()
        .clone();
    assert!(
        Arc::ptr_eq(&before, &after),
        "immediate only wakes the existing owner"
    );
}

async fn held_fire(h: &RelayE2eHarness) {
    assert!(
        wait_until(WAIT, {
            let channel = h.channel_id;
            move || {
                Box::pin(async move {
                    queue_io::cancel_backstop_test_support::backstop_waiting(channel)
                })
            }
        })
        .await,
        "the production backstop reached its slow wait"
    );
    let owner = h
        .shared
        .restart
        .deferred_hook_channels
        .get(&h.channel_id)
        .unwrap()
        .value()
        .clone();
    let before = queue_io::cancel_backstop_test_support::completed_fires(h.channel_id);
    wake_existing(h);
    let completed = wait_until(WAIT, {
        let channel = h.channel_id;
        move || {
            Box::pin(async move {
                queue_io::cancel_backstop_test_support::completed_fires(channel) > before
            })
        }
    })
    .await;
    assert!(
        completed,
        "the awakened backstop completed a real evaluation"
    );
    let after = h
        .shared
        .restart
        .deferred_hook_channels
        .get(&h.channel_id)
        .expect("a held cancelled anchor keeps a recovery owner after its fire")
        .value()
        .clone();
    assert!(
        Arc::ptr_eq(&owner, &after),
        "the same owner survives a held fire"
    );
}

async fn answered_once(h: &RelayE2eHarness) {
    let completed = wait_until(WAIT, {
        let shared = h.shared.clone();
        let channel = h.channel_id;
        let messages = h.mock.messages.clone();
        move || {
            let shared = shared.clone();
            let messages = messages.clone();
            Box::pin(async move {
                let snapshot = mailbox_snapshot(&shared, channel).await;
                snapshot.cancel_token.is_none()
                    && snapshot.intervention_queue.is_empty()
                    && snapshot.pending_user_dispatch.is_none()
                    && messages
                        .lock()
                        .unwrap()
                        .values()
                        .any(|(_, text)| text == "ok")
            })
        }
    })
    .await;
    assert!(
        completed,
        "Q must execute and answer: inputs={:?}; messages={:?}; queue={:?}",
        h.provider_inputs(),
        h.messages(),
        queued_ids(h).await
    );
    assert!(
        h.root.path().join(super::PROVIDER_INPUTS_FILE).is_file(),
        "actual provider delivery must create its recording file"
    );
    let inputs = h.provider_inputs();
    assert!(
        inputs.concat().matches(Q).count() >= 1,
        "the provider must have received Q: {inputs:?}"
    );
    assert_eq!(
        inputs.concat().matches(Q).count(),
        1,
        "Q input must occur exactly once: {inputs:?}"
    );
    assert_eq!(
        h.messages().iter().filter(|(_, text)| text == "ok").count(),
        1,
        "Q answer must remain visible exactly once"
    );
    assert!(h.durable_queue().is_empty());
    assert!(
        h.unhandled_requests().is_empty(),
        "mock must answer every production request: {:?}",
        h.unhandled_requests()
    );
}

#[test]
fn bang_stop_with_dead_bridge_parks_then_owner_runs_q_once() {
    if !isolated(concat!(
        module_path!(),
        "::bang_stop_with_dead_bridge_parks_then_owner_runs_q_once"
    )) {
        return;
    }
    run_with_large_stack(|| async {
        let h = harness().await;
        let base = recent_snowflake_base();
        let (active, queued, stop) = (base | 1, base | 2, base | 3);
        let bridge =
            discord::turn_bridge::cancel_backstop_test_support::BridgePause::install(h.channel_id);
        h.answer_placeholders_immediately();
        h.deliver_user_message(active, "long running work")
            .await
            .unwrap();
        assert!(
            bridge.wait_for_entry(WAIT).await,
            "production intake spawned a real bridge and it entered its task"
        );
        let token = h
            .mailbox()
            .await
            .cancel_token
            .expect("real foreground owner");
        let row = inflight::load_inflight_state_read_only(&CLAUDE, h.channel_id.get())
            .expect("production intake persisted inflight before handing off to the real bridge");
        assert_eq!(row.user_msg_id, active);
        assert!(row.tmux_session_name.is_none());
        let tmux = CLAUDE.build_tmux_session_name("i6016-cancelled-anchor");
        let pane = ProbePane::new(&h, &tmux);
        pane.pane("dead");
        h.deliver_user_message(queued, Q).await.unwrap();
        h.deliver_user_message(stop, "!stop").await.unwrap();
        assert!(token.cancelled.load(Ordering::SeqCst));
        assert!(
            bridge.abort_and_wait(WAIT).await,
            "the fixture-owned actual bridge ended after !stop"
        );
        drop(bridge);
        assert!(
            h.mailbox()
                .await
                .cancel_token
                .as_ref()
                .is_some_and(|now| Arc::ptr_eq(now, &token))
        );
        assert!(
            wait_until(WAIT, {
                let shared = h.shared.clone();
                let channel = h.channel_id;
                move || {
                    let shared = shared.clone();
                    Box::pin(
                        async move { shared.restart.deferred_hook_channels.contains_key(&channel) },
                    )
                }
            })
            .await,
            "production cancellation arms its backstop without a test kick"
        );
        held_fire(&h).await;
        assert_eq!(queued_ids(&h).await, vec![queued]);
        assert_eq!(h.provider_inputs().concat().matches(Q).count(), 0);
        token.bind_unmanaged_session_name(&tmux);
        assert_eq!(
            discord::zombie_foreground_release::tui_structurally_idle(&CLAUDE, &token),
            Some(true)
        );
        clear_row(&h, active);
        wake_existing(&h);
        answered_once(&h).await;
    });
}

/// A local pane probe over the existing streaming fixture's fake tmux protocol.
struct ProbePane {
    root: PathBuf,
    _path: crate::config::TestEnvVarGuard,
}

impl ProbePane {
    fn new(h: &RelayE2eHarness, tmux: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = h.root.path().to_path_buf();
        let binary = root.join("tmux");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = -V ]; then echo 'tmux 3.5'; exit 0; fi
while [ "${{1#-}}" != "$1" ]; do shift; done
echo "$*" >> '{root}/tmux-calls'
case "$*" in *"{tmux}"*) read -r state < '{root}/pane' ;; *) state=dead ;; esac
case "$1" in
 has-session) [ "$state" = dead ] && {{ echo "can't find session" >&2; exit 1; }}; exit 0 ;;
 list-panes) [ "$state" = dead ] && echo 1 || echo 0; exit 0 ;;
 display-message) for last do :; done; if [ "$last" = '#{{pane_dead}}' ]; then [ "$state" = dead ] && echo 1 || echo 0; fi; exit 0 ;;
 capture-pane) case "$state" in busy) printf '%s\n' '⏺ Running 1 shell command…' '· Actioning… (4m 7s · esc to interrupt)' ;; idle) cat '{root}/idle-pane' ;; esac; exit 0 ;;
 kill-session) echo "$*" >> '{root}/tmux-kills'; exit 0 ;;
 send-keys|load-buffer|paste-buffer) echo "$*" >> '{root}/tmux-writes'; exit 0 ;;
esac
exit 0
"#,
            root = root.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!(
            "{}:{}",
            root.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let _path = set_fixture_path(&h._env_lock, "PATH", Path::new(&path));
        std::fs::write(root.join("pane"), "dead\n").unwrap();
        std::fs::write(root.join("idle-pane"), idle_pane("❯\u{a0}")).unwrap();
        Self { root, _path }
    }

    fn pane(&self, state: &str) {
        std::fs::write(self.root.join("pane.next"), format!("{state}\n")).unwrap();
        std::fs::rename(self.root.join("pane.next"), self.root.join("pane")).unwrap();
    }

    fn writes(&self) -> String {
        std::fs::read_to_string(self.root.join("tmux-writes")).unwrap_or_default()
    }
}

fn idle_pane(row: &str) -> String {
    let border = "─".repeat(60);
    format!(
        "⏺ Done.\n\n{border}\n{row}\n{border}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n"
    )
}

/// The same real watcher loop and pane protocol used by streaming_harness_tests.
struct Watcher {
    _task: AbortOnDrop<()>,
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    heartbeat: Arc<std::sync::atomic::AtomicI64>,
    tmux: String,
    transcript: PathBuf,
    root: PathBuf,
    _path: crate::config::TestEnvVarGuard,
    _interval: crate::config::TestEnvVarGuard,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Watcher {
    async fn stop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(task) = self._task.0.take() {
            task.abort();
            let _ = task.await;
        }
    }

    fn pane(&self, state: &str) {
        std::fs::write(self.root.join("pane.next"), format!("{state}\n")).unwrap();
        std::fs::rename(self.root.join("pane.next"), self.root.join("pane")).unwrap();
    }

    async fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        let at = discord::tmux_watcher_now_ms();
        assert!(
            wait_until(WAIT, {
                let heartbeat = self.heartbeat.clone();
                move || {
                    let heartbeat = heartbeat.clone();
                    Box::pin(async move { heartbeat.load(Ordering::Acquire) > at })
                }
            })
            .await,
            "the watcher observed its pause before pending bytes were appended"
        );
    }

    fn generation(&self) {
        let path = PathBuf::from(crate::services::tmux_common::session_temp_path(
            &self.tmux,
            "generation",
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "cancel-reclaim-generation").unwrap();
    }

    fn append(&self, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&self.transcript)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn attach(h: &RelayE2eHarness, transcript: PathBuf, tmux: String) -> Self {
        Self::attach_restoring(h, transcript, tmux, None, true)
    }

    fn attach_restoring(
        h: &RelayE2eHarness,
        transcript: PathBuf,
        tmux: String,
        restored: Option<&inflight::InflightTurnState>,
        with_generation: bool,
    ) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = h.root.path().to_path_buf();
        let binary = root.join("tmux");
        let script = format!(
            r#"#!/bin/sh
while [ "${{1#-}}" != "$1" ]; do shift; done
case "$*" in *"{tmux}"*) read -r state < '{root}/pane' ;; *) state=dead ;; esac
case "$1" in
 has-session) [ "$state" = dead ] && {{ echo "can't find session" >&2; exit 1; }}; exit 0 ;;
 list-panes) [ "$state" = dead ] && echo 1 || echo 0; exit 0 ;;
 capture-pane) case "$state" in busy) printf '%s\n' '⏺ Running 1 shell command…' '· Actioning… (4m 7s · esc to interrupt)' ;; idle) cat '{root}/idle-pane' ;; esac; exit 0 ;;
 kill-session) echo "$*" >> '{root}/tmux-kills'; exit 0 ;;
esac
exit 0
"#,
            root = root.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!(
            "{}:{}",
            root.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let path_guard = set_fixture_path(&h._env_lock, "PATH", Path::new(&path));
        let interval = set_fixture_path(
            &h._env_lock,
            "AGENTDESK_STATUS_INTERVAL_SECS",
            Path::new("0"),
        );
        std::fs::write(root.join("pane"), "busy\n").unwrap();
        std::fs::write(root.join("idle-pane"), idle_pane("❯\u{a0}")).unwrap();
        let (cancelled, paused, resume_offset, pause_epoch, turn_delivered, heartbeat) = {
            let handle = h
                .shared
                .tmux_watchers
                .get(&h.channel_id)
                .expect("attached watcher");
            (
                handle.cancel.clone(),
                handle.paused.clone(),
                handle.resume_offset.clone(),
                handle.pause_epoch.clone(),
                handle.turn_delivered.clone(),
                handle.last_heartbeat_ts_ms.clone(),
            )
        };
        let restored = restored
            .and_then(|row| discord::tmux::restored_watcher_turn_from_inflight(row, &tmux, false));
        let task = tokio::spawn(discord::tmux::tmux_output_watcher_with_restore(
            h.channel_id,
            h.ctx.http.clone(),
            h.shared.clone(),
            transcript.display().to_string(),
            tmux.clone(),
            0,
            cancelled.clone(),
            paused.clone(),
            resume_offset,
            pause_epoch,
            turn_delivered,
            heartbeat.clone(),
            restored,
        ));
        let watcher = Self {
            _task: AbortOnDrop(Some(task)),
            cancelled,
            paused,
            heartbeat,
            tmux,
            transcript,
            root,
            _path: path_guard,
            _interval: interval,
        };
        watcher.pane("busy");
        if with_generation {
            watcher.generation();
        }
        watcher
    }
}

fn user(text: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type":"user","message":{"role":"user","content":text}})
    )
}

fn said(text: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type":"assistant","message":{"role":"assistant",
        "content":[{"type":"text","text":text}]}})
    )
}

fn result() -> String {
    format!(
        "{}\n",
        serde_json::json!({"type":"result","subtype":"success","result":"",
        "session_id":super::SESSION_UUID})
    )
}

#[test]
fn restart_restores_q_and_inflight_then_runs_q_once() {
    if !isolated(concat!(
        module_path!(),
        "::restart_restores_q_and_inflight_then_runs_q_once"
    )) {
        return;
    }
    run_with_large_stack(|| async {
        let mut h = harness().await;
        let base = recent_snowflake_base();
        let (active, queued) = (base | 41, base | 42);
        let (held, token) = hold_a_turn(&h, active).await;
        h.deliver_user_message(queued, Q).await.unwrap();
        assert_eq!(queued_ids(&h).await, vec![queued]);
        assert_eq!(h.durable_queue().len(), 1, "Q was persisted before restart");
        abort_held_intake(held).await;
        h.answer_placeholders_immediately();
        // Legacy row has no channel-name binding; recovery preserves the direct-provider route for Q.
        let tmux = "cancel-backstop-restored-fixture".to_string();
        let transcript = h.attach_tmux_watcher(&tmux, "cancel-reclaim-restored.jsonl");
        let mut watcher = Watcher::attach(&h, transcript.clone(), tmux.clone());
        watcher.stop().await;
        h.shared.tmux_watchers.remove(&h.channel_id);
        watcher.pane("busy");
        std::fs::write(&transcript, user("restored turn A")).unwrap();
        let anchor = h.channel_id.say(&h.ctx.http, "...").await.unwrap().id;
        let mut row = seed_row(&h, active, &token, Some(&tmux), Some(&transcript));
        row.current_msg_id = anchor.get();
        row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
        row.set_relay_owner_kind(inflight::RelayOwnerKind::Watcher);
        row.born_generation = 0;
        row.worktree_path = Some(h.root.path().display().to_string());
        row.session_id = Some(super::SESSION_UUID.to_string());
        write_row(&row);
        let root = discord::runtime_store::discord_inflight_root().unwrap();
        let row_path = inflight::inflight_state_path(&root, &CLAUDE, h.channel_id.get());
        let mut wire = serde_json::to_value(&row).unwrap();
        for field in ["turn_nonce", "relay_owner_kind", "restart_generation"] {
            wire.as_object_mut().unwrap().remove(field);
        }
        std::fs::write(&row_path, serde_json::to_vec_pretty(&wire).unwrap()).unwrap();

        // Keep the root and Discord transport, while replacing every in-memory mailbox owner.
        let shared = discord::make_shared_data_for_tests();
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(USER_ID);
            settings.allow_all_users = true;
        }
        shared.http.cached_serenity_ctx.set(h.ctx.clone()).unwrap();
        shared
            .http
            .cached_bot_token
            .set(h.data.token.clone())
            .unwrap();
        h.shared = shared.clone();
        h.data.shared = shared.clone();
        let mut completions = h.subscribe_completions();
        assert!(
            discord::restart_report::load_restart_report(&CLAUDE, h.channel_id.get()).is_none(),
            "legacy fixture exercises ordinary inflight restore without a restart report"
        );
        let cards = discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
            &h.ctx.http,
            &shared,
            &CLAUDE,
        )
        .await;
        assert!(cards.is_empty(), "the restored queue has no stale cards");
        shared.restart.reconcile_done.store(true, Ordering::SeqCst);
        let restored = h.mailbox().await;
        assert_eq!(
            restored.active_user_message_id.map(|id| id.get()),
            Some(active)
        );
        assert!(
            restored.cancel_token.is_some(),
            "legacy inflight recovered foreground ownership"
        );
        assert_eq!(
            shared
                .tmux_watchers
                .get(&h.channel_id)
                .unwrap()
                .tmux_session_name,
            tmux,
            "normal restore preserves the fixture's legacy raw tmux identity"
        );
        assert!(
            shared.core.lock().await.sessions[&h.channel_id]
                .channel_name
                .is_none(),
            "ordinary legacy restore retains Q's direct-provider route"
        );
        assert_eq!(queued_ids(&h).await, vec![queued]);
        assert!(
            h.provider_inputs().is_empty(),
            "Q cannot launch before restored A ends"
        );
        discord::spawn_turn_completion_idle_queue_listener(shared.clone(), CLAUDE);
        watcher.append(&format!(
            "{}{}",
            said("restored turn A final response"),
            result()
        ));
        watcher.pane("idle");
        let owner = tokio::time::timeout(WAIT, async {
            loop {
                let event = completions.recv().await.unwrap();
                if event.queue_is_eligible() && event.turn_id == Some(active) {
                    break event;
                }
            }
        })
        .await
        .expect("restored turn's completion event owns queue eligibility");
        assert_eq!(owner.channel_id, h.channel_id);
        answered_once(&h).await;
        let restored_identity = shared.tmux_watchers.get(&h.channel_id).map(|watcher| {
            (
                watcher.tmux_session_name.clone(),
                watcher.output_path.clone(),
                watcher.cancel.clone(),
            )
        });
        if let Some((session, output, cancel)) = restored_identity {
            shared.tmux_watchers.cancel_and_remove_channel_if_current(
                &h.channel_id,
                &session,
                &output,
                &cancel,
            );
        }
    });
}

/// The actual CLI stub records stdin, then waits on this fixture-owned FIFO before replying.
struct ProviderPause {
    fifo: PathBuf,
    entered: PathBuf,
}

impl ProviderPause {
    fn install(h: &RelayE2eHarness) -> Self {
        let fifo = h.root.path().join("provider-q-release.fifo");
        let entered = h.root.path().join("provider-q-received");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let stub = h.root.path().join("claude-stub");
        let script = std::fs::read_to_string(&stub).unwrap();
        let boundary = "echo '{\"type\":\"system\",\"subtype\":\"init\"";
        assert_eq!(script.matches(boundary).count(), 1);
        let gate = format!(
            "printf ready > '{}'\nread -r released < '{}'\n{boundary}",
            entered.display(),
            fifo.display()
        );
        std::fs::write(&stub, script.replace(boundary, &gate)).unwrap();
        Self { fifo, entered }
    }

    fn write_release(path: &Path) -> bool {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .is_ok_and(|mut fifo| fifo.write_all(b"release\n").is_ok())
    }

    async fn release(&self) {
        let fifo = self.fifo.clone();
        assert!(
            wait_until(WAIT, move || {
                let fifo = fifo.clone();
                Box::pin(async move { Self::write_release(&fifo) })
            })
            .await,
            "the actual waiting provider accepted its fixture release"
        );
    }
}

impl Drop for ProviderPause {
    fn drop(&mut self) {
        let _ = Self::write_release(&self.fifo);
    }
}
