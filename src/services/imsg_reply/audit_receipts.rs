//! Runtime receipts for confirmed deliveries whose PostgreSQL audit is still pending.

use std::{fs, io, path::PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::imsg_reply::DeliveryAuditEntry;
use crate::services::discord::runtime_store::{self, durable_publish::publish_store_row};

fn digest(value: Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string()))
}

fn directory(pool: &PgPool, store: &str) -> Option<PathBuf> {
    let options = pool.connect_options();
    let database = digest(json!([
        options.get_host(),
        options.get_port(),
        options.get_socket(),
        options
            .get_database()
            .unwrap_or_else(|| options.get_username()),
    ]));
    Some(runtime_store::runtime_root()?.join(store).join(database))
}

pub(super) fn origin_path(
    pool: &PgPool,
    origin: &str,
    source: &str,
    request_hash: &str,
) -> Option<PathBuf> {
    let key = digest(json!([origin, source, request_hash]));
    Some(directory(pool, "turn_delivery_origin_audit")?.join(format!("{key}.json")))
}

pub(super) fn read(path: &std::path::Path) -> Option<Value> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .inspect_err(|error| tracing::error!(%error, "invalid turn delivery audit receipt"))
            .ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::error!(%error, "could not read turn delivery audit receipt");
            None
        }
    }
}

pub(super) fn save(path: Option<&std::path::Path>, value: &Value) {
    match path {
        Some(path) => {
            if let Err(error) = publish_store_row(path, &value.to_string()) {
                tracing::error!(%error, "could not publish turn delivery audit receipt");
            }
        }
        None => tracing::error!("runtime directory unavailable for turn delivery audit receipt"),
    }
}

pub(super) fn remove(path: &std::path::Path) {
    match fs::remove_file(path) {
        Ok(()) => runtime_store::sync_removed(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(%error, "could not remove settled turn delivery audit receipt")
        }
    }
}

pub async fn record_originless(pool: &PgPool, mut entry: DeliveryAuditEntry) {
    let id = Uuid::new_v4();
    entry.detail["audit_id"] = json!(id);
    let mut saved = entry.insert_once(pool, id).await;
    if matches!(
        &saved,
        Err(sqlx::Error::Database(_) | sqlx::Error::PoolTimedOut)
    ) {
        saved = entry.insert_once(pool, id).await;
    }
    if let Err(error) = saved {
        tracing::warn!(%error, "deferring turn delivery audit");
        let path = directory(pool, "turn_delivery_audit").map(|dir| dir.join(format!("{id}.json")));
        save(path.as_deref(), &json!(entry));
    }
}

/// Retry a bounded batch of deferred originless audits before handling another delivery.
pub async fn flush_originless(pool: &PgPool) {
    let Some(dir) = directory(pool, "turn_delivery_audit") else {
        return;
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(%error, "could not list deferred turn delivery audits");
            return;
        }
    };
    let pending = entries.filter_map(|entry| {
        let path = entry.ok()?.path();
        if path.extension()?.to_str()? != "json" {
            return None;
        }
        let id = Uuid::parse_str(path.file_stem()?.to_str()?).ok()?;
        Some((path, id))
    });
    for (path, id) in pending.take(16) {
        let Some(value) = read(&path) else {
            continue;
        };
        let entry = match serde_json::from_value::<DeliveryAuditEntry>(value) {
            Ok(entry) if entry.detail["audit_id"] == json!(id) => entry,
            _ => {
                tracing::error!("invalid deferred turn delivery audit");
                continue;
            }
        };
        match entry.insert_once(pool, id).await {
            Ok(()) => remove(&path),
            Err(error) => tracing::warn!(%error, "deferred turn delivery audit still pending"),
        }
    }
}
