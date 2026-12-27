use crate::services::discord::commands::stop::run_slash_stop;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
use crate::services::discord::turn_stop::codex_stop_delivery_test_support::{Case, Switch};
use crate::services::discord::turn_stop::stop_host::tests::Fixture;
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe as dedupe;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, atomic::Ordering};
fn with_pool(check: impl FnOnce(&sqlx::PgPool, &Path, &tokio::runtime::Runtime)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    check(&pool, root.path(), &runtime);
    assert!(fx.take_calls().is_empty(), "no tmux call on a Hosted stop");
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

#[test]
fn a_cancelled_turn_is_released_only_once_its_core_session_ended() {
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    with_pool(|pool, root, runtime| {
        for (n, kind) in [(955, HostKind::HerdrCore), (956, HostKind::Rex)] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Codex, n));
            let (core, mut record) = (FakeCore::start(kind), case.record.clone());
            let _hosts = runtime.block_on(core.take_over_stored(pool, &mut record, &[]));
            let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
            case.token.cancelled.store(true, Ordering::Release);
            crate::services::discord::increment_global_active(shared, "cancelled core fixture");
            for live in [true, false] {
                core.world().sessions[0].live = live;
                let released = runtime.block_on(async {
                    let reply = run_slash_stop(shared, provider, channel).await;
                    reply.finish(shared, provider, channel).await;
                    shared
                        .mailbox(channel)
                        .snapshot()
                        .await
                        .cancel_token
                        .is_none()
                });
                assert_eq!(released, !live, "{kind:?}");
            }
        }
    });
}

#[test]
fn a_finished_hosted_turn_answers_a_stop_once_a_passing_transition_ends() {
    use crate::services::session_host::session_fixture_tests::NODE;
    use crate::services::tui_o::turn_mode::TestConfirmation;

    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 860));
        let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
        case.append_claude_row(json!({
            "type":"system","subtype":"turn_duration","timestamp":chrono::Utc::now(),"sessionId":"parent"
        }));
        case.screen(false);
        let finish = crate::services::discord::mailbox_finish_turn;
        let finished = runtime.block_on(finish(shared, provider, channel));
        assert!(finished.removed_token.is_some());
        let _turns = TestConfirmation::new(channel.get());
        let hosts = crate::config::session_hosts::force_for_test;
        let _hosts = hosts(Some(NODE), &[(channel.get(), NODE)]);
        let _registry = case.rig.register();

        let reply = runtime.block_on(async {
            let transition = shared.session_transition_locks.acquire(channel);
            let transition = transition.await.unwrap();
            let ended = async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(transition);
            };
            tokio::join!(run_slash_stop(shared, provider, channel), ended).0
        });

        assert_eq!(reply.text(), "중지할 활성 턴이 없어요.");
        assert_eq!(case.escapes(), 0);
    });
}

#[test]
fn n2a_foreign_provider_binding_cannot_send_a_hosted_stop_key_pg() {
    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 7_193_201));
        let _registry = case.rig.register();
        let stop = runtime.block_on(crate::services::discord::turn_stop::begin_user_stop(
            &case.shared,
            &ProviderKind::Codex,
            case.channel,
            "!stop",
        ));
        assert!(!matches!(
            stop,
            crate::services::discord::turn_stop::CommandStop::Stop(_)
        ));
        assert_eq!(case.escapes(), 0);
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        let holder = runtime.block_on(crate::services::discord::mailbox_snapshot(
            &case.shared,
            case.channel,
        ));
        assert!(
            holder
                .cancel_token
                .is_some_and(|token| Arc::ptr_eq(&token, &case.token))
        );
    });
}
