//! Which rows boot restore leaves to the end pass, and that the end pass's clear removes only the
//! turn it read; the end-to-end scenarios run in `rig`.
use super::row_end_hook_tests::{CURRENT, PRIOR};
use super::*;
use crate::services::session_host;

const CHANNEL: u64 = 5_340_871_001;
const NONCE: &str = "turn-row-end";

/// A fresh runtime root whose process generation is `CURRENT`.
struct Root {
    _dir: tempfile::TempDir,
    _env: crate::config::test_env::TestEnvVarGuard,
}

fn root() -> Root {
    let dir = tempfile::tempdir().unwrap();
    let env = crate::config::set_agentdesk_root_for_test(dir.path());
    let generation = super::super::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(&generation, CURRENT.to_string()).unwrap();
    Root {
        _dir: dir,
        _env: env,
    }
}

/// A session name; `herdr` writes its Herdr host marker.
fn session(provider: &ProviderKind, tag: &str, herdr: bool) -> String {
    let name = provider.build_tmux_session_name(&format!("row-end-{tag}"));
    if herdr {
        let marker = session_host::session_temp_path(&name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, "herdr").unwrap();
    }
    name
}

/// A path-less turn row the prior process left on `name`.
fn row(provider: &ProviderKind, name: &str) -> inflight::InflightTurnState {
    let mut row = inflight::InflightTurnState::new(
        provider.clone(),
        CHANNEL,
        None,
        1,
        2,
        3,
        "restarted turn".to_string(),
        None,
        Some(name.to_string()),
        None,
        None,
        0,
    );
    row.runtime_kind = Some(match provider {
        ProviderKind::Codex => crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        _ => crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    });
    row.born_generation = PRIOR;
    row.turn_nonce = Some(NONCE.to_string());
    row
}

type Change = dyn Fn(&mut serde_json::Value);

