use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use tokio::time::Instant;

use super::super::prepare_start;
use super::{DEFERRED, PREFIX, Rotation, patch};
use crate::domain::human_input::ExternalHold;
use crate::services::discord::health::HealthRegistry;

const RECHECK: Duration = Duration::from_secs(2);
const UNKNOWN_WAIT: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u8 = 3;

enum Step {
    Done,
    Waits,
    Failed { error: String, attempts: u8 },
}

impl Rotation {
    async fn advance(
        &mut self,
        registry: &HealthRegistry,
        pool: &PgPool,
        unknown_since: &mut HashMap<String, Instant>,
    ) -> Result<Step, String> {
        let key = self.key();
        let failed = |error: String, attempts: u8| Step::Failed { error, attempts };
        let target = (
            self.agent.as_str(),
            self.provider.as_deref(),
            self.channel.as_deref(),
        );
        let input = (self.source.clone(), self.metadata.clone());
        let start = match prepare_start(pool, registry, target, input).await {
            Ok(start) => start,
            Err((status, error)) if status.is_client_error() => {
                return Ok(failed(error, self.attempts + 1));
            }
            Err((_, error)) => {
                tracing::warn!(key, error, "session rotation target is not ready");
                return Ok(Step::Waits);
            }
        };
        if start.previous(pool, &self.origin()).await?.is_some() {
            return Ok(Step::Done);
        }
        if start.has_waiting_input().await {
            return Ok(Step::Waits);
        }
        match start.hold().await {
            None => {}
            Some(ExternalHold::Unknown) => {
                let since = *unknown_since
                    .entry(key.clone())
                    .or_insert_with(Instant::now);
                if since.elapsed() < UNKNOWN_WAIT {
                    return Ok(Step::Waits);
                }
            }
            Some(ExternalHold::Busy) => {
                unknown_since.remove(&key);
                return Ok(Step::Waits);
            }
        }
        if !self.cleared {
            if let Err(error) = Box::pin(start.clear(&self.actor)).await {
                return Ok(failed(error, MAX_ATTEMPTS));
            }
            self.cleared = true;
            patch(pool, &key, json!({"cleared": true})).await?;
        }
        Ok(match Box::pin(start.start(self.prompt.clone())).await {
            Ok(_) => Step::Done,
            Err(error) => failed(error.to_string(), self.attempts + 1),
        })
    }
}

pub(in crate::server) async fn advance_all(
    registry: &HealthRegistry,
    pool: &PgPool,
    node: &str,
    unknown_since: &mut HashMap<String, Instant>,
) -> Result<bool, String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM kv_meta WHERE starts_with(key, $1) ORDER BY key")
            .bind(PREFIX)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
    let mut waiting = false;
    for (key, value) in rows {
        let mut rotation: Rotation = match serde_json::from_str(&value) {
            Ok(rotation) => rotation,
            Err(error) => {
                tracing::error!(key, %error, "kept session rotation is unreadable");
                continue;
            }
        };
        if rotation.node != node || rotation.attempts >= MAX_ATTEMPTS {
            continue;
        }
        let settled = match rotation.advance(registry, pool, unknown_since).await {
            Ok(Step::Waits) => {
                waiting = true;
                continue;
            }
            Ok(Step::Done) => sqlx::query("DELETE FROM kv_meta WHERE key = $1")
                .bind(&key)
                .execute(pool)
                .await
                .map(drop)
                .map_err(|error| error.to_string()),
            Ok(Step::Failed { error, attempts }) => {
                tracing::warn!(key, error, attempts, "session rotation failed");
                waiting |= attempts < MAX_ATTEMPTS;
                let told = if attempts >= MAX_ATTEMPTS {
                    rotation.notify_kept(pool, &error).await
                } else {
                    Ok(())
                };
                match told {
                    Ok(()) => patch(pool, &key, json!({"attempts": attempts})).await,
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };
        unknown_since.remove(&key);
        if let Err(error) = settled {
            tracing::warn!(key, error, "session rotation will be tried again");
            waiting = true;
        }
    }
    Ok(waiting)
}

pub(in crate::server) async fn run(registry: Arc<HealthRegistry>, pool: PgPool, node: String) {
    let mut unknown_since = HashMap::new();
    loop {
        let waiting = advance_all(&registry, &pool, &node, &mut unknown_since)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(error, "kept session rotations could not be read");
                true
            });
        if waiting {
            tokio::time::sleep(RECHECK).await;
        } else {
            DEFERRED.notified().await;
        }
    }
}
