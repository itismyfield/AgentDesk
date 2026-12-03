use rquickjs::{Ctx, Function, Object, Result as JsResult};
use sqlx::{PgPool, Row as SqlxRow};

// ── Pipeline ops ─────────────────────────────────────────────────
//
// Exposes pipeline config to JS policies so they can look up transitions,
// terminal states, etc. instead of hardcoding state names.

pub(super) fn register_pipeline_ops<'js>(ctx: &Ctx<'js>, pg_pool: Option<PgPool>) -> JsResult<()> {
    let ad: Object<'js> = ctx.globals().get("agentdesk")?;
    let pipeline_obj = Object::new(ctx.clone())?;

    // __getConfigRaw(): returns the full default pipeline config as JSON
    pipeline_obj.set(
        "__getConfigRaw",
        Function::new(ctx.clone(), || -> String {
            crate::pipeline::ensure_loaded();
            match crate::pipeline::try_get() {
                Some(p) => {
                    serde_json::to_string(&p.to_json()).unwrap_or_else(|_| "null".to_string())
                }
                None => "null".to_string(),
            }
        })?,
    )?;

    // __resolvePhaseGateDeclarationRaw(kind): returns the canonical immutable declaration.
    pipeline_obj.set(
        "__resolvePhaseGateDeclarationRaw",
        Function::new(ctx.clone(), move |kind: String| -> String {
            let kind = kind.trim();
            let kind = if kind.is_empty() {
                crate::phase_gate::DEFAULT_PHASE_GATE_KIND
            } else {
                kind
            };
            crate::phase_gate::resolve_declaration_value(kind)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "null".to_string())
        })?,
    )?;

    // __moveCardStageRaw(cardId, mode, trigger): moves a card's stage under the repo stage lock
    let pg_move = pg_pool.clone();
    pipeline_obj.set(
        "__moveCardStageRaw",
        Function::new(
            ctx.clone(),
            move |card_id: String, mode: String, trigger: String| -> String {
                let Some(pool) = pg_move.as_ref() else {
                    return r#"{"error":"postgres backend is required for pipeline stage moves"}"#
                        .to_string();
                };
                move_card_stage_raw_pg(pool, card_id, mode, trigger)
            },
        )?,
    )?;

    // __resolveForCardRaw(cardId): returns the effective pipeline for a card
    let pg_resolve = pg_pool;
    pipeline_obj.set(
        "__resolveForCardRaw",
        Function::new(ctx.clone(), move |card_id: String| -> String {
            crate::pipeline::ensure_loaded();
            if let Some(pool) = pg_resolve.as_ref() {
                return resolve_for_card_raw_pg(pool, &card_id);
            }
            crate::pipeline::try_get()
                .map(|p| serde_json::to_string(&p.to_json()).unwrap_or_else(|_| "null".to_string()))
                .unwrap_or_else(|| "null".to_string())
        })?,
    )?;

    ad.set("pipeline", pipeline_obj)?;

    // JS wrapper with convenience methods
    ctx.eval::<(), _>(r#"
        (function() {
            agentdesk.pipeline.getConfig = function() {
                return JSON.parse(agentdesk.pipeline.__getConfigRaw());
            };
            // Backward-compatible alias used by older policies.
            agentdesk.pipeline.config = agentdesk.pipeline.getConfig;

            agentdesk.pipeline.resolveForCard = function(cardId) {
                return JSON.parse(agentdesk.pipeline.__resolveForCardRaw(cardId));
            };

            function moveCardStage(cardId, mode, trigger) {
                var result = JSON.parse(
                    agentdesk.pipeline.__moveCardStageRaw(cardId, mode, trigger || "")
                );
                if (result.error) throw new Error(result.error);
                return result;
            }
            // Puts the card in the first stage `triggerAfter` starts.
            agentdesk.pipeline.enterStage = function(cardId, triggerAfter) {
                return moveCardStage(cardId, "enter", triggerAfter);
            };
            // Moves the card past its stage, or into the first `entryTrigger` stage when it has none.
            agentdesk.pipeline.advanceStage = function(cardId, entryTrigger) {
                return moveCardStage(cardId, "advance", entryTrigger);
            };

            agentdesk.pipeline.resolvePhaseGateDeclaration = function(kind) {
                return JSON.parse(agentdesk.pipeline.__resolvePhaseGateDeclarationRaw(kind || ""));
            };

            agentdesk.pipeline.resolvePhaseGate = function(config, kind) {
                var cfg = config || agentdesk.pipeline.getConfig();
                var gate = (cfg && cfg.phase_gate) ? cfg.phase_gate : {};
                var declaration = agentdesk.pipeline.resolvePhaseGateDeclaration(kind);
                if (!declaration) return null;
                return {
                    dispatch_to: gate.dispatch_to || "self",
                    dispatch_type: gate.dispatch_type || "phase-gate",
                    declaration: declaration
                };
            };

            agentdesk.pipeline.resolvePhaseGateForCard = function(cardId, kind) {
                return agentdesk.pipeline.resolvePhaseGate(agentdesk.pipeline.resolveForCard(cardId), kind);
            };

            agentdesk.pipeline.isTerminal = function(state, config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states) return state === "done";
                for (var i = 0; i < cfg.states.length; i++) {
                    if (cfg.states[i].id === state && cfg.states[i].terminal) return true;
                }
                return false;
            };

            agentdesk.pipeline.terminalState = function(config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states) return "done";
                for (var i = 0; i < cfg.states.length; i++) {
                    if (cfg.states[i].terminal) return cfg.states[i].id;
                }
                return "done";
            };

            agentdesk.pipeline.initialState = function(config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states) return "backlog";
                for (var i = 0; i < cfg.states.length; i++) {
                    if (!cfg.states[i].terminal) return cfg.states[i].id;
                }
                return "backlog";
            };

            // kickoffState: the first dispatchable state (dispatch entry, e.g. "requested").
            agentdesk.pipeline.kickoffState = function(config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states || !cfg.transitions) return "requested";
                for (var si = 0; si < cfg.states.length; si++) {
                    var s = cfg.states[si];
                    if (s.terminal) continue;
                    var hasGatedOut = false, allInboundFree = true;
                    for (var ti = 0; ti < cfg.transitions.length; ti++) {
                        var t = cfg.transitions[ti];
                        if (t.from === s.id && t.type === "gated") hasGatedOut = true;
                        if (t.to === s.id && t.type !== "free") allInboundFree = false;
                    }
                    if (hasGatedOut && allInboundFree) {
                        return s.id;
                    }
                }
                return "requested";
            };

            agentdesk.pipeline.findTransition = function(from, to, config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.transitions) return null;
                for (var i = 0; i < cfg.transitions.length; i++) {
                    var t = cfg.transitions[i];
                    if (t.from === from && t.to === to) return t;
                }
                return null;
            };

            agentdesk.pipeline.nextGatedTarget = function(from, config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.transitions) return null;
                for (var i = 0; i < cfg.transitions.length; i++) {
                    var t = cfg.transitions[i];
                    if (t.from === from && t.type === "gated") return t.to;
                }
                return null;
            };

            agentdesk.pipeline.nextGatedTargetWithGate = function(from, gateName, config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.transitions) return null;
                for (var i = 0; i < cfg.transitions.length; i++) {
                    var t = cfg.transitions[i];
                    if (t.from === from && t.type === "gated" && t.gates && t.gates.indexOf(gateName) >= 0) {
                        return t.to;
                    }
                }
                return null;
            };

            agentdesk.pipeline.hasState = function(state, config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states) return false;
                for (var i = 0; i < cfg.states.length; i++) {
                    if (cfg.states[i].id === state) return true;
                }
                return false;
            };

            agentdesk.pipeline.dispatchableStates = function(config) {
                var cfg = config || agentdesk.pipeline.getConfig();
                if (!cfg || !cfg.states) return [];
                var result = [];
                for (var i = 0; i < cfg.states.length; i++) {
                    if (cfg.states[i].dispatchable) result.push(cfg.states[i].id);
                }
                return result;
            };
        })();
    "#)?;

    Ok(())
}