/// The clear removes only the turn the pass read, from a prior process, with no kind, receipt or
/// hot swap; a receipt written after the pass chose the row keeps it.
#[test]
fn the_exact_clear_removes_only_the_turn_the_pass_read() {
    let _root = root();
    let claude = ProviderKind::Claude;
    let base = row(&claude, &session(&claude, "clear", true));
    let path = || {
        inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &claude,
            CHANNEL,
        )
    };
    let saved = || {
        let _ = std::fs::remove_file(path());
        inflight::save_inflight_state(&base).unwrap();
        inflight::load_inflight_state(&claude, CHANNEL).unwrap()
    };
    let rewrite = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path()).unwrap()).unwrap();
        change(&mut json);
        std::fs::write(path(), serde_json::to_vec(&json).unwrap()).unwrap();
    };
    let kept: [(&str, &Change); 6] = [
        ("successor turn", &|row| {
            row["turn_nonce"] = "successor".into()
        }),
        ("later save", &|row| {
            row["save_generation"] = (row["save_generation"].as_u64().unwrap() + 1).into()
        }),
        ("receipt", &|row| {
            row["herdr_before_start_stop"] = serde_json::json!({"protocol": 1})
        }),
        ("admitted kind", &|row| {
            row["tui_terminal_kind"] = serde_json::json!(NativeTerminalKind::Completed)
        }),
        ("hot swap", &|row| {
            row["restart_mode"] = "hot_swap_handoff".into()
        }),
        ("this process", &|row| {
            row["born_generation"] = CURRENT.into()
        }),
    ];
    for (case, change) in kept {
        let read = saved();
        rewrite(change);
        let outcome = read.clear_restarted_pathless_row(&claude, CURRENT, false);
        assert_ne!(outcome, inflight::GuardedClearOutcome::Cleared, "{case}");
        assert!(path().exists(), "{case} keeps the row");
    }
    // A silent clear stands on O owning the output, reread under the lock.
    let _no_o = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let read = saved();
    let silent = read.clear_restarted_pathless_row(&claude, CURRENT, true);
    assert_ne!(
        silent,
        inflight::GuardedClearOutcome::Cleared,
        "O no longer owns"
    );
    assert!(path().exists(), "a silent clear without O keeps the row");
    drop(_no_o);
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        CHANNEL,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let read = saved();
    let silent = read.clear_restarted_pathless_row(&claude, CURRENT, true);
    assert_eq!(
        silent,
        inflight::GuardedClearOutcome::Cleared,
        "O still owns"
    );
    let read = saved();
    rewrite(&|row| row["restart_mode"] = "drain_restart".into());
    let mut drained = read.clone();
    drained.restart_mode = Some(InflightRestartMode::DrainRestart);
    assert_eq!(
        drained.clear_restarted_pathless_row(&claude, CURRENT, false),
        inflight::GuardedClearOutcome::Cleared,
        "a drain-restart mark is not a hand-off"
    );
    assert!(!path().exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn ended_claude_row_accepts_only_a_preboot_device_renumber() {
    use crate::services::tui_prompt_dedupe::binding_events::{
        BindingCause, BindingEvent, BindingEvidence, log_path, set_test_root,
    };
    use chrono::{DateTime, Utc};
    use serde_json::json;
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    set_test_root(Some(root.path()));
    let path = root.path().join("ended.jsonl");
    let logical = "row-end-renumber";
    let session = "ended-session";
    let now = Utc::now();
    let prior = DateTime::<Utc>::UNIX_EPOCH;
    let at = "2000-01-01T00:00:00Z";
    let submitted = DateTime::parse_from_rfc3339(at).unwrap().to_utc();
    let prompt =
        json!({"type": "user", "timestamp": at, "message": {"role": "user", "content": "q"}});
    let result =
        json!({"type": "result", "timestamp": at, "subtype": "success", "result": "answer"});
    let meta = std::fs::File::create(&path).unwrap().metadata().unwrap();
    let (dev, ino) = (meta.dev(), meta.ino());
    let unchanged = (dev, ino);
    let renumbered = (dev ^ 1, ino);
    let cases = [
        ("unchanged file", unchanged, now, Some(session), true),
        ("preboot renumber", renumbered, prior, Some(session), true),
        ("current boot pin", renumbered, now, Some(session), false),
        (
            "different inode",
            (dev ^ 1, ino ^ 1),
            prior,
            Some(session),
            false,
        ),
        (
            "different session",
            renumbered,
            prior,
            Some("foreign"),
            false,
        ),
        ("missing session evidence", renumbered, prior, None, false),
    ];
    for (index, (case, (dev, ino), committed_at, first_session, terminal_expected)) in
        cases.into_iter().enumerate()
    {
        let first = json!({"type": "mode", "sessionId": first_session});
        std::fs::write(&path, format!("{first}\n{prompt}\n{result}\n")).unwrap();
        let channel_id = CHANNEL + index as u64;
        let event = BindingEvent {
            seq: 1,
            channel_id,
            provider: "claude".to_owned(),
            tmux_session: logical.to_owned(),
            execution_nonce: Some(NONCE.to_owned()),
            old: None,
            new: BindingTarget::Source(SourceId {
                session_id: session.to_owned(),
                path: path.clone(),
                dev,
                ino,
            }),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: None,
                received_at: committed_at,
            },
            committed_at,
        };
        let log = log_path(channel_id).unwrap().unwrap();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        writeln!(std::fs::File::create(log).unwrap(), "{}", json!(event)).unwrap();
        let pin = logged_source(channel_id, logical, NONCE).unwrap();
        let read = ended_read(&ProviderKind::Claude, Some(&pin), Some(submitted));
        match (read, terminal_expected) {
            (Outcome::Terminal(terminal), true) => {
                assert_eq!(
                    turn_body(Some(terminal)).as_deref(),
                    Some("answer"),
                    "{case}"
                );
            }
            (Outcome::Unknown, false) => {}
            (read, _) => panic!("{case}: unexpected outcome {read:?}"),
        }
    }
    set_test_root(None);
}

#[tokio::test]
async fn another_inode_is_unknown_even_when_the_path_is_drained() {
    use super::super::o_delivery_progress::{ODeliveryError, o_delivered_through_file};
    use crate::services::tui_o::writer::{
        actor::{Owing, Undelivered},
        host::{OwedView, process_readiness},
    };

    let channel = poise::serenity_prelude::ChannelId::new(CHANNEL + 87);
    let path = std::path::Path::new("/fixture/claude.jsonl");
    let owed = Owing::default();
    process_readiness().track_owed_for_test(
        channel.get(),
        OwedView {
            published: owed.published.subscribe(),
            demand: owed.demand.clone(),
        },
    );
    for (file, expected) in [((1, 2), true), ((1, 3), false)] {
        let (result, ()) = tokio::join!(
            biased;
            o_delivered_through_file(channel, path, file, 100),
            async {
                owed.published.send_replace(Some(Undelivered {
                    asked: owed.demand.asked(),
                    captured: vec![(path.to_path_buf(), (1, 2), 100)],
                    ..Undelivered::default()
                }));
            }
        );
        if expected {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(ODeliveryError::Unknown(_))));
        }
    }
}

