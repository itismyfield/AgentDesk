pub mod host_terminate;

use std::sync::{Mutex, OnceLock};

#[derive(Clone, Default)]
struct AuditRuntime {
    pg_pool: Option<sqlx::PgPool>,
}

static AUDIT_RUNTIME: OnceLock<Mutex<AuditRuntime>> = OnceLock::new();

fn audit_runtime_slot() -> &'static Mutex<AuditRuntime> {
    AUDIT_RUNTIME.get_or_init(|| Mutex::new(AuditRuntime::default()))
}

/// Initialize audit persistence. Call during startup and after PG is available.
pub fn init_audit_db(pg_pool: Option<sqlx::PgPool>) {
    let Ok(mut runtime) = audit_runtime_slot().lock() else {
        return;
    };
    if let Some(pool) = pg_pool {
        runtime.pg_pool = Some(pool);
    }
}
