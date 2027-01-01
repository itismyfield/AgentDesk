use std::sync::Arc;

use sqlx::PgPool;

use super::SharedData;
use super::status::HealthRegistry;
use crate::domain::provider::ProviderKind;

pub async fn shared_on(pool: &PgPool) -> Arc<SharedData> {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared
}

pub async fn runtime(pool: &PgPool) -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let shared = shared_on(pool).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    (shared, registry)
}

#[cfg(unix)]
pub async fn with_second_bot(pool: &PgPool, other: &str) -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let mut shared = shared_on(pool).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let own = Arc::get_mut(&mut shared).expect("an unshared runtime");
    own.health_registry = std::sync::Arc::downgrade(&registry);
    let mut second = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    Arc::get_mut(&mut second)
        .expect("an unshared runtime")
        .token_hash = other.to_string();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    registry.register("claude".to_string(), second).await;
    (shared, registry)
}
