use anyhow::Result;

use super::RoutineStore;

pub enum DetachOutcome {
    Detached,
    Missing,
    AlreadyDetached,
    Running,
}

impl RoutineStore {
    pub async fn detach_routine(
        &self,
        routine_id: &str,
        caller: super::RoutineRequester,
    ) -> Result<DetachOutcome> {
        let row: Option<(bool, bool)> = sqlx::query_as(concat!(
            "WITH target AS (
                SELECT id, status, in_flight_run_id FROM routines WHERE id=$4 AND ",
            requester_scope!(),
            " FOR UPDATE
             ), changed AS (
                UPDATE routines r SET status='detached', next_due_at=NULL, updated_at=NOW()
                FROM target t WHERE r.id=t.id AND t.status <> 'detached' AND t.in_flight_run_id IS NULL
                RETURNING r.id
             )
             SELECT status='detached', EXISTS(SELECT FROM changed) FROM target"
        ))
        .bind(caller.channel_id)
        .bind(caller.agent_id)
        .bind(caller.user_id)
        .bind(routine_id)
        .fetch_optional(&*self.pool)
        .await?;

        Ok(match row {
            None => DetachOutcome::Missing,
            Some((_, true)) => DetachOutcome::Detached,
            Some((true, false)) => DetachOutcome::AlreadyDetached,
            Some((false, false)) => DetachOutcome::Running,
        })
    }
}