fn move_card_stage_raw_pg(pool: &PgPool, card_id: String, mode: String, trigger: String) -> String {
    use crate::services::pipeline_routes::{StageStep, move_card_stage};
    let moved = crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            let step = match mode.as_str() {
                "enter" => StageStep::Enter(&trigger),
                "advance" => StageStep::Advance(&trigger),
                other => return Err(format!("unknown stage move '{other}'")),
            };
            move_card_stage(&bridge_pool, &card_id, step).await
        },
        |error| error,
    );
    match moved {
        Ok(value) => value.to_string(),
        Err(error) => serde_json::json!({ "error": error }).to_string(),
    }
}

fn resolve_for_card_raw_pg(pool: &PgPool, card_id: &str) -> String {
    let card_id = card_id.to_string();
    match crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            let row = sqlx::query(
                "SELECT repo_id, assigned_agent_id
                 FROM kanban_cards
                 WHERE id = $1",
            )
            .bind(&card_id)
            .fetch_optional(&bridge_pool)
            .await
            .map_err(|error| format!("load postgres card pipeline context {card_id}: {error}"))?;
            let (repo_id, agent_id) = if let Some(row) = row {
                (
                    row.try_get::<Option<String>, _>("repo_id")
                        .map_err(|error| {
                            format!("decode postgres repo_id for {card_id}: {error}")
                        })?,
                    row.try_get::<Option<String>, _>("assigned_agent_id")
                        .map_err(|error| {
                            format!("decode postgres assigned_agent_id for {card_id}: {error}")
                        })?,
                )
            } else {
                (None, None)
            };
            let effective = crate::pipeline::resolve_for_card_pg(
                &bridge_pool,
                repo_id.as_deref(),
                agent_id.as_deref(),
            )
            .await;
            Ok(serde_json::to_string(&effective.to_json()).unwrap_or_else(|_| "null".to_string()))
        },
        |_error| "null".to_string(),
    ) {
        Ok(result) => result,
        Err(result) => result,
    }
}
