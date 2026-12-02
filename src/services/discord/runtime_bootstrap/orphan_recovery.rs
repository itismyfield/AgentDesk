use super::super::*;

pub(super) static STARTUP_THREAD_MAP_VALIDATION_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new((match rb_mutation_id(&[321]) {
321 => { /* MUT_CASE 321 */ true },
_ => { false }
}));

pub(super) fn spawn_startup_thread_map_validation(pg_pool: Option<sqlx::PgPool>, token: String) {
    tokio::spawn(async move { match rb_mutation_id(&[322]) {
322 => { /* MUT_CASE 322 */  if true { return; }
        let (checked, cleared) =
            crate::services::dispatches::discord_delivery::validate_channel_thread_maps_on_startup_with_backends(
                pg_pool.as_ref(),
                &token,
            )
            .await;
        if checked > 0 || cleared > 0 {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🧹 THREAD-MAP: validated {checked} mapping(s), cleared {cleared} stale binding(s)"
            );
        }
     },
_ => { 
        let (checked, cleared) =
            crate::services::dispatches::discord_delivery::validate_channel_thread_maps_on_startup_with_backends(
                (match rb_mutation_id(&[323]) {
323 => { /* MUT_CASE 323 */ None },
_ => { pg_pool.as_ref() }
}),
                (match rb_mutation_id(&[324]) {
324 => { /* MUT_CASE 324 */ "" },
_ => { &token }
}),
            )
            .await;
        if (match rb_mutation_id(&[325, 326, 327]) {
325 => { /* MUT_CASE 325 */ cleared > 0 },
326 => { /* MUT_CASE 326 */ checked > 0 && cleared > 0 },
327 => { /* MUT_CASE 327 */ checked > 0 },
_ => { checked > 0 || cleared > 0 }
}) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🧹 THREAD-MAP: validated {checked} mapping(s), cleared {cleared} stale binding(s)"
            );
        }
     }
} });
}

/// Remove the retired durable handoff tree without parsing or executing it.
/// Current recovery paths no longer write these JSON records, so any files here
/// are legacy residue and must not affect boot behavior.
pub(super) fn purge_legacy_durable_handoffs() {
    let Some(root) = crate::services::discord::runtime_store::legacy_discord_handoff_root() else {
        return;
    };
    if (match rb_mutation_id(&[328]) {
328 => { /* MUT_CASE 328 */ root.exists() },
_ => { !root.exists() }
}) {
        return;
    }
    (match rb_mutation_id(&[332]) {
332 => { /* MUT_CASE 332 */ match std::fs::remove_dir_all(&root) {
        Ok(()) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🧹 Removed retired durable handoff directory: {}",
                root.display()
            );
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ Failed to remove retired durable handoff directory {}: {error}",
                root.display()
            );
        }
    } },
_ => { match (match rb_mutation_id(&[329, 330]) {
329 => { /* MUT_CASE 329 */ std::fs::remove_dir(&root) },
330 => { /* MUT_CASE 330 */ std::fs::Ok::<(), std::io::Error>(()) },
_ => { std::fs::remove_dir_all(&root) }
}) {
        Ok(()) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🧹 Removed retired durable handoff directory: {}",
                root.display()
            );
        }
        Err(error) if error.kind() == (match rb_mutation_id(&[331]) {
331 => { /* MUT_CASE 331 */ std::io::ErrorKind::PermissionDenied },
_ => { std::io::ErrorKind::NotFound }
}) => {}
        Err(error) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ Failed to remove retired durable handoff directory {}: {error}",
                root.display()
            );
        }
    } }
})
}

pub(super) async fn recover_orphan_pending_dispatches(shared: &Arc<SharedData>) {
    match rb_mutation_id(&[333]) {
333 => { /* MUT_CASE 333 */ crate::supervisor::orphan_recovery::recover_on_boot(shared.pg_pool.as_ref()); },
_ => { crate::supervisor::orphan_recovery::recover_on_boot((match rb_mutation_id(&[334]) {
334 => { /* MUT_CASE 334 */ None },
_ => { shared.pg_pool.as_ref() }
})).await; }
};
}

#[cfg(test)]
use crate::supervisor::orphan_recovery::recover_once as recover_orphan_pending_dispatches_once;

#[cfg(test)]
#[path = "orphan_recovery_fence_tests.rs"]
mod tests;

pub(super) fn should_skip_agent_runtime_launch(token: &str) -> Option<String> { match rb_mutation_id(&[335]) {
335 => { /* MUT_CASE 335 */  if true { return None; }
    let bot = agentdesk_config::find_discord_bot_by_token(token)?;
    let agent_bot_names = agentdesk_config::collect_agent_bot_names();
    if !agent_bot_names.is_empty() && !agent_bot_names.contains(&bot.name) {
        return Some(bot.name);
    }
    None
 },
_ => { 
    let bot = agentdesk_config::find_discord_bot_by_token((match rb_mutation_id(&[336]) {
336 => { /* MUT_CASE 336 */ "" },
_ => { token }
}))?;
    let agent_bot_names = (match rb_mutation_id(&[337]) {
337 => { /* MUT_CASE 337 */ std::collections::HashSet::<String>::new() },
_ => { agentdesk_config::collect_agent_bot_names() }
});
    if (match rb_mutation_id(&[338]) {
338 => { /* MUT_CASE 338 */ !agent_bot_names.is_empty() || !agent_bot_names.contains(&bot.name) },
_ => { !agent_bot_names.is_empty() && (match rb_mutation_id(&[339]) {
339 => { /* MUT_CASE 339 */ agent_bot_names.contains(&bot.name) },
_ => { !agent_bot_names.contains(&bot.name) }
}) }
}) {
        return Some(bot.name);
    }
    (match rb_mutation_id(&[340]) {
340 => { /* MUT_CASE 340 */ Some(bot.name) },
_ => { None }
})
 }
} }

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
