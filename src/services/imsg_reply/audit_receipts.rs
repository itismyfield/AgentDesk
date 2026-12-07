//! Runtime receipts for actions whose PostgreSQL audit is still pending.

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
            .inspect_err(|error| tracing::error!(%error, "invalid audit receipt"))
            .ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::error!(%error, "could not read audit receipt");
            None
        }
    }
}

pub(super) fn save(path: Option<&std::path::Path>, value: &Value) {
    match path {
        Some(path) => {
            if let Err(error) = publish_store_row(path, &value.to_string()) {
                tracing::error!(%error, "could not publish audit receipt");
            }
        }
        None => tracing::error!("runtime directory unavailable for audit receipt"),
    }
}

pub(super) fn remove(path: &std::path::Path) {
    match crate::runtime_layout::remove_file_if_present(path) {
        Ok(true) => runtime_store::sync_removed(path),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "could not remove settled audit receipt")
        }
    }
}

pub trait DeferredAudit: serde::Serialize + serde::de::DeserializeOwned + Send + Sync {
    fn insert_once(
        &self,
        pool: &PgPool,
        id: Uuid,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
}

pub async fn record_deferred(
    pool: &PgPool,
    store: &str,
    id: Uuid,
    entry: &impl DeferredAudit,
) -> bool {
    let mut saved = entry.insert_once(pool, id).await;
    if matches!(
        &saved,
        Err(sqlx::Error::Database(_) | sqlx::Error::PoolTimedOut)
    ) {
        saved = entry.insert_once(pool, id).await;
    }
    if let Err(error) = saved {
        tracing::warn!(%error, store, "deferring audit");
        let path = directory(pool, store).map(|dir| dir.join(format!("{id}.json")));
        save(path.as_deref(), &json!(entry));
        return false;
    }
    true
}

pub async fn flush_deferred<T: DeferredAudit>(pool: &PgPool, store: &str) {
    let Some(dir) = directory(pool, store) else {
        return;
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(%error, store, "could not list deferred audits");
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
        let matching_id = value["detail"]["audit_id"] == json!(id);
        let entry = match serde_json::from_value::<T>(value) {
            Ok(entry) if matching_id => entry,
            _ => {
                tracing::error!(store, "invalid deferred audit");
                continue;
            }
        };
        match entry.insert_once(pool, id).await {
            Ok(()) => remove(&path),
            Err(error) => tracing::warn!(%error, store, "deferred audit still pending"),
        }
    }
}

const DELIVERY_STORE: &str = "turn_delivery_audit";

impl DeferredAudit for DeliveryAuditEntry {
    async fn insert_once(&self, pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
        DeliveryAuditEntry::insert_once(self, pool, id).await
    }
}

pub async fn record_originless(pool: &PgPool, mut entry: DeliveryAuditEntry) {
    let id = Uuid::new_v4();
    entry.detail["audit_id"] = json!(id);
    record_deferred(pool, DELIVERY_STORE, id, &entry).await;
}

pub async fn flush_originless(pool: &PgPool) {
    flush_deferred::<DeliveryAuditEntry>(pool, DELIVERY_STORE).await;
}
