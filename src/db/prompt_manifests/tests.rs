use super::{
    PromptContentVisibility, PromptManifestBuilder, fetch_prompt_manifest, save_prompt_manifest,
};

struct PromptManifestPgDatabase {
    _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
    admin_url: String,
    database_name: String,
    database_url: String,
}

impl PromptManifestPgDatabase {
    async fn create() -> Self {
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for prompt manifest PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
        let lifecycle = crate::db::postgres::lock_test_lifecycle();
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let admin_url = format!("{base}/{admin_db}");
        let database_name = format!(
            "agentdesk_prompt_manifest_{}",
            uuid::Uuid::new_v4().simple()
        );
        let database_url = format!("{base}/{database_name}");
        crate::db::postgres::create_test_database(&admin_url, &database_name, "prompt manifest pg")
            .await
            .expect("create prompt manifest postgres test db");
        Self {
            _lifecycle: lifecycle,
            admin_url,
            database_name,
            database_url,
        }
    }

    async fn migrate(&self) -> sqlx::PgPool {
        crate::db::postgres::connect_test_pool_and_migrate(&self.database_url, "prompt manifest pg")
            .await
            .expect("connect + migrate prompt manifest postgres test db")
    }

    async fn drop(self) {
        crate::db::postgres::drop_test_database(
            &self.admin_url,
            &self.database_name,
            "prompt manifest pg",
        )
        .await
        .expect("drop prompt manifest postgres test db");
    }
}

#[tokio::test]
async fn prompt_manifest_save_fetch_round_trip_pg() {
    let test_db = PromptManifestPgDatabase::create().await;
    let pool = test_db.migrate().await;

    let manifest = PromptManifestBuilder::new("turn-round-trip", "1498750000025000000")
        .profile("project-agentdesk")
        .content_layer(
            "system",
            true,
            Some("prompt_builder"),
            Some("authoritative instructions"),
            PromptContentVisibility::AdkProvided,
            "system prompt content",
        )
        .content_layer(
            "user",
            true,
            Some("discord"),
            Some("latest user message"),
            PromptContentVisibility::UserDerived,
            "user supplied prompt content",
        )
        .build()
        .expect("build manifest");

    let manifest_id = save_prompt_manifest(Some(&pool), &manifest)
        .await
        .expect("save manifest")
        .expect("manifest id");
    let fetched = fetch_prompt_manifest(Some(&pool), "turn-round-trip")
        .await
        .expect("fetch manifest")
        .expect("manifest");

    assert_eq!(fetched.id, Some(manifest_id));
    assert_eq!(fetched.turn_id, "turn-round-trip");
    assert_eq!(fetched.channel_id, "1498750000025000000");
    assert_eq!(fetched.total_input_bytes, manifest.total_input_bytes);
    assert_eq!(fetched.profile.as_deref(), Some("project-agentdesk"));
    assert_eq!(fetched.layer_count, 2);
    assert_eq!(
        fetched.total_input_tokens_est,
        manifest.total_input_tokens_est
    );
    assert_eq!(fetched.layers.len(), 2);
    assert_eq!(
        fetched.layers[0].content_visibility,
        PromptContentVisibility::AdkProvided
    );
    assert!(fetched.layers[0].full_content.is_some());
    assert!(fetched.layers[0].redacted_preview.is_none());
    assert_eq!(
        fetched.layers[1].content_visibility,
        PromptContentVisibility::UserDerived
    );
    assert!(fetched.layers[1].full_content.is_none());
    assert!(fetched.layers[1].redacted_preview.is_some());

    crate::db::postgres::close_test_pool(pool, "prompt manifest pg")
        .await
        .expect("close test pool");
    test_db.drop().await;
}

#[tokio::test]
async fn prompt_manifest_retention_deletes_only_old_bodyless_manifests_pg() {
    let test_db = PromptManifestPgDatabase::create().await;
    let pool = test_db.migrate().await;
    sqlx::query(
        "WITH seeded AS (
             INSERT INTO prompt_manifests (turn_id, channel_id, created_at)
             SELECT name, '42', NOW() - days * INTERVAL '1 day'
             FROM (VALUES ('expired', 120), ('trimmed', 120), ('body', 95), ('young', 89)) AS t(name, days)
             RETURNING id, turn_id
         )
         INSERT INTO prompt_manifest_layers
             (manifest_id, layer_name, enabled, content_sha256, content_visibility, full_content, original_bytes)
         SELECT id, layer, TRUE, 'hash', 'adk_provided',
                CASE WHEN layer = 'system' THEN
                    CASE turn_id WHEN 'body' THEN '' WHEN 'trimmed' THEN 'old' END
                END, 3
         FROM seeded CROSS JOIN (VALUES ('system'), ('guide')) AS layers(layer)",
    )
    .execute(&pool)
    .await
    .expect("seed manifests and layers");
    let cfg = crate::config::PromptManifestRetentionConfig {
        full_content_days: 100,
        ..Default::default()
    };
    for dry_run in [true, false] {
        let report =
            super::apply_retention_policy(&pool, cfg.enabled, cfg.full_content_days, dry_run)
                .await
                .expect("apply retention");
        assert_eq!(report.trimmed_full_content, 1);
        assert_eq!(report.deleted_manifests, 1);
    }
    let (survivors, with_body, layer_count): (Vec<String>, Vec<String>, i64) = sqlx::query_as(
        "SELECT ARRAY(SELECT turn_id FROM prompt_manifests ORDER BY turn_id),
                ARRAY(SELECT m.turn_id FROM prompt_manifest_layers l
                      JOIN prompt_manifests m ON m.id = l.manifest_id WHERE l.full_content IS NOT NULL),
                (SELECT COUNT(*) FROM prompt_manifest_layers)",
    )
    .fetch_one(&pool)
    .await
    .expect("read remaining manifests and layers");
    assert_eq!(survivors, ["body", "trimmed", "young"]);
    assert_eq!(with_body, ["body"]);
    assert_eq!(layer_count, 6);

    crate::db::postgres::close_test_pool(pool, "prompt manifest pg")
        .await
        .expect("close test pool");
    test_db.drop().await;
}
