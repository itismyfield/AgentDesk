//! Shared application state (`AppState`) passed to all HTTP route handlers.
//!
//! Lives at the crate root — below both `server` and `services` in the
//! dependency graph — so service-layer handler helpers that operate on the
//! shared state can reference `crate::app_state::AppState` without reaching up
//! into `crate::server` (#3037 service→server backflow removal). The struct is
//! generic over its runtime registry; `crate::server::routes::AppState` names it
//! with the registry the server carries.

use std::sync::Arc;

use axum::http::StatusCode;

use crate::engine::PolicyEngine;
use crate::error::{AppError, AppResult, ErrorCode};

/// Shared application state passed to all route handlers; `R` is the runtime health registry.
pub struct AppState<R> {
    pub pg_pool: Option<sqlx::PgPool>,
    pub engine: PolicyEngine,
    pub config: Arc<crate::config::Config>,
    pub broadcast_tx: crate::eventbus::BroadcastTx,
    pub batch_buffer: crate::eventbus::BatchBuffer,
    pub health_registry: Option<Arc<R>>,
    pub cluster_instance_id: Option<String>,
}

impl<R> Clone for AppState<R> {
    fn clone(&self) -> Self {
        Self {
            pg_pool: self.pg_pool.clone(),
            engine: self.engine.clone(),
            config: self.config.clone(),
            broadcast_tx: self.broadcast_tx.clone(),
            batch_buffer: self.batch_buffer.clone(),
            health_registry: self.health_registry.clone(),
            cluster_instance_id: self.cluster_instance_id.clone(),
        }
    }
}

impl<R> AppState<R> {
    pub fn pg_pool_ref(&self) -> Option<&sqlx::PgPool> {
        self.pg_pool.as_ref()
    }

    pub(crate) fn require_pg_pool(&self) -> AppResult<&sqlx::PgPool> {
        self.pg_pool_ref().ok_or_else(|| {
            AppError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::Database,
                "canonical PostgreSQL pool unavailable",
            )
        })
    }

    pub fn dispatch_service(&self) -> crate::services::dispatches::DispatchService {
        crate::services::dispatches::DispatchService::new(self.engine.clone())
    }

    pub fn auto_queue_service(&self) -> crate::services::auto_queue::AutoQueueService {
        crate::services::auto_queue::AutoQueueService::new(self.engine.clone())
    }

    pub fn queue_service(&self) -> crate::services::queue::QueueService {
        crate::services::queue::QueueService::new(self.pg_pool.clone())
    }

    pub fn settings_service(&self) -> crate::services::settings::SettingsService {
        crate::services::settings::SettingsService::new(self.pg_pool.clone(), self.config.clone())
    }
}

impl<R> From<&AppState<R>> for crate::services::session_forwarding::ForwardCallerContext {
    fn from(state: &AppState<R>) -> Self {
        Self {
            pg_pool: state.pg_pool.clone(),
            config: state.config.clone(),
            cluster_instance_id: state.cluster_instance_id.clone(),
        }
    }
}
