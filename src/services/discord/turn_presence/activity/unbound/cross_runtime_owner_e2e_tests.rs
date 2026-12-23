use crate::services::discord::health::HealthRegistry;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_presence::activity::{Activity, observed, reading_now};
use crate::services::discord::{SharedData, adk_session};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::turn_mode::TestConfirmation;
use adk_discord::services::discord::turn_presence::activity::unbound::live::{
    fixture_tests::Rig, marker_path,
};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct Fixture {
    rig: Rig,
    registry: Arc<HealthRegistry>,
    runtimes: [Arc<SharedData>; 2],
    _turn: TestConfirmation,
}

impl Fixture {
    async fn connect_and_migrate_fixture(id: u64) -> Self {
        let mut rig = Rig::new_on(make, id, true, false).await;
        let registry = Arc::new(HealthRegistry::new());
        Arc::get_mut(&mut rig.shared).unwrap().health_registry = (&registry).into();
        registry.register("claude".into(), rig.shared.clone()).await;
        let runtimes = ["cross-owner-first", "cross-owner-second"].map(|token| {
            let mut shared = make(rig.shared.pg_pool.clone());
            let owner = Arc::get_mut(&mut shared).unwrap();
            owner.provider = ProviderKind::Codex;
            owner.token_hash = token.into();
            owner.health_registry = (&registry).into();
            shared
        });
        for owner in &runtimes {
            registry.register("codex".into(), owner.clone()).await;
        }
        sqlx::query(
            "INSERT INTO routines (id, script_ref, name) VALUES ('cross-owner', 'r.js', 'owner')",
        )
        .execute(rig.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
        Self {
            rig,
            registry,
            runtimes,
            _turn: TestConfirmation::new(id),
        }
    }

    async fn claim(&self, owner: usize, channel: ChannelId) {
        let key = adk_session::build_namespaced_session_key(
            &self.runtimes[owner].token_hash,
            &ProviderKind::Codex,
            &self.rig.name(),
        );
        sqlx::query("INSERT INTO routine_runs (id, routine_id, status, owned_tmux_session, turn_id, result_json, finished_at) VALUES ($1, 'cross-owner', 'succeeded', $2, 'turn', $3, NOW())")
            .bind(format!("owner-{owner}"))
            .bind(key)
            .bind(serde_json::json!({"channel_id": channel.to_string()}))
            .execute(self.rig.shared.pg_pool.as_ref().unwrap()).await.unwrap();
    }

    async fn release(&self, owner: usize) {
        assert_eq!(
            sqlx::query("DELETE FROM routine_runs WHERE id = $1")
                .bind(format!("owner-{owner}"))
                .execute(self.rig.shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    }

    async fn register_another_runtime(&self, owner: usize) {
        let mut replacement = make(self.rig.shared.pg_pool.clone());
        let runtime = Arc::get_mut(&mut replacement).unwrap();
        runtime.provider = ProviderKind::Codex;
        runtime.token_hash = self.runtimes[owner].token_hash.clone();
        runtime.health_registry = (&self.registry).into();
        self.registry.register("codex".into(), replacement).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a2_codex_second_registered_runtime_self_receipt_blocks_idle_pg() {
    let fixture = Fixture::connect_and_migrate_fixture(69_184_101).await;
    let rig = &fixture.rig;
    let idle = || reading_now(&rig.shared, &ProviderKind::Claude, rig.channel);
    assert_eq!(
        idle().await.observed,
        observed(Activity::Idle, "no_session")
    );
    fixture.claim(1, rig.channel).await;
    let blocked = idle().await;
    assert_eq!(
        blocked.observed,
        observed(Activity::Unknown, "session_identity_unresolved")
    );
    fixture.release(1).await;
    assert_eq!(
        idle().await.observed,
        observed(Activity::Idle, "no_session")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a2_actual_reading_rejects_receipt_change_and_new_runtime_pg() {
    let fixture = Fixture::connect_and_migrate_fixture(69_184_102).await;
    let rig = &fixture.rig;
    let read = || reading_now(&rig.shared, &ProviderKind::Claude, rig.channel);
    let reading = read().await;
    assert_eq!(reading.observed, observed(Activity::Idle, "no_session"));
    assert!(reading.publish_if_current(|| ()).await.is_some());
    fixture.claim(1, rig.channel).await;
    let calls = AtomicUsize::new(0);
    assert!(
        reading
            .publish_if_current(|| calls.fetch_add(1, Ordering::SeqCst))
            .await
            .is_none()
    );
    fixture.release(1).await;
    let reading = read().await;
    assert_eq!(reading.observed, observed(Activity::Idle, "no_session"));
    fixture.register_another_runtime(1).await;
    assert!(
        reading
            .publish_if_current(|| calls.fetch_add(1, Ordering::SeqCst))
            .await
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a2_final_publication_rejects_unrelated_runtime_membership_change_pg() {
    use crate::services::discord::queue_dispatch::kickoff::install_owner_race_pause;

    let fixture = Fixture::connect_and_migrate_fixture(69_184_103).await;
    let rig = &fixture.rig;
    let reading = reading_now(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    assert_eq!(reading.observed, observed(Activity::Idle, "no_session"));
    let (entered, resume) =
        install_owner_race_pause(rig.channel, "activity_before_final_publication");
    let task = tokio::spawn(async move { reading.publish_if_current(|| true).await });
    tokio::time::timeout(Duration::from_secs(18), entered.notified())
        .await
        .unwrap();
    fixture.register_another_runtime(1).await;
    resume.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(18), task)
            .await
            .unwrap()
            .unwrap(),
        None
    );
}

#[path = "midread_owner_tests.rs"]
mod midread_owner_tests;

#[path = "live_owner_nonce_tests.rs"]
mod nonce_tests;
