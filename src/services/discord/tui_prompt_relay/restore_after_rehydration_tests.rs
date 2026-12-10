use super::*;
use crate::services::discord::router::message_handler::codex_resume_companion_queue_tests::Fixture;
use crate::services::discord::task_supervisor::watcher_spawn_observation::Scope;
use crate::services::discord::tmux::watcher_install_fixture as install;
use crate::services::discord::turn_presence::activity::Activity;
use crate::services::tui_prompt_dedupe as dedupe;

#[test]
fn delayed_codex_rehydration_restores_one_idle_watcher_pg() {
    if !install::isolated(
        module_path!(),
        "delayed_codex_rehydration_restores_one_idle_watcher_pg",
    ) {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .on_thread_start(|| dedupe::binding_events::set_test_root(Some(&install::root())))
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new(7_359_001, true).await;
            std::fs::remove_file(&fixture.install.output).unwrap();
            fixture.cold_memory();
            let submitted = Scope::new(fixture.shared());

            crate::services::discord::tmux::restore_tmux_watchers(
                &fixture.install.http,
                fixture.shared(),
            )
            .await;
            assert_eq!(submitted.submissions(), 0, "boot precedes discovery");
            fixture
                .assert_activity(Activity::Unknown, "watcher_unbound")
                .await;

            for _ in 0..3 {
                let mut next_rehydrate = tokio::time::Instant::now();
                codex_source_phase(fixture.shared(), &mut next_rehydrate).await;
                assert!(
                    dedupe::runtime_binding_for_tmux_session(&fixture.install.session).is_some(),
                    "the real source phase must keep the transcript binding"
                );
            }
            fixture.admit_once().await;
            assert_eq!(
                submitted.submissions(),
                0,
                "rehydration must not re-register the legacy watcher (#7651 D11)"
            );
        });
}
