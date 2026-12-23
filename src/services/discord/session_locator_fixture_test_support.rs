use super::{ChannelId, SharedData, adk_session};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::provider::ProviderKind;
use sqlx::PgPool;
use std::sync::Arc;

pub(crate) struct PromotionRig {
    pub(crate) pool: PgPool,
    pub(crate) shared: Arc<SharedData>,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) old: String,
    pub(crate) channel: ChannelId,
    pub(crate) id: i64,
    pub(crate) root: tempfile::TempDir,
    db: TestPostgresDb,
}

impl PromotionRig {
    pub(crate) async fn new(channel: u64) -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let provider = ProviderKind::Claude;
        let name = format!("스마트홈-cc-{channel}");
        let key = adk_session::build_namespaced_session_key(&shared.token_hash, &provider, &name);
        let old = adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &provider,
            &format!("s2-old-{channel}"),
        );
        let id = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id, active_turn_nonce, status)
             VALUES ($1, 'claude', 'discord_channel', $2, $3, 'current-test-incarnation', 'idle') RETURNING id",
        )
        .bind(&key)
        .bind(&shared.token_hash)
        .bind(channel.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)")
            .bind(&old)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        Self {
            pool,
            shared,
            key,
            name,
            old,
            channel: ChannelId::new(channel),
            id,
            root,
            db,
        }
    }

    pub(crate) async fn snapshot(&self) -> serde_json::Value {
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id=$1")
            .bind(self.id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub(crate) async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}
