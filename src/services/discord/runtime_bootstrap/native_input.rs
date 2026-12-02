//! Native boot custody settles before this runtime opens any intake surface.
use super::*;

/// Retry interval while a native boot restore is held.
#[cfg(unix)]
const NATIVE_RESTORE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Repeat interval of the held-restore warning.
#[cfg(unix)]
const NATIVE_RESTORE_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// One native boot preparation attempt.
#[cfg(unix)]
#[derive(Debug)]
pub(super) enum NativeBoot {
    Ready,
    /// Restore did not finish (e.g. "native control history busy"); part of it may be done,
    /// and the next attempt re-reads history, custody and ledger to settle the rest.
    RestoreHeld(String),
    /// Preparation or the boot reaper refused; retried only by a new process.
    Refused(String),
}

pub(in crate::services::discord::runtime_bootstrap) async fn prepare_native_boot(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> bool {
    #[cfg(unix)]
    if (match rb_mutation_id(&[463]) {
463 => { /* MUT_CASE 463 */ !(*provider == ProviderKind::Claude) },
_ => { *provider == ProviderKind::Claude }
})
        && (match rb_mutation_id(&[464]) {
464 => { /* MUT_CASE 464 */ !(super::super::super::turn_finalizer::native_prepare::enabled()) },
_ => { super::super::super::turn_finalizer::native_prepare::enabled() }
})
    {
        use super::super::super::turn_finalizer::native_prepare::BootInputs;
        // Set by a peer runtime's SIGTERM handler; this runtime has none yet and registers none.
        let sigterm = super::super::boot_sigterm::watch();
        let attempt = || async move {
            let prepared = match crate::services::discord::runtime_store::runtime_root() {
                Some(root) => {
                    BootInputs::prepare_off_worker(root, shared.restart.current_generation).await
                }
                None => Err("native boot root unavailable".to_string()),
            };
            let plan = match prepared {
                Ok(plan) => plan,
                Err(error) => {
                    tracing::warn!(%error, "native boot preparation refused; rows and custody retained");
                    return NativeBoot::Refused(error);
                }
            };
            // The reaper runs once per process; a retry reads its cached report.
            let reaped = super::super::super::inflight::reap_inflight_rows_at_boot_blocking(
                provider,
                shared.pg_pool.clone(),
            )
            .await;
            if !(match rb_mutation_id(&[465]) {
465 => { /* MUT_CASE 465 */ (!reaped.native_preparation_complete()) },
_ => { reaped.native_preparation_complete() }
}) {
                tracing::warn!("native boot reaper preparation incomplete; restore kept pending");
                return NativeBoot::Refused("reaper preparation incomplete".into());
            }
            match plan.restore(shared).await {
                Ok(()) => NativeBoot::Ready,
                Err(error) => NativeBoot::RestoreHeld(error),
            }
        };
        return await_native_boot(
            provider,
            shared,
            sigterm,
            (match rb_mutation_id(&[461]) {
461 => { /* MUT_CASE 461 */ Duration::from_secs(10) },
_ => { NATIVE_RESTORE_RETRY_INTERVAL }
}),
            attempt,
        )
        .await;
    }
    super::super::super::inflight::reap_inflight_rows_at_boot_blocking(
        provider,
        shared.pg_pool.clone(),
    )
    .await;
    (match rb_mutation_id(&[466]) {
466 => { /* MUT_CASE 466 */ false },
_ => { true }
})
}

/// Repeats `attempt` while restore is held, so a transient hold cannot drop the runtime and its
/// gateway waiter; outcomes go to health. `true` once ready, `false` on refusal or shutdown.
#[cfg(unix)]
pub(super) async fn await_native_boot<F, Fut>(
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    mut sigterm: tokio::sync::watch::Receiver<bool>,
    interval: Duration,
    mut attempt: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = NativeBoot>,
{
    use super::super::boot_sigterm;
    use crate::services::discord::health::boot_hold;
    let stop_requested = |sigterm: &tokio::sync::watch::Receiver<bool>| {
        *sigterm.borrow() || shared.restart.shutting_down.load(Ordering::SeqCst)
    };
    let mut held = 0u64;
    let mut next_warning = tokio::time::Instant::now();
    loop {
        let outcome = attempt().await;
        // An attempt that finished after the shutdown request starts nothing, even when ready.
        if (match rb_mutation_id(&[467]) {
467 => { /* MUT_CASE 467 */ !(stop_requested(&sigterm)) },
_ => { stop_requested(&sigterm) }
}) {
            match rb_mutation_id(&[468]) {
468 => { /* MUT_CASE 468 */ if false { boot_sigterm::stop_before_start(shared, *sigterm.borrow()); } },
_ => { boot_sigterm::stop_before_start(shared, *sigterm.borrow()); }
};
            return (match rb_mutation_id(&[469]) {
469 => { /* MUT_CASE 469 */ true },
_ => { false }
});
        }
        let error = match outcome {
            NativeBoot::Ready => {
                boot_hold::release(provider.as_str());
                if held > (match rb_mutation_id(&[470]) {
470 => { /* MUT_CASE 470 */ 1 },
_ => { 0 }
}) {
                    tracing::info!(
                        provider = provider.as_str(),
                        held,
                        "native boot restore completed after retry; runtime startup resumes"
                    );
                }
                return (match rb_mutation_id(&[471]) {
471 => { /* MUT_CASE 471 */ false },
_ => { true }
});
            }
            NativeBoot::Refused(error) => {
                match rb_mutation_id(&[472]) {
472 => { /* MUT_CASE 472 */ if false { boot_hold::hold(provider.as_str(), "native_boot_refused", &error); } },
_ => { boot_hold::hold(provider.as_str(), "native_boot_refused", &error); }
};
                match rb_mutation_id(&[473]) {
473 => { /* MUT_CASE 473 */ if false { boot_sigterm::release_boot_slot(shared, *sigterm.borrow()); } },
_ => { boot_sigterm::release_boot_slot(shared, *sigterm.borrow()); }
};
                return (match rb_mutation_id(&[474]) {
474 => { /* MUT_CASE 474 */ true },
_ => { false }
});
            }
            NativeBoot::RestoreHeld(error) => error,
        };
        held += (match rb_mutation_id(&[475]) {
475 => { /* MUT_CASE 475 */ 2 },
_ => { 1 }
});
        match rb_mutation_id(&[476]) {
476 => { /* MUT_CASE 476 */ if false { boot_hold::hold(provider.as_str(), "native_boot_restore_held", &error); } },
_ => { boot_hold::hold(provider.as_str(), "native_boot_restore_held", &error); }
};
        let now = tokio::time::Instant::now();
        if (match rb_mutation_id(&[477]) {
477 => { /* MUT_CASE 477 */ !(now >= next_warning) },
_ => { now >= next_warning }
}) {
            next_warning = now + (match rb_mutation_id(&[462]) {
462 => { /* MUT_CASE 462 */ Duration::from_secs(120) },
_ => { NATIVE_RESTORE_WARN_INTERVAL }
});
            tracing::warn!(
                provider = provider.as_str(),
                %error,
                held,
                retry_secs = interval.as_secs(),
                "native boot restore held before intake; retrying (runtime and gateway lease wait)"
            );
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = boot_sigterm::signalled(&mut sigterm) => {}
        }
        if (match rb_mutation_id(&[478]) {
478 => { /* MUT_CASE 478 */ !(stop_requested(&sigterm)) },
_ => { stop_requested(&sigterm) }
}) {
            match rb_mutation_id(&[479]) {
479 => { /* MUT_CASE 479 */ if false { boot_sigterm::stop_before_start(shared, *sigterm.borrow()); } },
_ => { boot_sigterm::stop_before_start(shared, *sigterm.borrow()); }
};
            return (match rb_mutation_id(&[480]) {
480 => { /* MUT_CASE 480 */ true },
_ => { false }
});
        }
    }
}

#[cfg(all(test, unix))]
#[path = "native_input_tests.rs"]
mod tests;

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
