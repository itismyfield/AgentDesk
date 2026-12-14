#[test]
fn expired_turn_cannot_take_a_reappeared_or_unverified_host() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedObservation, HostedState, test_support,
    };
    use crate::services::session_host::HostPresence::{Missing, Present, ProbeFailed};
    use crate::services::turn_host::{HerdrRefusal, HerdrTurnPlan, ReturnPlan, TurnHost};
    let plan = |row| {
        TurnHost::Herdr(Box::new(HerdrTurnPlan {
            endpoint: crate::services::herdr_launch::HerdrLaunchEndpoint {
                execution_node: "fixture-node".into(),
                config_key: "fixture".into(),
                socket_addr: "/tmp/fixture-herdr.sock".into(),
                herdr_session: "fixture".into(),
            },
            row,
            bootstrap: false,
        }))
    };
    let record = |state| test_support::record(&test_support::owner("42"), "fixture", state);
    let retired = HostedObservation::known_fixture(record(HostedState::Retired));
    let returning = |state| {
        let record = record(state);
        TurnHost::Return(Box::new(ReturnPlan {
            row: HostedObservation::known_fixture(record.clone()),
            record,
        }))
    };
    let retired_return = returning(HostedState::Retired);
    let unknown = HostedObservation::for_test(10, Some(serde_json::json!({"unknown": true})));
    let read = super::cold_dispatch;
    assert!(read(&TurnHost::Tmux, Some(Missing)));
    assert!(read(&plan(None), Some(Missing)));
    assert!(read(&plan(Some(retired)), Some(Missing)));
    assert!(read(&retired_return, Some(Missing)));
    assert!(!read(&returning(HostedState::Bound), Some(Missing)));
    assert!(!read(&plan(Some(unknown)), Some(Missing)));
    assert!(!read(
        &TurnHost::Refused(HerdrRefusal::OWriterNotReady),
        Some(Missing)
    ));
    for presence in [None, Some(Present), Some(ProbeFailed)] {
        assert!(!read(&TurnHost::Tmux, presence));
        assert!(!read(&plan(None), presence));
        assert!(!read(&retired_return, presence));
    }
}

#[cfg(unix)]
#[test]
fn expired_live_herdr_cannot_close_or_retire_without_terminate_opt_in() {
    use crate::services::termination_audit::host_terminate::CloseAuthority;
    assert!(!CloseAuthority::expiry_switch_permits_for_test(Some(false)));
    assert!(CloseAuthority::expiry_switch_permits_for_test(None));
    assert!(CloseAuthority::expiry_switch_permits_for_test(Some(true)));
}

#[cfg(unix)]
#[tokio::test]
async fn expiry_preparation_clears_old_and_missing_but_preserves_recent_native_sessions() {
    use super::{EXPIRED, ExpiryTarget, expire_before_resume};
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::ChannelId;
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    use crate::services::discord::router::message_handler::unverified_thread_resume::Selected;
    use crate::services::session_host::test_support::InjectedPresenceGuard;
    use crate::services::session_host::{HostPresence, HostSessionRef};

    let homes = crate::config::pin_runtime_host_for_test();
    let cwd = homes.root.path().canonicalize().unwrap();
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .unwrap();
    let now = SystemTime::now();
    for (index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let channel = ChannelId::new(9_299_012_345 + index as u64);
        let logical = format!("fixture-expiry-{index}-{}", uuid::Uuid::new_v4());
        let _missing =
            InjectedPresenceGuard::set(HostSessionRef::tmux(&logical), HostPresence::Missing);
        let transition = shared
            .session_transition_locks
            .acquire(channel)
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let path = match provider {
            ProviderKind::Claude => {
                crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates(
                    &cwd,
                    &id,
                    Some(homes.claude_home.path()),
                )
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
            }
            ProviderKind::Codex => codex_home
                .join("sessions")
                .join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl")),
            _ => unreachable!(),
        };
        if provider == ProviderKind::Codex {
            fs::create_dir_all(codex_home.join("archived_sessions")).unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for age_days in [Some(6), Some(8), None] {
            if let Some(days) = age_days {
                let start = serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": cwd}
                });
                fs::write(&path, format!("{start}\n")).unwrap();
                File::open(&path)
                    .unwrap()
                    .set_modified(now - Duration::from_secs(days * 86_400))
                    .unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            let (mut session, mut memento, mut reason) = (Some(id.clone()), true, "fixture");
            let result = expire_before_resume(
                &shared,
                &provider,
                channel,
                ExpiryTarget {
                    cwd: cwd.to_str().unwrap(),
                    key: None,
                    logical: Some(&logical),
                    transition: &transition,
                    current: None,
                },
                Selected {
                    session_id: &mut session,
                    memento_context_loaded: &mut memento,
                    reason: &mut reason,
                },
            )
            .await;
            if age_days == Some(6) {
                assert_eq!(result, Ok(false), "{provider:?}");
                assert_eq!(
                    (session.as_deref(), memento, reason),
                    (Some(id.as_str()), true, "fixture")
                );
            } else {
                assert_eq!(result, Ok(true), "{provider:?} {age_days:?}");
                assert_eq!((session, memento, reason), (None, false, EXPIRED));
            }
        }
    }
}
