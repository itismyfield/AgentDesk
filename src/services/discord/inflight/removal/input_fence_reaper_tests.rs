use super::ProviderKind;
use super::boot_reaper::{
    BootPreparation, BootReapOnce, BootReapReport, prepare_before_reap, reap_boot_pass,
};
use super::custody_notice_test_support::episode_dirs;
use super::nondestructive_loader_tests::{CLAUDE, Env, STALE, row};
use crate::test_support::wait::{WAIT_CAP, await_within};
use std::collections::BTreeSet;

pub(super) async fn reap_inflight_rows_at_boot_with_guard(
    guard: &BootReapOnce,
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
) -> BootReapReport {
    let prepare = prepare_before_reap(provider, pg_pool.as_ref());
    reap_inflight_rows_after_preparation(guard, provider, pg_pool.clone(), prepare).await
}

async fn reap_inflight_rows_after_preparation(
    guard: &BootReapOnce,
    provider: &ProviderKind,
    pg_pool: Option<sqlx::PgPool>,
    prepare: impl std::future::Future<Output = BootPreparation>,
) -> BootReapReport {
    reap_boot_pass(guard, provider, pg_pool, prepare, BTreeSet::new()).await
}

/// A caller held in preparation cannot reserve the pass, copy custody, or unlink the row.
#[tokio::test]
async fn c2b_boot_preparation_settles_before_the_reaper_pass_is_reserved() {
    let env = Env::new();
    let legacy_path = env.seed(&row(6_325_570, None), STALE);
    let guard = BootReapOnce::default();
    let (release, latch) = tokio::sync::oneshot::channel();
    let held = reap_inflight_rows_after_preparation(&guard, &CLAUDE, None, async move {
        latch.await.unwrap();
        BootPreparation::Unconfigured
    });
    tokio::pin!(held);
    assert!(futures::poll!(held.as_mut()).is_pending());
    assert!(legacy_path.exists(), "no unlink while preparation is held");
    assert!(episode_dirs(&env).is_empty(), "no custody copy either");

    let prepared = await_within(
        reap_inflight_rows_at_boot_with_guard(&guard, &CLAUDE, None),
        WAIT_CAP,
    )
    .await;
    assert!(
        !prepared.already_ran,
        "only the prepared caller owns the pass"
    );
    assert_eq!(prepared.reaped_stale, 1);
    assert!(!legacy_path.exists());
    let episodes = episode_dirs(&env);
    assert_eq!(episodes.len(), 1);

    release.send(()).unwrap();
    let late = await_within(held, WAIT_CAP).await;
    assert!(late.already_ran, "the provider's pass ran once");
    assert_eq!(episode_dirs(&env), episodes);
}
