use crate::supervisor::{RuntimeSupervisor, orphan_recovery::orphan_candidates_pg};
use rquickjs::{Ctx, Exception, Function, Object, Result as JsResult};
use sqlx::PgPool;

pub(super) fn register_orphan_recovery_ops<'js>(
    ctx: &Ctx<'js>,
    pool: Option<PgPool>,
) -> JsResult<()> {
    let ad: Object = ctx.globals().get("agentdesk")?;
    let runtime: Object = ad.get("runtime")?;
    let supervisor = RuntimeSupervisor::new(pool.clone());
    let boot = Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
        supervisor
            .server_boot_at()
            .map_err(|error| Exception::throw_message(&ctx, &error))
    })?;
    let scan = Function::new(ctx.clone(), move |ctx: Ctx<'js>, status: Option<String>| {
        let pool = pool
            .as_ref()
            .ok_or_else(|| Exception::throw_message(&ctx, "postgres backend is required"))?;
        let rows = orphan_candidates_pg(pool, status)
            .map_err(|error| Exception::throw_message(&ctx, &error))?;
        ctx.json_parse(serde_json::Value::Array(rows).to_string())
    })?;
    let bind: Function = ctx.eval(r#"(function(boot, scan) {
        return function() {
            var value = boot();
            if (value != null && Date.now() - new Date(value + 'Z').getTime() < 600000) return;
            var config = agentdesk.pipeline.getConfig();
            var initial = agentdesk.pipeline.kickoffState(config);
            var inProgress = agentdesk.pipeline.nextGatedTarget(initial, config);
            agentdesk.pipeline.nextGatedTarget(inProgress, config);
            scan(inProgress).forEach(function(evidence) {
                var id = evidence.dispatch_id;
                try {
                    var decision = agentdesk.runtime.emitSignal("OrphanCandidate", evidence);
                    if (decision.executed) {
                        agentdesk.log.warn("[orphan-recovery] Supervisor resumed orphaned dispatch " + id + " → card " + evidence.card_id + " → " + initial);
                    } else {
                        agentdesk.log.info("[orphan-recovery] Supervisor skipped " + id + (decision.note ? " — " + decision.note : ""));
                    }
                } catch (e) {
                    agentdesk.log.error("[orphan-recovery] Supervisor emit failed for " + id + ": " + e);
                }
            });
        };
    })"#)?;
    runtime.set(
        "maintainOrphanDispatches",
        bind.call::<_, Function>((boot, scan))?,
    )
}
