use super::*;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

// A turn that starts before the settle pass retires an in-pane /clear rotation, for example when
// the frozen turn's finish released the queue first, resumes the session the pane runs now.
#[cfg(unix)]
#[test]
fn preparation_follows_a_pane_rotation_its_settle_pass_has_not_retired() {
    use crate::services::tui_prompt_dedupe as dedupe;
    let _serial = dedupe::lock_claude_session_rotations_for_tests();
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (old, new) = ("af3ece1a-pending", "fd530b40-pending");
    let (channel, tmux) = (ChannelId::new(727395), "claude-rotation-pending");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, tmux).await;
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .session_id = Some(old.into());
        dedupe::record_claude_session_rotation(dedupe::ClaudeSessionRotation {
            tmux_session_name: tmux.to_string(),
            old_session_id: Some(old.to_string()),
            old_output_path: "/nonexistent/old.jsonl".to_string(),
            old_last_offset: 0,
            new_session_id: new.to_string(),
            new_output_path: "/nonexistent/new.jsonl".to_string(),
            observed_drain_frontier: 0,
            polls_without_drain_progress: 0,
            selector_followed: false,
            left_session_ids: Vec::new(),
        });
        let (mut session, mut memento, mut reason) = (Some(old.to_string()), true, "before");
        let state = Restore {
            session_id: &mut session,
            memento_context_loaded: &mut memento,
            reason: &mut reason,
            force_fresh: false,
            cleared: false,
            session_key: None,
            tmux: Some(tmux),
        };
        restore(&shared, &ProviderKind::Claude, channel, state).await;
        assert_eq!(
            (session.as_deref(), reason),
            (Some(new), "claude_session_rotation_followed")
        );
        let cached = shared.core.lock().await.sessions[&channel]
            .session_id
            .clone();
        assert_eq!(cached.as_deref(), Some(new));
        assert!(dedupe::claude_session_rotation_for_tmux(tmux).is_some());
    });
}

#[cfg(unix)]
#[tokio::test]
async fn expiry_preparation_clears_old_and_missing_but_preserves_recent_native_sessions() {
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
