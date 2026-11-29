//! Best-effort launch observations, scoped to the canonical row and execution nonce.
use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fact {
    PendingInstalled,
    BeforeCreateNotSent,
    CreateConfirmed,
    CreateUnconfirmed,
    CreateNotSent,
    CreateIndeterminate,
    CreateWorkerUnobserved,
    LocationRecorded,
    LocationUnconfirmed,
    EvidenceRecorded,
    EvidenceUnconfirmed,
    ReobserveUnplaced,
    ReobservePlaced,
    Bound,
    Retired,
}

impl Fact {
    fn as_str(self) -> &'static str {
        match self {
            Self::PendingInstalled => "pending_installed",
            Self::BeforeCreateNotSent => "before_create_not_sent",
            Self::CreateConfirmed => "create_confirmed",
            Self::CreateUnconfirmed => "create_unconfirmed",
            Self::CreateNotSent => "create_not_sent",
            Self::CreateIndeterminate => "create_indeterminate",
            Self::CreateWorkerUnobserved => "create_worker_unobserved",
            Self::LocationRecorded => "location_recorded",
            Self::LocationUnconfirmed => "location_unconfirmed",
            Self::EvidenceRecorded => "evidence_recorded",
            Self::EvidenceUnconfirmed => "evidence_unconfirmed",
            Self::ReobserveUnplaced => "reobserve_unplaced",
            Self::ReobservePlaced => "reobserve_placed",
            Self::Bound => "bound",
            Self::Retired => "retired",
        }
    }
}

#[derive(Clone)]
pub(crate) struct Attempt {
    session_row_id: i64,
    execution_nonce: String,
    target: Option<Target>,
}

#[derive(Clone)]
struct Target {
    requested_native_session_id: Option<String>,
    provider_root: Option<String>,
    launch_mode: String,
}

impl Attempt {
    pub(crate) fn new(session_row_id: i64, execution_nonce: &str) -> Self {
        Self {
            session_row_id,
            execution_nonce: execution_nonce.to_owned(),
            target: None,
        }
    }

    pub(crate) fn with_target(
        mut self,
        requested_native_session_id: Option<&str>,
        provider_root: Option<&std::path::Path>,
        launch_mode: &str,
    ) -> Self {
        self.target = Some(Target {
            requested_native_session_id: requested_native_session_id.map(str::to_owned),
            provider_root: provider_root.map(|path| path.to_string_lossy().into_owned()),
            launch_mode: launch_mode.to_owned(),
        });
        self
    }

    pub(crate) fn record(&self, pool: &PgPool, fact: Fact) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (attempt, pool, observed_at) = (self.clone(), pool.clone(), Utc::now());
        // Keep recording out of the launch, pane mutation and settlement results.
        runtime.spawn(async move {
            if let Err(error) = attempt.append(&pool, fact, observed_at).await {
                tracing::warn!(
                    row_id = attempt.session_row_id,
                    nonce = %attempt.execution_nonce,
                    fact = fact.as_str(),
                    %error,
                    "hosted execution observation was not recorded"
                );
            }
        });
    }

    async fn append(
        &self,
        pool: &PgPool,
        fact: Fact,
        observed_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        let target = self.target.as_ref();
        sqlx::query(
            "INSERT INTO hosted_execution_attempt_observations
             (session_row_id, execution_nonce, fact, observed_at,
              requested_native_session_id, provider_root, launch_mode)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (session_row_id, execution_nonce, fact) DO NOTHING",
        )
        .bind(self.session_row_id)
        .bind(&self.execution_nonce)
        .bind(fact.as_str())
        .bind(observed_at)
        .bind(target.and_then(|target| target.requested_native_session_id.as_deref()))
        .bind(target.and_then(|target| target.provider_root.as_deref()))
        .bind(target.map(|target| target.launch_mode.as_str()))
        .execute(pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "attempt_observations/tests.rs"]
mod tests;
