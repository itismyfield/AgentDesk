use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support::KickoffCompletion;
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

            let wake = KickoffCompletion::install(fixture.channel());
            let mut next_rehydrate = tokio::time::Instant::now();
            codex_source_phase(fixture.shared(), &mut next_rehydrate).await;
            assert!(
                dedupe::runtime_binding_for_tmux_session(&fixture.install.session).is_some(),
                "the real source phase must finish rehydration"
            );
            assert_eq!(
                submitted.submissions(),
                0,
                "#7651 D11: a late exact source must not re-attach a legacy watcher"
            );
            assert!(
                fixture
                    .shared()
                    .tmux_watchers
                    .channel_binding(&fixture.channel())
                    .is_none()
            );
            fixture.assert_settled();
            assert_eq!(
                wake.started_requests(),
                1,
                "the exact source wakes the queue"
            );
            fixture.admit_once().await;
            for _ in 0..2 {
                next_rehydrate = tokio::time::Instant::now();
                codex_source_phase(fixture.shared(), &mut next_rehydrate).await;
                assert!(
                    dedupe::runtime_binding_for_tmux_session(&fixture.install.session).is_some(),
                    "later ticks must keep the transcript binding"
                );
            }
            assert_eq!(
                wake.started_requests(),
                1,
                "the same source only wakes once"
            );
            assert_eq!(
                submitted.submissions(),
                0,
                "later ticks must not attach a watcher either"
            );
            assert!(submitted.cancel_and_join_all().await.is_empty());
        });
}
