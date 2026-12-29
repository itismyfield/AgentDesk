use std::sync::Arc;

use crate::services::chat::local_api;

pub(crate) async fn serve_api(pool: &sqlx::PgPool) {
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let tx = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(tx.clone());
    let api = crate::server::routes::api_router_with_pg(
        crate::config::Config::default(),
        tx,
        buffer,
        Some(registry),
        Some(pool.clone()),
    );
    let app = axum::Router::new().nest("/api", api);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    local_api::init(addr.port(), Some(pool.clone()));
}
