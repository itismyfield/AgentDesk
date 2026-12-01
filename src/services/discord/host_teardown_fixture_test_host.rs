use std::sync::Arc;

use sqlx::PgPool;

use super::SharedData;
use super::health::HealthRegistry;
use crate::services::provider::ProviderKind;

crate::router_upper_measure_visibility! { [
/// A claude runtime on `pool`.
], pub(crate), async fn shared_on(pool: &PgPool) -> Arc<SharedData> {
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared
}
}

crate::router_upper_measure_visibility! { [
/// [`shared_on`], registered for the registry-keyed callers.
], pub(crate), async fn runtime(pool: &PgPool) -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let shared = shared_on(pool).await;
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    (shared, registry)
}
}

crate::router_upper_measure_visibility! { [
/// A claude runtime on `pool` whose registry also holds a second claude bot hashed `other`.
#[cfg(unix)]
], pub(crate), async fn with_second_bot(
    pool: &PgPool,
    other: &str,
) -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let mut shared = shared_on(pool).await;
    let registry = Arc::new(HealthRegistry::new());
    let own = Arc::get_mut(&mut shared).expect("an unshared runtime");
    own.health_registry = (&registry).into();
    let mut second = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut second)
        .expect("an unshared runtime")
        .token_hash = other.to_string();
    registry
        .register("claude".to_string(), shared.clone())
        .await;
    registry.register("claude".to_string(), second).await;
    (shared, registry)
}
}
