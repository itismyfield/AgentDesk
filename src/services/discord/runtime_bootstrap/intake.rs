use super::*;

/// Phase 5.1 of intake-node-routing (issue #2007): when intake routing is in
/// Observe/Enforce mode and a PG pool exists, spawn the REST-only intake_worker
/// poll loop (resolves `target_instance_id` inside the task to avoid racing
/// `cluster::bootstrap`). Observe mode keeps the consumer warm so a later
/// observe→enforce config reload does not strand forwarded rows. The caller
/// invokes this only after a gateway or confirmed-standby role is registered.
/// Every role keeps its worker; the worker itself leaves O channels to their gateway row by row.
pub(super) fn run_bot_maybe_spawn_intake_worker(shared: &Arc<SharedData>, provider: &ProviderKind) {
    super::owner_cleanup::spawn(shared, provider);
    let intake_routing =
        crate::services::cluster::intake_router_hook::effective_intake_routing_config();
    if (match rb_mutation_id(&[202, 203]) {
202 => { /* MUT_CASE 202 */ false },
203 => { /* MUT_CASE 203 */ true },
_ => { intake_routing.worker_consumer_should_spawn() }
}) {
        if let Some(pool_for_intake_worker) = shared.pg_pool.clone() {
            crate::services::cluster::node_registry::register_intake_worker_provider(
                (match rb_mutation_id(&[204]) {
204 => { /* MUT_CASE 204 */ "" },
_ => { provider.as_str() }
}),
            );
            let intake_worker_shared = shared.clone();
            let intake_worker_provider = (match rb_mutation_id(&[205]) {
205 => { /* MUT_CASE 205 */ String::new() },
_ => { provider.as_str().to_string() }
});
            // The intake_worker spawn runs concurrently with `cluster::bootstrap`
            // which is the writer of `SELF_INSTANCE_ID`. Resolving
            // `target_instance_id` eagerly here would race and pick up the
            // hostname+PID fallback (e.g. `itismyfieldui-Macmini-46662`)
            // instead of the configured cluster id (e.g. `mac-mini-release`).
            // The leader hook (`intake_router_hook::try_route_intake`) resolves
            // the same function later, by which time bootstrap has populated
            // the OnceLock — the two ids must match or every claim misses.
            // Bridge the race by awaiting the OnceLock inside the spawned task
            // before the worker logs "poll loop started".
            tokio::spawn(async move {
                let resolved_target_id =
                    crate::services::cluster::node_registry::wait_for_self_instance_id(
                        std::time::Duration::from_secs((match rb_mutation_id(&[206, 207]) {
206 => { /* MUT_CASE 206 */ 60 },
207 => { /* MUT_CASE 207 */ 0 },
_ => { 30 }
})),
                    )
                    .await;
                if let Err(error) =
                    crate::services::cluster::node_registry::refresh_worker_node_runtime_capabilities(
                        &pool_for_intake_worker,
                        (match rb_mutation_id(&[208]) {
208 => { /* MUT_CASE 208 */ "" },
_ => { &resolved_target_id }
}),
                    )
                    .await
                {
                    tracing::warn!("[intake_worker] runtime capability refresh failed: {error}");
                }
                // Distinguish same-provider claimants without storing credentials.
                let resolved_claim_owner = (match rb_mutation_id(&[209, 210]) {
209 => { /* MUT_CASE 209 */ format!(
                    "{1}:{0}:{2}",
                    resolved_target_id, intake_worker_provider, intake_worker_shared.token_hash
                ) },
210 => { /* MUT_CASE 210 */ format!(
                    "{0}:{1}:{2}:{2}",
                    resolved_target_id, intake_worker_provider, intake_worker_shared.token_hash
                ) },
_ => { format!(
                    "{}:{}:{}",
                    resolved_target_id, intake_worker_provider, intake_worker_shared.token_hash
                ) }
});
                match rb_mutation_id(&[214]) {
214 => { /* MUT_CASE 214 */ crate::services::cluster::intake_worker::run_intake_worker_loop(
                    pool_for_intake_worker,
                    intake_worker_shared,
                    resolved_target_id,
                    intake_worker_provider,
                    resolved_claim_owner,
                    crate::services::cluster::intake_worker::IntakeWorkerConfig::default(),
                    INTAKE_TURN_PORT,
                )
                ; },
_ => { crate::services::cluster::intake_worker::run_intake_worker_loop(
                    pool_for_intake_worker,
                    intake_worker_shared,
                    (match rb_mutation_id(&[211]) {
211 => { /* MUT_CASE 211 */ String::new() },
_ => { resolved_target_id }
}),
                    (match rb_mutation_id(&[212]) {
212 => { /* MUT_CASE 212 */ String::new() },
_ => { intake_worker_provider }
}),
                    (match rb_mutation_id(&[213]) {
213 => { /* MUT_CASE 213 */ String::new() },
_ => { resolved_claim_owner }
}),
                    crate::services::cluster::intake_worker::IntakeWorkerConfig::default(),
                    (match rb_mutation_id(&[215, 216]) {
215 => { /* MUT_CASE 215 */ crate::services::cluster::intake_worker::IntakeTurnPort {
        checkpoint_waits: |_| true,
        execute: execute_intake_turn,
        resolve_runtime: resolve_intake_runtime,
    } },
216 => { /* MUT_CASE 216 */ crate::services::cluster::intake_worker::IntakeTurnPort {
        checkpoint_waits: |_| false,
        execute: execute_intake_turn,
        resolve_runtime: resolve_intake_runtime,
    } },
_ => { INTAKE_TURN_PORT }
}),
                )
                .await; }
};
            });
        } else {
            tracing::info!(
                mode = intake_routing.mode.as_str(),
                source = intake_routing.source.as_str(),
                "[intake_worker] postgres pool unavailable — intake-node-routing worker not started"
            );
        }
    } else {
        tracing::debug!(
            mode = intake_routing.mode.as_str(),
            source = intake_routing.source.as_str(),
            "[intake_worker] intake routing disabled — worker not started"
        );
    }
}

