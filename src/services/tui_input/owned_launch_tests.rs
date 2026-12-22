use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::{
    claude_tui::{guarded_outcome::SubmissionError, owner_input::LaunchHook},
    discord::runtime_store::durable_probe::{Plan, Step, Watch},
    herdr_launch::clear_epoch::{
        self,
        test_support::{Point, watch},
    },
};
use std::sync::{Arc, Mutex};
fn clear(owner: &HostedOwner, channel: u64) -> clear_epoch::ClearGuard {
    clear_epoch::begin_clear(&owner.provider, &owner.discord_token_hash, channel)
}
pub(super) fn with_attempt<R>(
    owner: &HostedOwner,
    channel: u64,
    clear_checked: bool,
    fail_sync: Option<&std::path::Path>,
    submit: impl FnOnce() -> R,
) -> R {
    let launching = clear_epoch::Launching::enter_for_test(owner).unwrap();
    let saved = Arc::new(Mutex::new(None));
    let check = clear_checked.then(|| {
        let saved = saved.clone();
        let watched = owner.clone();
        watch(owner, Point::Checked, move || {
            *saved.lock().unwrap() = Some(clear(&watched, channel))
        })
    });
    let failure = fail_sync.map(|path| {
        Watch::new(
            path,
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        )
    });
    let result = submit();
    drop((failure, check, saved, launching));
    result
}
pub(super) fn worker(
    owner: HostedOwner,
    channel: u64,
    frame: String,
    install: impl FnOnce() + Send + 'static,
) -> LaunchHook {
    let runtime = tokio::runtime::Handle::current();
    Box::new(move |_, _, _, _, submit| {
        let clearing = clear(&owner, channel);
        let result = adk_test_support::test_support::wait::join_within(
            std::thread::spawn(move || {
                install();
                let entered = runtime.enter();
                let result = submit(frame).map_err(SubmissionError::into_legacy);
                drop(entered);
                result
            }),
            std::time::Duration::from_secs(10),
        );
        drop(clearing);
        result
    })
}
pub(super) fn refused(
    snapshot: &serde_json::Value,
    nonce: &str,
    prompt: &str,
    keys: usize,
    failed: bool,
) {
    assert_eq!(keys, 0);
    assert!(failed);
    let head = &snapshot["head_injection"];
    assert_eq!(head["payload_window"]["kind"], "bootstrap");
    assert_eq!(head["original"]["text"], prompt);
    assert!(crate::services::claude::herdr_turn::not_held(nonce).is_err());
}
