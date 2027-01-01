use anyhow::Result;

use super::discord_log::RoutineDiscordLogger;
use super::discord_port::RoutineBotHttpPort;
use super::loader::RoutineScriptLoader;
use super::runtime::{RoutineRunOutcome, execute_due_runs};
use super::store::{ClaimedRoutineRun, RoutineStore};

pub struct DueTickOptions<'a> {
    pub max_due_per_tick: u32,
    pub instance_id: Option<&'a str>,
}

impl From<u32> for DueTickOptions<'_> {
    fn from(max_due_per_tick: u32) -> Self {
        Self {
            max_due_per_tick,
            instance_id: None,
        }
    }
}

pub async fn run_due_tick<'a>(
    store: &RoutineStore,
    loader: &RoutineScriptLoader,
    bot_http: Option<&dyn RoutineBotHttpPort>,
    discord_logger: Option<&RoutineDiscordLogger>,
    options: impl Into<DueTickOptions<'a>>,
    pause_on_terminal_failure: bool,
) -> Result<(usize, Vec<RoutineRunOutcome>)> {
    let options = options.into();
    let claimed = store.claim_due_runs(options.max_due_per_tick).await?;
    Ok(execute_due_runs(
        store,
        loader,
        bot_http,
        discord_logger,
        options.instance_id,
        pause_on_terminal_failure,
        claimed,
    )
    .await)
}

pub async fn elapse_start_retry(pool: &sqlx::PgPool, id: &str) {
    let now = chrono::Utc::now() - chrono::Duration::milliseconds(5);
    sqlx::query(
        "WITH due AS (SELECT id, next_due_at FROM routines WHERE id=$1),
              moved AS (UPDATE routine_runs rr SET next_retry_at=$2 FROM due
                        WHERE rr.routine_id=due.id AND rr.next_retry_at=due.next_due_at)
         UPDATE routines SET next_due_at=$2 WHERE id=$1 AND next_due_at IS NOT NULL",
    )
    .bind(id)
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
}

impl RoutineStore {
    pub async fn claim_due_runs(&self, limit: u32) -> Result<Vec<ClaimedRoutineRun>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        self.seed_due_schedules().await?;
        self.claim_placed_due_runs(limit, async |_| Ok(true)).await
    }

    pub async fn claim_run_now(&self, routine_id: &str) -> Result<Option<ClaimedRoutineRun>> {
        let Some(placement) = self.run_placement(routine_id, None).await? else {
            return Ok(None);
        };
        self.claim_placed_run_now(routine_id, &placement, None)
            .await
    }
}