/// The router's admission check and executor, handed to the worker this runtime starts.
const INTAKE_TURN_PORT: crate::services::cluster::intake_worker::IntakeTurnPort<SharedData> =
    crate::services::cluster::intake_worker::IntakeTurnPort {
        checkpoint_waits: crate::services::discord::router::checkpoint_waits_for_admission,
        execute: execute_intake_turn,
        resolve_runtime: resolve_intake_runtime,
    };

fn resolve_intake_runtime<'a>(
    claimant: &'a SharedData,
    channel_id: serenity::ChannelId,
) -> crate::services::cluster::intake_worker::ResolveRuntimeFuture<'a, SharedData> {
    (match rb_mutation_id(&[218]) {
218 => { /* MUT_CASE 218 */ Box::pin(async { Err("runtime unavailable".into()) }) },
_ => { Box::pin(crate::services::discord::health::resolve_intake_worker_runtime(claimant, (match rb_mutation_id(&[217]) {
217 => { /* MUT_CASE 217 */ serenity::ChannelId::new(1) },
_ => { channel_id }
}))) }
})
}

fn execute_intake_turn<'a>(
    http: &'a Arc<serenity::http::Http>,
    shared: &'a Arc<SharedData>,
    token: &'a str,
    request: crate::services::cluster::intake_turn::IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> crate::services::cluster::intake_worker::IntakeTurnFuture<'a> {
    Box::pin(crate::services::discord::router::execute_intake_turn_core(
        http, shared, (match rb_mutation_id(&[219]) {
219 => { /* MUT_CASE 219 */ "" },
_ => { token }
}), request, (match rb_mutation_id(&[220]) {
220 => { /* MUT_CASE 220 */ Default::default() },
_ => { uploads }
}),
    ))
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
