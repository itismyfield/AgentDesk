use anyhow::{Result, anyhow};
use rquickjs::{Context, Function, Runtime};
use serde::Serialize;
use serde_json::{Map, Number, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

mod discovery;
use discovery::{
    add_cached_candidates_for_root, candidate_failure_key, collect_routine_script_paths,
    routine_roots_identity, script_ref,
};

fn full_source_version(source: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(source.as_bytes()))
}

#[inline]
fn recover_poisoned_lock<T>(e: PoisonError<T>) -> T {
    tracing::warn!("RoutineScriptLoader lock was poisoned, recovering");
    e.into_inner()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(recover_poisoned_lock)
}

#[derive(Debug, Clone)]
pub struct LoadedRoutineScript {
    pub name: String,
    pub script_ref: String,
    pub file: PathBuf,
    pub(super) root: PathBuf,
    pub script_version: String,
    pub metadata: Value,
    source: String,
    pub(super) needs_observations: bool,
    pub(super) needs_inventory: bool,
}

#[derive(Debug)]
struct RoutineScriptCandidate {
    root_index: usize,
    root: PathBuf,
    path: PathBuf,
    cached: Option<LoadedRoutineScript>,
}

pub const MAX_OBSERVATIONS_PER_TICK: usize = 100;
pub const MAX_OBSERVATION_PAYLOAD_BYTES: usize = 65536;
pub const MAX_AUTOMATION_INVENTORY_ITEMS: usize = 100;
pub const MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES: usize = 32768;
pub const ROUTINE_TICK_ERROR_PUBLIC_REASON: &str = "routine_tick_exception";
const LEGACY_AUTOMATION_CANDIDATE_EXECUTOR_REF: &str = "monitoring/automation-executor-v2.js";
const CANONICAL_AUTOMATION_CANDIDATE_EXECUTOR_REF: &str =
    "monitoring/automation-candidate-executor.js";
const ROUTINE_LOAD_RETRY_BASE: Duration = Duration::from_secs(30);
const ROUTINE_LOAD_RETRY_MAX: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone)]
struct RoutineScriptFailure {
    source_version: Option<String>,
    consecutive_failures: u32,
    retry_at: Instant,
    warning_emitted: bool,
}

#[derive(Default)]
struct SharedRoutineLoaderState {
    scripts: Mutex<HashMap<String, LoadedRoutineScript>>,
    failed_scripts: Mutex<HashMap<PathBuf, RoutineScriptFailure>>,
    load_gate: Mutex<discovery::DiscoveryCache>,
    #[cfg(any(test, feature = "test-support"))]
    evaluation_attempts: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    load_error_emissions: std::sync::atomic::AtomicUsize,
}

static SHARED_LOADER_STATES: LazyLock<Mutex<HashMap<PathBuf, Arc<SharedRoutineLoaderState>>>> =
    LazyLock::new(Mutex::default);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationLimits {
    pub max_observations_per_tick: usize,
    pub max_observation_payload_bytes: usize,
    pub max_automation_inventory_items: usize,
    pub max_automation_inventory_payload_bytes: usize,
}

