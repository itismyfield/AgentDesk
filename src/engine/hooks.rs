use super::{
    POLICY_HOOK_WARN_THRESHOLD, POLICY_TICK_HOOK_WARN_THRESHOLD, PolicyEngine, PolicyEngineInner,
    json_to_js, loader, slow_hook_warn::should_emit,
};
use anyhow::Result;
use rquickjs::{Function, Persistent};
use std::fmt;

/// Lifecycle hooks that policies can register handlers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hook {
    OnSessionStatusChange,
    OnCardTransition,
    OnCardTerminal,
    OnDispatchCompleted,
    OnReviewEnter,
    OnReviewVerdict,
    OnTick,
    /// Fast tick (30s) — retry, notification recovery, [I] deadlock, [K] orphan
    OnTick30s,
    /// Normal tick (1m) — non-critical timeouts [A][C][E][N]
    OnTick1min,
    /// Slow tick (5m) — non-critical reconciliation [R][B][F][G][H], context check
    OnTick5min,
}

impl Hook {
    /// The JS property name used when registering this hook in a policy object.
    pub fn js_name(&self) -> &'static str {
        match self {
            Hook::OnSessionStatusChange => "onSessionStatusChange",
            Hook::OnCardTransition => "onCardTransition",
            Hook::OnCardTerminal => "onCardTerminal",
            Hook::OnDispatchCompleted => "onDispatchCompleted",
            Hook::OnReviewEnter => "onReviewEnter",
            Hook::OnReviewVerdict => "onReviewVerdict",
            Hook::OnTick => "onTick",
            Hook::OnTick30s => "onTick30s",
            Hook::OnTick1min => "onTick1min",
            Hook::OnTick5min => "onTick5min",
        }
    }

    /// All known hooks.
    pub fn all() -> &'static [Hook] {
        &[
            Hook::OnSessionStatusChange,
            Hook::OnCardTransition,
            Hook::OnCardTerminal,
            Hook::OnDispatchCompleted,
            Hook::OnReviewEnter,
            Hook::OnReviewVerdict,
            Hook::OnTick,
            Hook::OnTick30s,
            Hook::OnTick1min,
            Hook::OnTick5min,
        ]
    }

    /// The YAML/PascalCase name for this hook (used in pipeline YAML definitions).
    pub fn yaml_name(&self) -> &'static str {
        match self {
            Hook::OnSessionStatusChange => "OnSessionStatusChange",
            Hook::OnCardTransition => "OnCardTransition",
            Hook::OnCardTerminal => "OnCardTerminal",
            Hook::OnDispatchCompleted => "OnDispatchCompleted",
            Hook::OnReviewEnter => "OnReviewEnter",
            Hook::OnReviewVerdict => "OnReviewVerdict",
            Hook::OnTick => "OnTick",
            Hook::OnTick30s => "OnTick30s",
            Hook::OnTick1min => "OnTick1min",
            Hook::OnTick5min => "OnTick5min",
        }
    }

    /// Parse a hook name string back into a Hook variant.
    /// Accepts both PascalCase (YAML: "OnCardTransition") and camelCase (JS: "onCardTransition").
    pub(crate) fn from_str(s: &str) -> Option<Hook> {
        Hook::all()
            .iter()
            .find(|h| h.js_name() == s || h.yaml_name() == s)
            .copied()
    }
}

impl fmt::Display for Hook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.js_name())
    }
}

#[derive(Default)]
pub(crate) struct HookExecution {
    pub called: bool,
    pub errors: usize,
}

impl PolicyEngine {
    pub(super) fn fire_hook_by_name_inline(
        &self,
        hook_name: &str,
        payload: serde_json::Value,
        required_policy: Option<&'static str>,
    ) -> Result<HookExecution> {
        let hook_name = Hook::from_str(hook_name).map_or(hook_name, |hook| hook.js_name());
        let span = crate::logging::hook_span(hook_name, &payload);
        let _guard = span.enter();
        let mut execution = {
            let inner = self
                .inner
                .lock()
                .map_err(|e| anyhow::anyhow!("engine lock poisoned: {e}"))?;
            Self::fire_hook_with_guard(&inner, hook_name, payload, required_policy)?
        };
        execution.errors += crate::kanban::drain_hook_side_effects_with_backends(self);
        Ok(execution)
    }

