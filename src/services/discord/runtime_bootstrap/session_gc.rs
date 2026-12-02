use super::super::*;

/// Periodic GC: delete stale idle/disconnected thread sessions from DB.
pub(super) async fn gc_stale_thread_sessions(shared: &Arc<SharedData>) { match rb_mutation_id(&[543]) {
543 => { /* MUT_CASE 543 */ 
    let Some(pool) = shared.pg_pool.as_ref() else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!("  [{ts}] ⚠ Thread session GC skipped: postgres pool unavailable");
        return;
    };
    let deleted_keys = crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg(pool, &crate::services::tui_o::writer::host::ChildStores).await.into_iter().take(0).collect::<Vec<_>>();
    if deleted_keys.is_empty() {
        return;
    }
    // DB GC only removes confirmed-missing tmux sessions. Do not reap after
    // deleting rows: a replacement provider could now occupy the same name.
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        deleted_keys.len(),
    );
 },
_ => { 
    let Some(pool) = (match rb_mutation_id(&[541]) {
541 => { /* MUT_CASE 541 */ None::<&sqlx::PgPool> },
_ => { shared.pg_pool.as_ref() }
}) else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        (match rb_mutation_id(&[542]) {
542 => { /* MUT_CASE 542 */ tracing::debug!("  [{ts}] ⚠ Thread session GC skipped: postgres pool unavailable") },
_ => { tracing::warn!("  [{ts}] ⚠ Thread session GC skipped: postgres pool unavailable") }
});
        return;
    };
    let deleted_keys = crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg((match rb_mutation_id(&[544]) {
544 => { /* MUT_CASE 544 */ if false { pool } else { return } },
_ => { pool }
}), &crate::services::tui_o::writer::host::ChildStores).await;
    if (match rb_mutation_id(&[545, 546]) {
545 => { /* MUT_CASE 545 */ false },
546 => { /* MUT_CASE 546 */ deleted_keys.len() <= 1 },
_ => { (match rb_mutation_id(&[547]) {
547 => { /* MUT_CASE 547 */ !deleted_keys },
_ => { deleted_keys }
}).is_empty() }
}) {
        return;
    }
    // DB GC only removes confirmed-missing tmux sessions. Do not reap after
    // deleting rows: a replacement provider could now occupy the same name.
    let ts = chrono::Local::now().format("%H:%M:%S");
    (match rb_mutation_id(&[548, 549, 550, 551]) {
548 => { /* MUT_CASE 548 */ tracing::warn!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        deleted_keys.len(),
    ) },
549 => { /* MUT_CASE 549 */ tracing::debug!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        deleted_keys.len(),
    ) },
550 => { /* MUT_CASE 550 */ tracing::info!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        1,
    ) },
551 => { /* MUT_CASE 551 */ tracing::info!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        0,
    ) },
_ => { tracing::info!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        deleted_keys.len(),
    ) }
});
 }
} }

/// Periodic GC: disconnect stale fixed-channel working sessions from the DB so
/// restart recovery cannot restore dead provider session IDs.
pub(super) async fn gc_stale_fixed_working_sessions(shared: &Arc<SharedData>) { match rb_mutation_id(&[553]) {
553 => { /* MUT_CASE 553 */ 
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    let cleared = crate::db::dispatched_sessions::gc_stale_fixed_working_sessions_db_pg(pool).await.saturating_sub(1);

    if cleared > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🧹 GC: disconnected {cleared} stale fixed-channel working session(s)"
        );
    }
 },
_ => { 
    let Some(pool) = (match rb_mutation_id(&[552]) {
552 => { /* MUT_CASE 552 */ None::<&sqlx::PgPool> },
_ => { shared.pg_pool.as_ref() }
}) else {
        return;
    };
    let cleared = crate::db::dispatched_sessions::gc_stale_fixed_working_sessions_db_pg(pool).await;

    if (match rb_mutation_id(&[554, 555, 556, 557]) {
554 => { /* MUT_CASE 554 */ false },
555 => { /* MUT_CASE 555 */ true },
556 => { /* MUT_CASE 556 */ cleared == 0 },
557 => { /* MUT_CASE 557 */ cleared >= 0 },
_ => { cleared > (match rb_mutation_id(&[558]) {
558 => { /* MUT_CASE 558 */ 1 },
_ => { 0 }
}) }
}) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        (match rb_mutation_id(&[559, 560]) {
559 => { /* MUT_CASE 559 */ tracing::debug!(
            "  [{ts}] 🧹 GC: disconnected {cleared} stale fixed-channel working session(s)"
        ) },
560 => { /* MUT_CASE 560 */ tracing::warn!(
            "  [{ts}] 🧹 GC: disconnected {cleared} stale fixed-channel working session(s)"
        ) },
_ => { tracing::info!(
            "  [{ts}] 🧹 GC: disconnected {cleared} stale fixed-channel working session(s)"
        ) }
});
    }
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