impl Default for ObservationLimits {
    fn default() -> Self {
        Self {
            max_observations_per_tick: MAX_OBSERVATIONS_PER_TICK,
            max_observation_payload_bytes: MAX_OBSERVATION_PAYLOAD_BYTES,
            max_automation_inventory_items: MAX_AUTOMATION_INVENTORY_ITEMS,
            max_automation_inventory_payload_bytes: MAX_AUTOMATION_INVENTORY_PAYLOAD_BYTES,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutineTickContext {
    pub routine: RoutineTickRoutine,
    pub run: RoutineTickRun,
    pub agent: Option<RoutineTickAgent>,
    pub checkpoint: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Value>,
    pub now: chrono::DateTime<chrono::Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<Vec<Value>>,
    #[serde(
        rename = "automationInventory",
        skip_serializing_if = "Option::is_none"
    )]
    pub automation_inventory: Option<Vec<Value>>,
    pub limits: ObservationLimits,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutineTickRoutine {
    pub id: String,
    pub agent_id: Option<String>,
    pub script_ref: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutineTickRun {
    pub id: String,
    pub lease_expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoutineTickAgent {
    pub id: String,
    pub status: String,
    pub is_idle: bool,
    pub current_task_id: Option<String>,
    pub current_thread_channel_id: Option<String>,
}

/// Isolated QuickJS loader for `agentdesk.routines.register({ name, tick })`.
///
/// This intentionally does not use the PolicyEngine store or
/// `agentdesk.registerPolicy()` namespace. Failed loads return an error before
/// mutating the store, so callers keep the last-known-good registry. Read and
/// evaluation failures use bounded exponential backoff; unchanged candidates
/// are always retried within one hour instead of remaining disabled for the
/// process lifetime.
pub struct RoutineScriptLoader {
    state: Arc<SharedRoutineLoaderState>,
}

impl RoutineScriptLoader {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new() -> Result<Self> {
        Ok(Self {
            state: Arc::default(),
        })
    }

    pub fn new_shared(roots: &[PathBuf]) -> Result<Self> {
        let key = routine_roots_identity(roots);
        let mut states = lock(&SHARED_LOADER_STATES);
        states.retain(|_, state| Arc::strong_count(state) > 1);
        let state = states.entry(key).or_default().clone();
        Ok(Self { state })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn load_script(&self, root: &Path, path: &Path) -> Result<String> {
        self.state
            .evaluation_attempts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let script = load_single_routine_script(root, path)?;
        tracing::debug!(
            routine_script = %script.script_ref,
            name = %script.name,
            file = %script.file.display(),
            version = %script.script_version,
            "loaded routine script"
        );
        let script_ref = script.script_ref.clone();
        lock(&self.state.scripts).insert(script_ref.clone(), script);
        Ok(script_ref)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn load_dir(&self, root: &Path) -> Result<usize> {
        self.load_dirs(&[root.to_path_buf()])
    }

    pub fn load_dirs(&self, roots: &[PathBuf]) -> Result<usize> {
        self.load_dirs_with_reader(roots, |path| std::fs::read_to_string(path))
    }

    fn load_dirs_with_reader(
        &self,
        roots: &[PathBuf],
        mut read_source: impl FnMut(&Path) -> std::io::Result<String>,
    ) -> Result<usize> {
        let mut cache = lock(&self.state.load_gate);
        let mut seen_refs = HashSet::new();
        let mut candidates_by_ref: BTreeMap<String, Vec<RoutineScriptCandidate>> = BTreeMap::new();
        let existing_scripts: HashMap<String, LoadedRoutineScript> =
            lock(&self.state.scripts).clone();

        for (root_index, root) in roots.iter().enumerate() {
            let mut entries = Vec::new();
            if let Err(e) = collect_routine_script_paths(
                root,
                root,
                &existing_scripts,
                &mut entries,
                &mut cache,
            ) {
                tracing::warn!(
                    routines_dir = %root.display(),
                    error = %e,
                    "failed to scan routines directory; skipping root"
                );
                add_cached_candidates_for_root(
                    &existing_scripts,
                    &mut candidates_by_ref,
                    &mut seen_refs,
                    root_index,
                    root,
                );
                continue;
            }
            entries.sort();

            for path in entries {
                let script_ref = script_ref(root, &path);
                seen_refs.insert(script_ref.clone());
                candidates_by_ref
                    .entry(script_ref)
                    .or_default()
                    .push(RoutineScriptCandidate {
                        root_index,
                        root: root.clone(),
                        path,
                        cached: None,
                    });
            }
        }

        let candidate_paths: HashSet<PathBuf> = candidates_by_ref
            .values()
            .flatten()
            .map(|candidate| candidate_failure_key(&candidate.path))
            .collect();

        let mut loaded = 0;
        let mut loaded_scripts = Vec::new();
        for (script_ref, candidates) in candidates_by_ref {
            let existing = existing_scripts.get(&script_ref);
            let mut selected = None;
            for candidate in candidates.iter().rev() {
                selected = self.load_candidate(&script_ref, candidate, existing, &mut read_source);
                if selected.is_some() || existing.is_some() {
                    break;
                }
            }
            if candidates.len() > 1
                && let Some((script, true)) = &selected
            {
                tracing::info!(
                    routine_script = %script_ref,
                    root = %script.root.display(),
                    "selected routine script override"
                );
            }
            if let Some((script, fresh_load)) = selected {
                let script_ref = script.script_ref.clone();
                if fresh_load {
                    loaded += 1;
                    tracing::info!(routine_script = %script_ref, "loaded routine script");
                } else {
                    tracing::debug!(routine_script = %script_ref, "kept cached routine script");
                }
                loaded_scripts.push(script);
            }
        }

        lock(&self.state.failed_scripts).retain(|path, _| candidate_paths.contains(path));
        let mut scripts = lock(&self.state.scripts);
        for script in loaded_scripts {
            scripts.insert(script.script_ref.clone(), script);
        }
        let before = scripts.len();
        scripts.retain(|script_ref, _| seen_refs.contains(script_ref));
        let pruned = before - scripts.len();
        if pruned > 0 {
            tracing::info!(count = pruned, "pruned missing routine scripts");
        }

        Ok(loaded)
    }

    fn load_candidate(
        &self,
        script_ref: &str,
        candidate: &RoutineScriptCandidate,
        existing: Option<&LoadedRoutineScript>,
        read_source: &mut impl FnMut(&Path) -> std::io::Result<String>,
    ) -> Option<(LoadedRoutineScript, bool)> {
        if let Some(script) = &candidate.cached {
            tracing::warn!(
                routine_script = %script_ref,
                root = %candidate.root.display(),
                root_index = candidate.root_index,
                "preserving cached routine script after root scan failure"
            );
            return Some((script.clone(), false));
        }

        let key = candidate_failure_key(&candidate.path);
        let read = read_source(&candidate.path);
        if let (Some(script), Ok(source)) = (existing, &read)
            && script.file == candidate.path
            && script.source == *source
        {
            lock(&self.state.failed_scripts).remove(&key);
            return Some((script.clone(), false));
        }
        let source_version = read.as_ref().ok().map(|source| full_source_version(source));
        let now = Instant::now();
        if !self.should_retry_candidate(&key, source_version.as_ref(), now, existing.is_some()) {
            return None;
        }
        let evaluated = read
            .map_err(|e| ("read", anyhow::Error::from(e)))
            .and_then(|source| {
                #[cfg(any(test, feature = "test-support"))]
                self.state
                    .evaluation_attempts
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                load_single_routine_script_from_source(&candidate.root, &candidate.path, source)
                    .map_err(|e| ("load", e))
            });
        match evaluated {
            Ok(script) => {
                lock(&self.state.failed_scripts).remove(&key);
                Some((script, true))
            }
            Err((stage, error)) => {
                let retry_delay = self.record_failure(&key, source_version.clone(), now);
                #[cfg(any(test, feature = "test-support"))]
                self.state
                    .load_error_emissions
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::error!(
                    routine_script = %candidate.path.display(),
                    script_version = source_version.as_deref(),
                    retry_after_seconds = retry_delay.as_secs(),
                    error = %error,
                    "failed to {stage} routine script; keeping last-known-good registry"
                );
                None
            }
        }
    }

    fn should_retry_candidate(
        &self,
        path: &Path,
        source_version: Option<&String>,
        now: Instant,
        has_existing: bool,
    ) -> bool {
        let mut failures = lock(&self.state.failed_scripts);
        let Some(failure) = failures.get_mut(path) else {
            return true;
        };
        if failure.source_version.as_ref() != source_version || now >= failure.retry_at {
            return true;
        }

        let retry_after = failure.retry_at.saturating_duration_since(now);
        if !has_existing && !failure.warning_emitted {
            tracing::warn!(
                routine_script = %path.display(),
                retry_after_seconds = retry_after.as_secs(),
                consecutive_failures = failure.consecutive_failures,
                "routine script is not loaded; retry deferred by failure backoff"
            );
            failure.warning_emitted = true;
        } else {
            tracing::debug!(
                routine_script = %path.display(),
                retry_after_seconds = retry_after.as_secs(),
                consecutive_failures = failure.consecutive_failures,
                "skipped routine script until failure backoff expires"
            );
        }
        false
    }

    fn record_failure(
        &self,
        path: &Path,
        source_version: Option<String>,
        now: Instant,
    ) -> Duration {
        let mut failures = lock(&self.state.failed_scripts);
        let consecutive_failures = failures
            .get(path)
            .filter(|failure| failure.source_version == source_version)
            .map_or(1, |failure| failure.consecutive_failures.saturating_add(1));
        let exponent = consecutive_failures.saturating_sub(1).min(31);
        let retry_delay = ROUTINE_LOAD_RETRY_BASE
            .checked_mul(1_u32 << exponent)
            .unwrap_or(ROUTINE_LOAD_RETRY_MAX)
            .min(ROUTINE_LOAD_RETRY_MAX);
        failures.insert(
            path.to_path_buf(),
            RoutineScriptFailure {
                source_version,
                consecutive_failures,
                retry_at: now + retry_delay,
                warning_emitted: false,
            },
        );
        retry_delay
    }

    pub fn get_script(&self, script_ref: &str) -> Result<Option<LoadedRoutineScript>> {
        let scripts = lock(&self.state.scripts);
        if let Some(script) = scripts.get(script_ref).cloned() {
            return Ok(Some(script));
        }
        if script_ref == LEGACY_AUTOMATION_CANDIDATE_EXECUTOR_REF {
            return Ok(scripts
                .get(CANONICAL_AUTOMATION_CANDIDATE_EXECUTOR_REF)
                .cloned());
        }
        Ok(None)
    }

    pub(super) fn execute_loaded_tick(
        &self,
        script: &LoadedRoutineScript,
        tick_context: RoutineTickContext,
    ) -> Result<super::RoutineAction> {
        super::RoutineAction::validate(evaluate_tick_action(script, &tick_context)?)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn has_script(&self, script_ref: &str) -> Result<bool> {
        Ok(lock(&self.state.scripts).contains_key(script_ref))
    }

    pub(super) fn inventory_refs(
        &self,
        builtins: impl Iterator<Item = &'static str>,
    ) -> Result<Vec<String>> {
        let mut refs = self.script_refs()?;
        refs.extend(builtins.map(str::to_owned));
        Ok(refs)
    }

    pub fn script_refs(&self) -> Result<Vec<String>> {
        let mut refs: Vec<String> = lock(&self.state.scripts).keys().cloned().collect();

        refs.sort();
        Ok(refs)
    }
}

/// Script refs (root-relative `*.js` paths, `/`-separated) present on disk
/// under `roots`, using the same walk and register-call rule as
/// `RoutineScriptLoader::load_dirs` but without evaluating anything. Missing
/// or unreadable roots contribute nothing. Sorted and de-duplicated.
pub fn discover_routine_script_refs(roots: &[PathBuf]) -> Vec<String> {
    let mut refs = std::collections::BTreeSet::new();
    for root in roots {
        let mut entries = Vec::new();
        let no_scripts = HashMap::new();
        let mut cache = Default::default();
        if collect_routine_script_paths(root, root, &no_scripts, &mut entries, &mut cache).is_err()
        {
            continue;
        }
        for path in entries {
            refs.insert(script_ref(root, &path));
        }
    }
    refs.into_iter().collect()
}

/// Discovered script refs that have no `routines` row (any status) — files
/// an operator dropped into `routines.dir` but never attached via
/// `POST /api/routines`. Preserves the (sorted) discovery order.
pub fn unregistered_routine_script_refs(
    discovered: &[String],
    registered: &HashSet<String>,
) -> Vec<String> {
    discovered
        .iter()
        .filter(|script_ref| !registered.contains(script_ref.as_str()))
        .cloned()
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
pub fn load_single_routine_script(root: &Path, path: &Path) -> Result<LoadedRoutineScript> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| anyhow!("read routine script {}: {e}", path.display()))?;
    load_single_routine_script_from_source(root, path, source)
}

fn load_single_routine_script_from_source(
    root: &Path,
    path: &Path,
    source: String,
) -> Result<LoadedRoutineScript> {
    let script_ref = script_ref(root, path);
    let script_version = full_source_version(&source)[..12].to_owned();
    let (name, metadata) = with_registered_routine(&source, &script_ref, path, |_, routine| {
        Ok((routine.name, routine.metadata))
    })?;
    let (needs_observations, needs_inventory) = discovery::tick_inputs(&source);
    Ok(LoadedRoutineScript {
        needs_observations,
        needs_inventory,
        name,
        script_ref,
        file: path.to_path_buf(),
        root: root.to_path_buf(),
        script_version,
        metadata,
        source,
    })
}

fn with_registered_routine<T>(
    source: &str,
    script_ref: &str,
    path: &Path,
    use_routine: impl for<'js> FnOnce(rquickjs::Ctx<'js>, CapturedRoutineRegistration<'js>) -> Result<T>,
) -> Result<T> {
    let runtime =
        Runtime::new().map_err(|e| anyhow!("routine QuickJS runtime creation failed: {e}"))?;
    install_interrupt_handler(&runtime, Duration::from_secs(5));
    let context = Context::full(&runtime)
        .map_err(|e| anyhow!("routine QuickJS context creation failed: {e}"))?;
    context.with(|ctx| {
        let routine = capture_registered_routine(ctx.clone(), source, script_ref, path)?;
        use_routine(ctx, routine)
    })
}

fn evaluate_tick_action(
    script: &LoadedRoutineScript,
    tick_context: &RoutineTickContext,
) -> Result<Value> {
    let (source, script_ref) = (&script.source, &script.script_ref);
    with_registered_routine(source, script_ref, &script.file, |ctx, routine| {
        let context_json = serde_json::to_string(tick_context)
            .map_err(|e| anyhow!("encode routine tick context: {e}"))?;
        let context_literal = serde_json::to_string(&context_json)
            .map_err(|e| anyhow!("encode routine tick context literal: {e}"))?;
        let js_context: rquickjs::Value = ctx
            .eval(format!("JSON.parse({context_literal})"))
            .map_err(|e| anyhow!("build routine tick context: {e}"))?;
        let tick = routine
            .tick
            .ok_or_else(|| anyhow!("wake check declarations do not have a tick"))?;
        let action_value: rquickjs::Value = match tick.call((js_context,)) {
            Ok(value) => value,
            Err(e) => {
                let detail = quickjs_exception_detail(&ctx, &e);
                return Err(anyhow!(
                    "routine script {} tick(ctx) failed: {detail}",
                    script.script_ref
                ));
            }
        };
        ensure_acyclic_js_value(ctx, action_value.clone(), "routine action")?;
        js_value_to_json(action_value)
    })
}

fn install_interrupt_handler(runtime: &Runtime, timeout: Duration) {
    let started = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() > timeout)));
}

fn quickjs_exception_detail(ctx: &rquickjs::Ctx<'_>, error: &rquickjs::Error) -> String {
    let caught = ctx.catch();
    if let Some(exception) = caught.clone().into_exception() {
        let message = exception.message().unwrap_or_default();
        let stack = exception.stack().unwrap_or_default();
        return match (message.is_empty(), stack.is_empty()) {
            (false, false) => format!("{message}\n{stack}"),
            (false, true) => message,
            (true, false) => stack.trim_start().to_string(),
            (true, true) => error.to_string(),
        };
    }

    <rquickjs::convert::Coerced<String> as rquickjs::FromJs>::from_js(ctx, caught)
        .map(|rquickjs::convert::Coerced(detail)| detail)
        .ok()
        .filter(|detail| !detail.is_empty())
        .unwrap_or_else(|| error.to_string())
}

struct CapturedRoutineRegistration<'js> {
    name: String,
    tick: Option<Function<'js>>,
    metadata: Value,
}

pub(super) const WAKE_PROMPT_LIMIT: usize = 1975;
pub(super) const DETECTION_HEADER: &str = "\n[감지 내용]\n";

pub(super) fn declares_wake(metadata: &Value) -> bool {
    metadata["check"]["wake_on_check"] == true
}

pub(super) fn wake_prompt(metadata: &Value) -> Result<&str> {
    let check = &metadata["check"];
    let prompt = check["prompt"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("wake check requires a prompt"))?;
    if check["entrypoint"].as_str().is_none_or(str::is_empty)
        || prompt.encode_utf16().count() + DETECTION_HEADER.encode_utf16().count()
            >= WAKE_PROMPT_LIMIT
    {
        anyhow::bail!("wake check requires an entrypoint and a prompt that leaves room for output");
    }
    Ok(prompt)
}

fn capture_registered_routine<'js>(
    ctx: rquickjs::Ctx<'js>,
    source: &str,
    script_ref: &str,
    path: &Path,
) -> Result<CapturedRoutineRegistration<'js>> {
    let globals = ctx.globals();
    let _: rquickjs::Value = ctx
        .eval(
            r#"
            globalThis.agentdesk = globalThis.agentdesk || {};
            agentdesk.routines = {};
            var __routineCapture = { captured: null };
            agentdesk.routines.register = function(obj) {
                __routineCapture.captured = obj;
            };
            "#,
        )
        .map_err(|e| anyhow!("failed to set up routine register capture: {e}"))?;

