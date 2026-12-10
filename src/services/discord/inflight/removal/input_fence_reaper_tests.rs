use super::boot_reaper::{
    BootPreparation, BootReapOnce, reap_inflight_rows_after_preparation,
    reap_inflight_rows_at_boot_with_guard,
};
use super::custody_notice_test_support::episode_dirs;
use super::nondestructive_loader_tests::{CLAUDE, Env, STALE, row};
use crate::test_support::wait::{WAIT_CAP, await_within};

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
