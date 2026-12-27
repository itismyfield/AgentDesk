use crate::services::discord::adk_session;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::{Activity, reading_now};
use crate::services::provider::ProviderKind;

pub(super) struct LegacyFixture {
    pub(super) rig: Rig,
    pub(super) exact_key: String,
    pub(super) canonical_key: String,
}

impl LegacyFixture {
    pub(super) async fn connect_and_migrate(id: u64) -> Self {
        let rig = Rig::new_on(make, id, false, false).await;
        let provider = ProviderKind::Claude;
        let exact_name = provider.build_tmux_session_name(&format!("s1e-{id}"));
        let canonical_name = provider.build_tmux_session_name(&format!("before-clear-{id}"));
        let key = |name: &str| {
            adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, name)
        };
        let (exact_key, canonical_key) = (key(&exact_name), key(&canonical_name));
        let pool = rig.shared.pg_pool.as_ref().unwrap();
        crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
            pool,
            &canonical_key,
            id,
            &rig.shared.token_hash,
            None,
        )
        .await;
        crate::services::discord::host_key_derivation::test_support::seed_row(
            pool,
            provider.as_str(),
            None,
            &exact_key,
            id,
            None,
        )
        .await;
        Self {
            rig,
            exact_key,
            canonical_key,
        }
    }

    fn pool(&self) -> &sqlx::PgPool {
        self.rig.shared.pg_pool.as_ref().unwrap()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn divergent_legacy_rows_never_prove_current_hosted_absence_pg() {
    let fixture = LegacyFixture::connect_and_migrate(69_186_101).await;
    let id = fixture.rig.channel;
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id.get());
    let provider = ProviderKind::Claude;
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s")
            .fetch_one(fixture.pool())
            .await
            .unwrap();
    assert_eq!(
        reading_now(&fixture.rig.shared, &provider, id)
            .await
            .observed
            .activity,
        Activity::Unknown
    );
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s")
            .fetch_one(fixture.pool())
            .await
            .unwrap();
    assert_eq!(before, after);
    for key in [&fixture.exact_key, &fixture.canonical_key] {
        sqlx::query("UPDATE sessions SET status = 'turn_active' WHERE session_key = $1")
            .bind(key)
            .execute(fixture.pool())
            .await
            .unwrap();
        assert_eq!(
            reading_now(&fixture.rig.shared, &provider, id)
                .await
                .observed
                .activity,
            Activity::Unknown,
        );
        sqlx::query("UPDATE sessions SET status = 'idle' WHERE session_key = $1")
            .bind(key)
            .execute(fixture.pool())
            .await
            .unwrap();
    }
}
