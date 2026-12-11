use anyhow::{Result, anyhow};
use sqlx::Row;

use crate::api_caller_observability::{
    IdentityConsumptionFields, RequestPrincipal, emit_identity_consumption,
    identity_consumption_fields,
};

use super::RoutineStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteRoutineResult {
    Deleted {
        run_history_deleted: u64,
        routine_agent_id: Option<String>,
        caller_agent_id: Option<String>,
    },
    NotFound {
        caller_agent_id: Option<String>,
    },
    NotDetached {
        status: String,
        routine_agent_id: Option<String>,
        caller_agent_id: Option<String>,
    },
    InFlight {
        routine_agent_id: Option<String>,
        caller_agent_id: Option<String>,
    },
    Forbidden {
        owner: String,
        caller_agent_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RoutineHardDeleteGate {
    Allowed,
    NotDetached { status: String },
    InFlight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RoutineDeleteScopeGate {
    Allowed,
    Unresolved { owner: String },
    OtherAgent { owner: String, caller: String },
}

pub(super) fn routine_hard_delete_gate(
    status: &str,
    in_flight_run_id: Option<&str>,
    has_running_run: bool,
) -> RoutineHardDeleteGate {
    if in_flight_run_id
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
        || has_running_run
    {
        return RoutineHardDeleteGate::InFlight;
    }
    if status == "detached" {
        RoutineHardDeleteGate::Allowed
    } else {
        RoutineHardDeleteGate::NotDetached {
            status: status.to_string(),
        }
    }
}

pub(super) fn routine_delete_scope_gate(
    routine_agent_id: Option<&str>,
    caller_agent_id: Option<&str>,
    principal: Option<&RequestPrincipal>,
) -> RoutineDeleteScopeGate {
    emit_identity_consumption(routine_delete_identity_consumption_fields(
        principal,
        caller_agent_id,
    ));

    let Some(owner) = routine_agent_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return RoutineDeleteScopeGate::Allowed;
    };
    let Some(caller) = caller_agent_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return RoutineDeleteScopeGate::Unresolved {
            owner: owner.to_string(),
        };
    };
    if caller == owner {
        RoutineDeleteScopeGate::Allowed
    } else {
        RoutineDeleteScopeGate::OtherAgent {
            owner: owner.to_string(),
            caller: caller.to_string(),
        }
    }
}

pub(super) fn routine_delete_identity_consumption_fields(
    principal: Option<&RequestPrincipal>,
    caller_agent_id: Option<&str>,
) -> IdentityConsumptionFields {
    identity_consumption_fields(
        "DELETE /api/routines/{id}",
        principal,
        caller_agent_id,
        false,
    )
}

impl RoutineStore {
    pub async fn detach_routine(&self, routine_id: &str) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routines
            SET status = 'detached',
                next_due_at = NULL,
                updated_at = NOW()
            WHERE id = $1
              AND status <> 'detached'
              AND in_flight_run_id IS NULL
            "#,
        )
        .bind(routine_id)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("detach routine {routine_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }

    pub async fn delete_detached_routine(
        &self,
        routine_id: &str,
        caller_agent_id: Option<&str>,
        principal: Option<&RequestPrincipal>,
    ) -> Result<DeleteRoutineResult> {
        let caller_agent_id = caller_agent_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        let row = sqlx::query(
            r#"
            SELECT status, in_flight_run_id, agent_id
            FROM routines
            WHERE id = $1
            FOR UPDATE
            "#,
        )
        .bind(routine_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        let Some(row) = row else {
            return Ok(DeleteRoutineResult::NotFound { caller_agent_id });
        };

        let status: String = row
            .try_get("status")
            .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;
        let in_flight_run_id: Option<String> = row
            .try_get("in_flight_run_id")
            .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;
        let routine_agent_id: Option<String> = row
            .try_get("agent_id")
            .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        match routine_delete_scope_gate(
            routine_agent_id.as_deref(),
            caller_agent_id.as_deref(),
            principal,
        ) {
            RoutineDeleteScopeGate::Allowed => {}
            RoutineDeleteScopeGate::Unresolved { owner } => {
                return Ok(DeleteRoutineResult::Forbidden {
                    owner,
                    caller_agent_id: None,
                });
            }
            RoutineDeleteScopeGate::OtherAgent { owner, caller } => {
                return Ok(DeleteRoutineResult::Forbidden {
                    owner,
                    caller_agent_id: Some(caller),
                });
            }
        }

        let has_running_run: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM routine_runs
                WHERE routine_id = $1
                  AND status = 'running'
            )
            "#,
        )
        .bind(routine_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        match routine_hard_delete_gate(&status, in_flight_run_id.as_deref(), has_running_run) {
            RoutineHardDeleteGate::Allowed => {}
            RoutineHardDeleteGate::InFlight => {
                return Ok(DeleteRoutineResult::InFlight {
                    routine_agent_id,
                    caller_agent_id,
                });
            }
            RoutineHardDeleteGate::NotDetached { status } => {
                return Ok(DeleteRoutineResult::NotDetached {
                    status,
                    routine_agent_id,
                    caller_agent_id,
                });
            }
        }

        let deleted_runs = sqlx::query(
            r#"
            DELETE FROM routine_runs
            WHERE routine_id = $1
            "#,
        )
        .bind(routine_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("delete routine run history for {routine_id}: {e}"))?;

        let deleted_routine = sqlx::query(
            r#"
            DELETE FROM routines
            WHERE id = $1
            "#,
        )
        .bind(routine_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        if deleted_routine.rows_affected() != 1 {
            return Err(anyhow!(
                "delete routine {routine_id}: locked routine row disappeared before delete"
            ));
        }

        tx.commit()
            .await
            .map_err(|e| anyhow!("delete routine {routine_id}: {e}"))?;

        Ok(DeleteRoutineResult::Deleted {
            run_history_deleted: deleted_runs.rows_affected(),
            routine_agent_id,
            caller_agent_id,
        })
    }
}