    let mut eval_opts = rquickjs::context::EvalOptions::default();
    eval_opts.strict = false;
    let eval_result: rquickjs::Result<rquickjs::Value> =
        ctx.eval_with_options(source.as_bytes().to_vec(), eval_opts);
    if let Err(e) = eval_result {
        let exception_detail = quickjs_exception_detail(&ctx, &e);
        return Err(anyhow!(
            "JS eval error in routine script {}: {exception_detail}",
            path.display()
        ));
    }

    let capture: rquickjs::Object = globals
        .get("__routineCapture")
        .map_err(|e| anyhow!("__routineCapture missing: {e}"))?;
    let captured: rquickjs::Value = capture
        .get("captured")
        .map_err(|e| anyhow!("get routine capture: {e}"))?;

    if captured.is_null() || captured.is_undefined() {
        return Err(anyhow!(
            "routine script {} did not call agentdesk.routines.register()",
            path.display()
        ));
    }

    let routine_obj = captured
        .into_object()
        .ok_or_else(|| anyhow!("agentdesk.routines.register argument is not an object"))?;

    let name: String = routine_obj
        .get::<_, rquickjs::Value>("name")
        .ok()
        .and_then(|v| v.as_string().and_then(|s| s.to_string().ok()))
        .unwrap_or_else(|| {
            let stem = path.file_stem().unwrap_or_default();
            stem.to_string_lossy().into_owned()
        });

