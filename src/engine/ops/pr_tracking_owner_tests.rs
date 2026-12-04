use crate::db::auto_queue::test_support::TestPostgresDb;
use rquickjs::{Context, Runtime};
use serde_json::Value;
use sqlx::PgPool;

struct Policy {
    context: Context,
    _runtime: Runtime,
}

impl Policy {
    fn new(pool: &PgPool) -> Self {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            super::register_globals_with_supervisor_and_pg(
                &ctx,
                Some(pool.clone()),
                crate::supervisor::BridgeHandle::new(),
            )
            .unwrap();
            ctx.eval::<(), _>(include_str!("../../../policies/00-pr-tracking.js"))
                .unwrap();
        });
        Self {
            context,
            _runtime: runtime,
        }
    }

    fn eval(&self, script: &str) -> Value {
        self.context.with(|ctx| {
            let raw: String = ctx
                .eval(format!("JSON.stringify((function() {{ {script} }})())"))
                .unwrap_or_else(|error| {
                    let detail = ctx.catch().into_exception().and_then(|e| e.message());
                    panic!("policy evaluation: {error}; {detail:?}");
                });
            serde_json::from_str(&raw).unwrap()
        })
    }
}

async fn setup() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider) VALUES ('pr-owner', 'pr-owner', 'claude')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO kanban_cards (id, title, status, assigned_agent_id, repo_id) SELECT 'pr-' || n, 'PR', 'review', 'pr-owner', 'owner/repo' FROM generate_series(1, 12) n")
        .execute(&pool).await.unwrap();
    (db, pool)
}

async fn row(pool: &PgPool, card: &str) -> Value {
    sqlx::query_scalar(
        "SELECT to_jsonb(p) - 'created_at' - 'updated_at' FROM pr_tracking p WHERE card_id = $1",
    )
    .bind(card)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn policy_pr_tracking_raw_write_guard_pg() {
    let (db, pool) = setup().await;
    let policy = Policy::new(&pool);
    policy.eval("agentdesk.prTracking.upsert('pr-1', 'owner/repo', null, 'owner-branch', 71, 'head', 'create-pr', null); return true;");
    assert_eq!(policy.eval("try { agentdesk.db.execute(['UPDATE', 'public.pr_tracking'].join(' ') + \" SET branch='corrupt' WHERE card_id='pr-1'\"); return false; } catch(e) { return String(e).indexOf('blocked') >= 0; }"), true);
    let result = crate::engine::intent::execute_intents_with_backends(
        Some(&pool),
        None,
        vec![crate::engine::intent::Intent::ExecuteSQL {
            sql: "UPDATE pr_tracking SET branch='corrupt' WHERE card_id='pr-1'".into(),
            params: vec![],
        }],
    );
    assert_eq!(
        result.errors, 1,
        "execute_sql intent must use the same guard"
    );
    assert_eq!(row(&pool, "pr-1").await["branch"], "owner-branch");
    policy.eval("agentdesk.prTracking.markHandedOff('pr-1', 'failed'); agentdesk.prTracking.touchGeneration('pr-1', ''); return true;");
    assert_eq!(
        row(&pool, "pr-1").await["last_error"],
        "handed-off:failed",
        "native owner writes remain allowed"
    );
    drop(policy);
    pool.close().await;
    db.drop().await;
}
