//! Cancelled foreground ownership through real intake, dequeue, provider and relay.

#[path = "cold_start_incident_e2e_tests.rs"]
mod cold_start_incident;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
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

fn run_scenario(scenario: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
        .block_on(scenario);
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
                        .any(|message| message.content == "ok")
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
    run_scenario(async {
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
}

fn idle_pane(row: &str) -> String {
    let border = "─".repeat(60);
    format!(
        "⏺ Done.\n\n{border}\n{row}\n{border}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n"
    )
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
fn restart_delivers_persisted_input_once_without_a_turn_row() {
    if !isolated(concat!(
        module_path!(),
        "::restart_delivers_persisted_input_once_without_a_turn_row"
    )) {
        return;
    }
    run_scenario(async {
        let mut h = harness().await;
        super::registered_bootstrap_e2e::register_channel(&h);
        let base = recent_snowflake_base();
        let (active, queued) = (base | 41, base | 42);
        let (held, _) = hold_a_turn(&h, active).await;
        h.deliver_user_message(queued, Q).await.unwrap();
        assert_eq!(queued_ids(&h).await, vec![queued]);
        let persisted = h.durable_queue();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].message_id.get(), queued);
        abort_held_intake(held).await;
        h.answer_placeholders_immediately();
        let mut shared = discord::make_shared_data_for_tests();
        let registry = Arc::new(discord::health::HealthRegistry::new());
        Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(USER_ID);
            settings.allow_all_users = true;
        }
        h.shared = shared.clone();
        h.data.shared = shared.clone();
        h.cache_relay_transport();
        registry
            .register("claude".to_string(), shared.clone())
            .await;
        h.health_registry = Some(registry);
        let cards = discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
            &h.ctx.http,
            &shared,
            &CLAUDE,
        )
        .await;
        assert!(cards.is_empty(), "the restored queue has no stale cards");
        discord::runtime_bootstrap::complete_active_reconcile(&shared).await;
        discord::spawn_turn_completion_idle_queue_listener(shared, CLAUDE);
        answered_once(&h).await;
    });
}