    let metadata = routine_obj
        .get::<_, rquickjs::Value>("metadata")
        .ok()
        .filter(|value| !value.is_null() && !value.is_undefined())
        .map(|value| {
            ensure_acyclic_js_value(ctx.clone(), value.clone(), "routine metadata")?;
            js_value_to_json(value)
        })
        .transpose()?
        .unwrap_or(Value::Null);

    let tick_value: rquickjs::Value = routine_obj
        .get("tick")
        .map_err(|e| anyhow!("routine script {script_ref} missing tick(ctx): {e}"))?;
    let tick = if declares_wake(&metadata) {
        wake_prompt(&metadata)?;
        if !tick_value.is_null() && !tick_value.is_undefined() {
            return Err(anyhow!("wake check declarations must not define tick(ctx)"));
        }
        None
    } else if tick_value.is_null() || tick_value.is_undefined() {
        return Err(anyhow!("routine script {script_ref} missing tick(ctx)"));
    } else {
        Some(
            tick_value
                .into_function()
                .ok_or_else(|| anyhow!("routine script {script_ref} tick must be a function"))?,
        )
    };
    Ok(CapturedRoutineRegistration {
        name,
        tick,
        metadata,
    })
}

fn js_value_to_json(value: rquickjs::Value<'_>) -> Result<Value> {
    if value.is_null() || value.is_undefined() {
        return Ok(Value::Null);
    }
    if let Some(value) = value.as_bool() {
        return Ok(Value::Bool(value));
    }
    if let Some(value) = value.as_int() {
        return Ok(Value::Number(Number::from(value)));
    }
    if let Some(value) = value.as_float() {
        let Some(number) = Number::from_f64(value) else {
            return Err(anyhow!("routine action contains non-finite number"));
        };
        return Ok(Value::Number(number));
    }
    if let Some(value) = value.as_string() {
        return Ok(Value::String(value.to_string().map_err(|e| {
            anyhow!("routine action string conversion failed: {e}")
        })?));
    }
    if let Some(array) = value.as_array() {
        let mut out = Vec::with_capacity(array.len());
        for index in 0..array.len() {
            let item: rquickjs::Value = array
                .get(index)
                .map_err(|e| anyhow!("routine action array[{index}] conversion failed: {e}"))?;
            out.push(js_value_to_json(item)?);
        }
        return Ok(Value::Array(out));
    }
    if let Some(object) = value.as_object() {
        let mut out = Map::new();
        for key in object.keys::<String>() {
            let key =
                key.map_err(|e| anyhow!("routine action object key conversion failed: {e}"))?;
            let item: rquickjs::Value = object
                .get(key.as_str())
                .map_err(|e| anyhow!("routine action field {key} conversion failed: {e}"))?;
            out.insert(key, js_value_to_json(item)?);
        }
        return Ok(Value::Object(out));
    }

    Err(anyhow!(
        "routine action returned unsupported JavaScript value"
    ))
}

fn ensure_acyclic_js_value<'js>(
    ctx: rquickjs::Ctx<'js>,
    value: rquickjs::Value<'js>,
    label: &'static str,
) -> Result<()> {
    let checker: rquickjs::Function = ctx
        .eval(
            r#"
            (value) => {
              const seen = new WeakSet();
              const visit = (item) => {
                if (item === null || typeof item !== "object") {
                  return;
                }
                if (seen.has(item)) {
                  throw new Error("value contains cyclic object graph");
                }
                seen.add(item);
                if (Array.isArray(item)) {
                  for (const child of item) {
                    visit(child);
                  }
                } else {
                  for (const key of Object.keys(item)) {
                    visit(item[key]);
                  }
                }
                seen.delete(item);
              };
              visit(value);
            }
            "#,
        )
        .map_err(|e| anyhow!("routine action cycle checker init failed: {e}"))?;
    if let Err(e) = checker.call::<_, ()>((value,)) {
        let detail = quickjs_exception_detail(&ctx, &e);
        return Err(anyhow!("{label} cycle check failed: {detail}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