    fn fire_hook_with_guard(
        inner: &std::sync::MutexGuard<'_, PolicyEngineInner>,
        hook_name: &str,
        payload: serde_json::Value,
        required_policy: Option<&'static str>,
    ) -> Result<HookExecution> {
        let hook = Hook::from_str(hook_name);
        let policies = inner
            .policies
            .lock()
            .map_err(|e| anyhow::anyhow!("policy store lock poisoned: {e}"))?;

        let hook_fns: Vec<(String, String, Persistent<Function<'static>>)> = policies
            .iter()
            .filter_map(|p| {
                let f = match hook {
                    Some(hook) => p.hooks.get(&hook),
                    None => p.dynamic_hooks.get(hook_name),
                }?;
                Some((p.name.clone(), p.policy_version.clone(), f.clone()))
            })
            .collect();
        drop(policies);

        let names: Vec<&str> = hook_fns.iter().map(|(n, _, _)| n.as_str()).collect();
        if names.is_empty() || required_policy.is_some_and(|name| !names.contains(&name)) {
            return Ok(HookExecution::default());
        }
        tracing::info!(
            policy_count = hook_fns.len(),
            policies = ?names,
            hook = hook_name,
            "firing hook"
        );

        inner.context.with(|ctx| -> Result<HookExecution> {
            let mut errors = 0;
            let js_payload = json_to_js(&ctx, &payload)?;

            for (policy_name, policy_version, persistent_fn) in &hook_fns {
                let func = match persistent_fn.clone().restore(&ctx) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::error!(
                            "Failed to restore hook {} for policy '{}': {e}",
                            hook_name,
                            policy_name
                        );
                        errors += 1;
                        continue;
                    }
                };

                let _deadline_guard = inner
                    .hook_timeout
                    .map(|budget| loader::ArmedDeadline::new(&inner.eval_deadline, budget));
                let effects_before = Self::count_pending_effects(&ctx);
                let policy_start = std::time::Instant::now();
                let result: rquickjs::Result<rquickjs::Value> = func.call((js_payload.clone(),));
                let elapsed = policy_start.elapsed();
                let effects_after = Self::count_pending_effects(&ctx);
                let effects_count = effects_after.saturating_sub(effects_before);
                let warn_threshold = if matches!(
                    hook,
                    Some(Hook::OnTick | Hook::OnTick30s | Hook::OnTick1min | Hook::OnTick5min)
                ) {
                    POLICY_TICK_HOOK_WARN_THRESHOLD
                } else {
                    POLICY_HOOK_WARN_THRESHOLD
                };
                if should_emit(policy_name, hook_name, elapsed >= warn_threshold) {
                    tracing::warn!(
                        policy_name,
                        hook = hook_name,
                        elapsed_ms = elapsed.as_millis(),
                        "policy hook slow"
                    );
                } else {
                    tracing::debug!(
                        policy_name,
                        hook = hook_name,
                        elapsed_ms = elapsed.as_millis(),
                        "policy hook completed"
                    );
                }
                let exec_result_str: &str;
                if let Err(ref e) = result {
                    errors += 1;
                    exec_result_str = "err";
                    let exception_detail = ctx
                        .catch()
                        .into_exception()
                        .map(|ex| {
                            let msg = ex.message().unwrap_or_default();
                            let stack = ex.stack().unwrap_or_default();
                            format!("{msg}\n{stack}")
                        })
                        .unwrap_or_else(|| format!("{e}"));
                    tracing::error!(
                        policy_name,
                        hook = hook_name,
                        error = %exception_detail,
                        "hook execution failed"
                    );
                } else {
                    exec_result_str = "ok";
                }

                Self::record_policy_hook_event(
                    policy_name,
                    hook_name,
                    policy_version,
                    elapsed,
                    exec_result_str,
                    effects_count,
                );
            }

            Ok(HookExecution {
                called: true,
                errors,
            })
        })
    }
}
