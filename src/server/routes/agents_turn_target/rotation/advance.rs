use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use tokio::time::Instant;

use super::super::prepare_start;
use super::{DEFERRED, MAX_ATTEMPTS, PREFIX, Rotation, STARTS, patch};
use crate::db::postgres::shared_config::{Setting, delete_settings};
use crate::services::chat::status::{HealthRegistry, RotationHold};

const RECHECK: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(60);

pub(in crate::server) struct Waiting {
    pub(in crate::server) since: Instant,
    pub(in crate::server) unknown_since: Option<Instant>,
}

impl Waiting {
    fn message(&mut self, reason: RotationHold) -> Option<(&'static str, &'static str)> {
        if !matches!(reason, RotationHold::Unknown) {
            self.unknown_since = None;
        }
        (self.since.elapsed() >= WAIT).then_some(match reason {
            RotationHold::Input => (
                "input",
                "아직 처리가 끝났는지 확인되지 않은 글을 보관하고 있어요.",
            ),
            RotationHold::Active => ("active", "진행 중인 답변이 끝나면 이어서 시작할게요."),
            RotationHold::NotReady => ("not_ready", "채널이 아직 준비되지 않았어요."),
            RotationHold::Unknown => ("unknown", "답변이 진행 중인지 확인하고 있어요."),
        })
    }
}

enum Step {
    Done,
    Waits(RotationHold, Option<String>),
    Failed { error: String, attempts: u8 },
}

impl Rotation {
    async fn advance(
        &mut self,
        registry: &HealthRegistry,
        pool: &PgPool,
        wait: &mut Waiting,
    ) -> Result<Step, String> {
        let scope = self.scope();
        let failed = |error: String, attempts: u8| Step::Failed { error, attempts };
        let channel = self.channel_id.to_string();
        let target = (
            self.agent.as_str(),
            self.provider.as_deref(),
            Some(channel.as_str()),
        );
        let input = (self.source.clone(), self.metadata.clone());
        let mut start = match prepare_start(pool, registry, target, input).await {
            Ok(start) => start,
            Err((status, error)) if status.is_client_error() => {
                return Ok(failed(error, self.attempts + 1));
            }
            Err((_, error)) => return Err(error),
        };
        if start.previous(pool, &self.origin()).await?.is_some() {
            return Ok(Step::Done);
        }
        if let Some(reason) = start.hold().await {
            if matches!(reason, RotationHold::Unknown)
                && wait
                    .unknown_since
                    .get_or_insert_with(Instant::now)
                    .elapsed()
                    >= WAIT
            {
                return Ok(failed(
                    "채널에서 답변이 진행 중인지 확인할 수 없어요.".into(),
                    MAX_ATTEMPTS,
                ));
            }
            return Ok(Step::Waits(reason, None));
        }
        if !self.cleared {
            if let Err(error) = Box::pin(start.clear(&self.actor)).await {
                return Ok(failed(error, MAX_ATTEMPTS));
            }
            self.cleared = true;
        }
        if !patch(pool, &scope, json!({"cleared": true})).await? {
            return Ok(Step::Done);
        }
        if self.provider.is_none()
            && self
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata["auto_conversation"] == true)
            && crate::services::chat::models::auto::ordinary_api_source(
                self.source.as_deref(),
                self.metadata.as_ref(),
            )
        {
            let target = super::super::resolve_agent_turn_target(
                pool,
                Some(registry),
                &self.agent,
                None,
                Some(&channel),
            )
            .await
            .map_err(|(_, body)| body.0.to_string())?;
            if crate::db::agents::auto_channel_mode(pool, self.channel_id, target.logical_channel())
                .await
                .map_err(|error| error.to_string())?
            {
                start = super::super::prepare_automatic_http_start(
                    pool,
                    registry,
                    &self.agent,
                    self.channel_id,
                    &self.prompt,
                    (self.source.clone(), self.metadata.clone()),
                )
                .await
                .map_err(|(_, error)| error)?;
            }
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
    waits: &mut HashMap<String, Waiting>,
) -> Result<bool, String> {
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT scope_key FROM kv_meta WHERE setting_name='session-rotation' ORDER BY scope_key",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    waits.retain(|scope, _| scopes.contains(scope));
    let mut waiting = false;
    for scope in scopes {
        let key = format!("{PREFIX}{scope}");
        let _start = STARTS.lock_for(&scope).lock_owned().await;
        let setting = Setting("session-rotation", &scope);
        let Some(value) = setting
            .read(pool)
            .await
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        let mut rotation: Rotation = match serde_json::from_str(&value) {
            Ok(rotation) => rotation,
            Err(error) => {
                tracing::error!(key, %error, "kept session rotation is unreadable");
                continue;
            }
        };
        if rotation.node != node || rotation.attempts >= MAX_ATTEMPTS {
            waits.remove(&scope);
            continue;
        }
        let wait = waits.entry(scope.clone()).or_insert_with(|| Waiting {
            since: Instant::now(),
            unknown_since: None,
        });
        let step = rotation
            .advance(registry, pool, wait)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(key, error, "session rotation will be tried again");
                Step::Waits(RotationHold::NotReady, Some(error))
            });
        let settled = match step {
            Step::Waits(reason, cause) => {
                if let Some((reason, message)) = wait.message(reason)
                    && let Err(error) = rotation
                        .notify_waiting(pool, reason, message, &value, cause.as_deref())
                        .await
                {
                    tracing::warn!(key, error, "session rotation notice pending");
                }
                waiting = true;
                continue;
            }
            Step::Done => delete_settings(pool, &[setting.0], setting.1).await,
            Step::Failed { error, attempts } => {
                tracing::warn!(key, error, attempts, "session rotation failed");
                waiting |= attempts < MAX_ATTEMPTS;
                let told = if attempts >= MAX_ATTEMPTS {
                    rotation.notify_kept(pool, &error).await
                } else {
                    Ok(())
                };
                match told {
                    Ok(()) => patch(pool, &scope, json!({"attempts": attempts}))
                        .await
                        .map(drop),
                    Err(error) => Err(error),
                }
            }
        };
        waits.remove(&scope);
        if let Err(error) = settled {
            tracing::warn!(key, error, "session rotation will be tried again");
            waiting = true;
        }
    }
    Ok(waiting)
}

pub(in crate::server) async fn run(registry: Arc<HealthRegistry>, pool: PgPool, node: String) {
    let mut waits = HashMap::new();
    loop {
        let waiting = advance_all(&registry, &pool, &node, &mut waits)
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
