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

            let mut next_rehydrate = tokio::time::Instant::now();
            codex_source_phase(fixture.shared(), &mut next_rehydrate).await;
            assert!(
                dedupe::runtime_binding_for_tmux_session(&fixture.install.session).is_some(),
                "the real source phase must finish rehydration"
            );
            assert_eq!(
                submitted.submissions(),
                1,
                "completed discovery must retry the skipped boot watcher exactly once"
            );
            fixture.assert_activity(Activity::Idle, "closed").await;
            let first = fixture.install.handle();
            for _ in 0..2 {
                next_rehydrate = tokio::time::Instant::now();
                codex_source_phase(fixture.shared(), &mut next_rehydrate).await;
            }
            assert_eq!(
                submitted.submissions(),
                1,
                "later ticks must reuse the watcher"
            );
            assert!(Arc::ptr_eq(&first.cancel, &fixture.install.handle().cancel));
            assert_eq!(submitted.cancel_and_join_all().await.len(), 1);
        });
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .on_thread_start(|| dedupe::binding_events::set_test_root(Some(&install::root())))
        .enable_all()
        .build()
        .unwrap()
}

async fn tick(fixture: &Fixture) {
    let mut next = tokio::time::Instant::now();
    codex_source_phase(fixture.shared(), &mut next).await;
}

async fn cold(channel: u64) -> Fixture {
    let fixture = Fixture::new(channel, true).await;
    std::fs::remove_file(&fixture.install.output).unwrap();
    fixture.cold_memory();
    fixture
}

async fn boot(fixture: &Fixture) {
    crate::services::discord::tmux::restore_tmux_watchers(&fixture.install.http, fixture.shared())
        .await;
}

use crate::services::discord::tmux::restore_retry;
