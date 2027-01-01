use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::discord_mock::USER_ID;
use super::stop_command_catch_up_e2e::{queued_ids, recent_snowflake_base};
use super::{RelayE2eHarness, wait_until};
use crate::config::test_env_lock::acquire_shared_test_env_lock;
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue_dispatch::kickoff::install_owner_race_pause;
use crate::services::chat::{self, mailbox_snapshot};

const WAIT: Duration = Duration::from_secs(15);
const Q: &str = "i6016 preserved queued question [cancel-reclaim-q]";
const CLAUDE: ProviderKind = ProviderKind::Claude;

async fn harness_on(
    storage: impl std::future::Future<Output = Option<sqlx::PgPool>>,
) -> RelayE2eHarness {
    let h = RelayE2eHarness::start_inner_with_env_lock(
        CLAUDE,
        true,
        storage,
        true,
        acquire_shared_test_env_lock(),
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

fn run_scenario(scenario: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
        .block_on(scenario);
}

#[test]
fn a_restart_kicks_the_persisted_input_and_a_refused_host_keeps_it() {
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(concat!(
        module_path!(),
        "::a_restart_kicks_the_persisted_input_and_a_refused_host_keeps_it"
    )) {
        return;
    }
    run_scenario(async {
        let mut database = None;
        let storage = Box::pin(async {
            let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = fixture.connect_and_migrate().await;
            database = Some(fixture);
            Some(pool)
        });
        let mut h = harness_on(storage).await;
        let database = database.expect("an isolated PostgreSQL database");
        let pool = h.shared.pg_pool.clone().expect("PG-backed runtime");
        super::registered_bootstrap_e2e::register_channel(&h);
        let mut config = (*crate::config_live_reload::current().unwrap()).clone();
        let hosting = config.providers.entry("claude".into()).or_default();
        hosting.tui_hosting = Some(true);
        crate::config_live_reload::install(config);
        let base = recent_snowflake_base();
        let (active, queued) = (base | 41, base | 42);
        h.hold_turn(active).await;
        h.deliver_user_message(queued, Q).await.unwrap();
        assert_eq!(queued_ids(&h).await, vec![queued]);
        let persisted = h.durable_queue();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].message_id.get(), queued);
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        Arc::get_mut(&mut shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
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
        crate::services::chat::recovery::boot::queued::restore_queued_work(&shared, &CLAUDE).await;
        let mut config = (*crate::config_live_reload::current().unwrap()).clone();
        config
            .providers
            .entry("claude".into())
            .or_default()
            .tui_hosting = Some(false);
        crate::config_live_reload::install(config);
        let (kicked, resume) = install_owner_race_pause(h.channel_id, "owner_wake_before_dispatch");
        crate::services::chat::recovery::boot::queued::complete_active_reconcile(&shared).await;
        chat::spawn_turn_completion_idle_queue_listener(shared.clone(), CLAUDE);
        tokio::time::timeout(WAIT, kicked.notified())
            .await
            .expect("the restored queue reaches the kickoff");
        resume.notify_one();
        let settled = wait_until(WAIT, {
            let channel = h.channel_id;
            move || {
                let shared = shared.clone();
                Box::pin(async move {
                    let snapshot = mailbox_snapshot(&shared, channel).await;
                    snapshot.cancel_token.is_none() && snapshot.queue_depth() == 1
                })
            }
        })
        .await;
        assert!(settled, "queue={:?}", queued_ids(&h).await);
        assert_eq!(queued_ids(&h).await, vec![queued]);
        let kept = h.durable_queue();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].message_id.get(), queued);
        assert_eq!(kept[0].text, Q);
        assert!(
            h.unhandled_requests().is_empty(),
            "{:?}",
            h.unhandled_requests()
        );
        pool.close().await;
        database.drop().await;
    });
}