#[test]
fn current_completed_claude_is_live_even_without_a_queue_but_codex_is_not() {
    let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let _root = root();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let claude = provider == ProviderKind::Claude;
        let logical = session(&provider, "closed-empty", true);
        let mut target = row(&provider, &logical);
        target.born_generation = CURRENT;
        let actor = crate::services::provider::CancelToken::from_persisted_turn_nonce(
            target.turn_nonce.clone(),
        );
        let mut owner = hosted::test_support::owner("1");
        owner.provider = provider.as_str().to_owned();
        owner.logical_key = logical;
        let registered = actor.prepare_herdr_interrupt(provider.clone(), &owner);
        assert!(Arc::ptr_eq(
            &live::live_target(&provider, &target, CURRENT).unwrap(),
            &registered
        ));
        assert_eq!(live::can_collect(&provider, 0), claude);
        target.tui_terminal_kind = Some(NativeTerminalKind::Completed);
        assert_eq!(
            live::live_target(&provider, &target, CURRENT).is_some(),
            claude
        );
        assert!(live::live_target(&provider, &target, PRIOR).is_none());
        target.tui_terminal_kind = Some(NativeTerminalKind::Aborted);
        assert!(live::live_target(&provider, &target, CURRENT).is_none());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn end_request_transition_cap_alarms_without_releasing_another_owner() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(CHANNEL + 1);
    let held = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
        .unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let capture = tracing::subscriber::set_default(subscriber);
    assert!(
        row_end_transition(&shared, &ProviderKind::Claude, channel, Duration::ZERO)
            .await
            .is_none()
    );
    assert!(
        shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
            .is_err()
    );
    drop(held);
    assert!(
        row_end_transition(
            &shared,
            &ProviderKind::Claude,
            channel,
            Duration::from_secs(1)
        )
        .await
        .is_some()
    );
    drop(capture);
    let evidence = std::fs::read_to_string(log.path()).unwrap();
    assert!(evidence.contains("RetryCapReached"), "{evidence}");
    assert!(evidence.contains("retaining custody"), "{evidence}");
}

#[test]
fn a_known_active_actor_is_not_an_integrity_failure() {
    use super::diagnostics::failure_for_reason;

    assert_eq!(failure_for_reason("actor_mailbox"), None);
    assert_eq!(failure_for_reason("actor_herdr_index"), None);
    assert_eq!(
        failure_for_reason("actor_unresolved"),
        Some(adk_failure_policy::Failure::IntegrityUnproved)
    );
}

#[test]
fn live_provider_exit_does_not_report_server_restart() {
    use super::super::state_extractors::RecoveryPayload;
    let mut ended = row(&ProviderKind::Claude, "live-end");
    ended.born_generation = CURRENT;
    let notice = RecoveryPayload::LiveExecutionEnded
        .marker(&ended, true)
        .unwrap();
    assert!(notice.contains("공급자 프로세스가 종료"));
    assert!(!notice.contains("재시작"));
}

#[test]
fn server_restart_keeps_the_interrupted_response_and_handoff_markers() {
    use super::super::state_extractors::{RecoveryPayload, interrupted_notice};
    use crate::services::tui_o::store::restart_notice::INCOMPLETE_RESPONSE_NOTICE;
    let mut restarted = row(&ProviderKind::Claude, "restarted");
    restarted.full_response = "partial response".into();
    let partial = interrupted_notice(&restarted);
    assert!(partial.starts_with("partial response"));
    assert!(partial.ends_with(INCOMPLETE_RESPONSE_NOTICE));
    assert_eq!(
        RecoveryPayload::Interrupted(&partial)
            .marker(&restarted, true)
            .as_deref(),
        Some(INCOMPLETE_RESPONSE_NOTICE)
    );
    assert!(
        RecoveryPayload::Text(&partial)
            .marker(&restarted, true)
            .is_none()
    );
    restarted.restart_mode = Some(InflightRestartMode::DrainRestart);
    assert_eq!(
        RecoveryPayload::LiveExecutionEnded
            .marker(&restarted, true)
            .as_deref(),
        Some(INCOMPLETE_RESPONSE_NOTICE)
    );
}

#[test]
fn provider_exit_reports_the_pinned_process_and_herdr_event_once() {
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::services::provider::CancelToken;
    let owner = test_support::owner(&CHANNEL.to_string());
    let mut record = test_support::record(&owner, "execution-1", HostedState::Bound);
    let token = CancelToken::new();
    let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        record.execution_nonce = "other".into();
        live::log_exit(&state, &record, "pane_missing");
        record.execution_nonce = "execution-1".into();
        live::log_exit(&state, &record, "root_replaced");
        live::log_exit(&state, &record, "execution_retired");
    });
    let text = std::fs::read_to_string(log.path()).unwrap();
    let mut events = text
        .lines()
        .filter(|line| line.contains("herdr_provider_exit"));
    let event = events.next().unwrap();
    for field in [
        "execution_nonce=execution-1",
        "provider_pid=101",
        "provider_start=1700000001",
        "exit_code=",
        "signal=",
        "unknown",
        "herdr_event=",
        "root_replaced",
        "herdr_pane_snapshot",
    ] {
        assert!(event.contains(field), "{event}");
    }
    assert!(events.next().is_none());
}
