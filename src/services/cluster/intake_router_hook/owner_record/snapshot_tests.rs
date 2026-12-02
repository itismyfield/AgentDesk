use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
#[cfg(test)]
use crate::services::cluster::intake_router_hook::owner_record::{self, custody};

pub struct Fixture {
    pub db: TestPostgresDb,
    pub pool: sqlx::PgPool,
    pub channel: String,
}
impl Fixture {
    pub async fn new(channel: &str) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_id,default_execution_node_id) VALUES('custody-agent','fixture','claude',$1,'mac-a')")
            .bind(channel).execute(&pool).await.unwrap();
        let now: i64 = sqlx::query_scalar("SELECT (EXTRACT(EPOCH FROM NOW())*1000)::BIGINT")
            .fetch_one(&pool)
            .await
            .unwrap();
        for instance in ["mac-a", "mac-b"] {
            let providers = json!({"claude":{"cli_usable":true,"version":"1","failure":null,"credential_profiles":{"default":true},"authentication_verified":false,"quota_verified":false},
                "codex":{"cli_usable":true,"version":"1","failure":null,"credential_profiles":{"default":true},"authentication_verified":false,"quota_verified":false}});
            let caps = json!({"intake_worker":{"enabled":true,"providers":["claude","codex"],"features":["execution_requirements_v1","preserve_on_cancel_v1"]},
                "intake_poller":{"claude":now,"codex":now},"routing_owner":{"control":["claude","codex"],"rest":["claude","codex"]},"execution_capacity":{"accepting":false,"occupied":999,"capacity":0},
                "execution_readiness":{"schema":1,"boot_id":"fixture","observed_at_ms":now,"expires_at_ms":now+120000,"os":"macos","arch":"aarch64","runtime_profile":"worker","release":{},
                "providers":providers,"tools":{"git":true,"tmux":true},"repositories":{"owner/repo":true},"backends":["tmux","process"],"disk_free_bytes":null}});
            sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES($1,'online',NOW(),$2)").bind(instance).bind(caps).execute(&pool).await.unwrap();
        }
        Self {
            db,
            pool,
            channel: channel.into(),
        }
    }
    pub fn context(&self) -> Context {
        Context {
            policy_channel: self.channel.clone(),
            pair: ["mac-a".into(), "mac-b".into()],
            gateway: Some("mac-a".into()),
            auth_profile: "default".into(),
            lease_seconds: 15,
        }
    }
    pub async fn observe(&self, id: &OwnerIdentity, context: &Context) -> Shared {
        let mut tx = self.pool.begin().await.unwrap();
        let observed = read_on_tx(&mut tx, id, context).await.unwrap();
        tx.commit().await.unwrap();
        observed
    }
    pub async fn home(&self, id: &OwnerIdentity, value: Option<&str>) {
        let previous = crate::db::channel_home_preferences::read(&self.pool, id)
            .await
            .unwrap();
        let mut tx = self.pool.begin().await.unwrap();
        crate::db::channel_home_preferences::write_on_tx(
            &mut tx,
            id,
            previous.map_or(0, |r| r.revision),
            uuid::Uuid::new_v4(),
            value,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    /// A stored bundle for one source message; routing must carry this exact reference.
    pub async fn bundle_ref(
        &self,
        channel: &str,
        message: &str,
    ) -> crate::services::cluster::attachment_transfer::uploads::BundleRef {
        use crate::services::cluster::attachment_transfer::{self as attachments, store};
        let identity = attachments::AttachmentMessageIdentity {
            provider: "claude".into(),
            channel_id: channel.into(),
            user_msg_id: message.into(),
        };
        let bytes = format!("bundle for {message}").into_bytes();
        let bundle = attachments::validate_attachment_bundle_v1(
            attachments::AttachmentBundleV1 {
                version: attachments::ATTACHMENT_BUNDLE_V1,
                identity: identity.clone(),
                source_attachment_count: 1,
                entries: vec![attachments::AttachmentEntryV1 {
                    filename: "routed.txt".into(),
                    sha256: attachments::attachment_sha256_hex(&bytes),
                    bytes,
                }],
            },
            &identity,
        )
        .unwrap();
        store::put(&self.pool, &bundle).await.unwrap()
    }
    pub async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}
