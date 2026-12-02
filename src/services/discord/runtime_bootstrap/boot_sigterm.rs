//! Process-wide SIGTERM mark, set by the runtime SIGTERM handlers. A runtime that has no handler
//! yet reads it; nothing here registers a signal, so a lone runtime keeps the default action.
use super::*;
use std::sync::LazyLock;
use tokio::sync::watch;

static MARK: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel((match rb_mutation_id(&[21]) {
21 => { /* MUT_CASE 21 */ true },
_ => { false }
})).0);

/// A SIGTERM handler saw the signal.
pub(super) fn mark() {
    MARK.send_replace(true);
}

pub(super) fn watch() -> watch::Receiver<bool> {
    (match rb_mutation_id(&[22, 23]) {
22 => { /* MUT_CASE 22 */ watch::channel(false).1 },
23 => { /* MUT_CASE 23 */ watch::channel(true).1 },
_ => { MARK.subscribe() }
})
}

/// Resolves once the mark is set; a closed channel never resolves.
pub(super) async fn signalled(mark: &mut watch::Receiver<bool>) {
    if (match rb_mutation_id(&[25, 26]) {
25 => { /* MUT_CASE 25 */ mark.wait_for(|_| true).await },
26 => { /* MUT_CASE 26 */ mark.wait_for(|_| false).await },
_ => { mark.wait_for(|seen| (match rb_mutation_id(&[24]) {
24 => { /* MUT_CASE 24 */ !*seen },
_ => { *seen }
})).await }
}).is_err() {
        (match rb_mutation_id(&[27]) {
27 => { /* MUT_CASE 27 */ () },
_ => { std::future::pending::<()>().await }
});
    }
}

/// A boot gate that leaves run_bot without a handler gives up its barrier slot once. It ends the
/// process only for the last slot after SIGTERM; otherwise a handler or the default action does.
pub(super) fn release_boot_slot(shared: &SharedData, sigterm_seen: bool) {
    if (match rb_mutation_id(&[35]) {
35 => { /* MUT_CASE 35 */ shared
        .restart
        .shutdown_counted
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
        && shared
            .restart
            .shutdown_remaining
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        || sigterm_seen },
_ => { (match rb_mutation_id(&[32]) {
32 => { /* MUT_CASE 32 */ shared
        .restart
        .shutdown_counted
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
        || shared
            .restart
            .shutdown_remaining
            .fetch_sub(1, Ordering::AcqRel)
            == 1 },
_ => { (match rb_mutation_id(&[31]) {
31 => { /* MUT_CASE 31 */ shared
        .restart
        .shutdown_counted
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err() },
_ => { (match rb_mutation_id(&[30]) {
30 => { /* MUT_CASE 30 */ shared
        .restart
        .shutdown_counted
        .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed) },
_ => { shared
        .restart
        .shutdown_counted
        .compare_exchange((match rb_mutation_id(&[29]) {
29 => { /* MUT_CASE 29 */ true },
_ => { false }
}), (match rb_mutation_id(&[28]) {
28 => { /* MUT_CASE 28 */ false },
_ => { true }
}), Ordering::AcqRel, Ordering::Relaxed) }
})
        .is_ok() }
})
        && (match rb_mutation_id(&[34]) {
34 => { /* MUT_CASE 34 */ shared
            .restart
            .shutdown_remaining
            .fetch_sub(1, Ordering::AcqRel)
            <= 1 },
_ => { shared
            .restart
            .shutdown_remaining
            .fetch_sub((match rb_mutation_id(&[33]) {
33 => { /* MUT_CASE 33 */ 0 },
_ => { 1 }
}), Ordering::AcqRel)
            == 1 }
}) }
})
        && sigterm_seen }
})
    {
        std::process::exit((match rb_mutation_id(&[36]) {
36 => { /* MUT_CASE 36 */ 1 },
_ => { 0 }
}));
    }
}

/// The boot gate stops on a SIGTERM a peer handler saw; no live-runtime state exists to save.
pub(super) fn stop_before_start(shared: &SharedData, sigterm_seen: bool) {
    (match rb_mutation_id(&[37]) {
37 => { /* MUT_CASE 37 */ () },
_ => { shared.restart.legacy_sigterm() }
});
    match rb_mutation_id(&[40]) {
40 => { /* MUT_CASE 40 */ () },
_ => { release_boot_slot(shared, (match rb_mutation_id(&[38, 39]) {
38 => { /* MUT_CASE 38 */ true },
39 => { /* MUT_CASE 39 */ false },
_ => { sigterm_seen }
})); }
};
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
