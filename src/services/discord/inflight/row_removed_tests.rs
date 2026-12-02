use super::*;
const CHANNEL: u64 = 7787992;
fn seed() -> (std::path::PathBuf, InflightTurnState) {
    let root = inflight_runtime_root().unwrap();
    let path = inflight_state_path(&root, &ProviderKind::Claude, CHANNEL);
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        Some("fixture".into()),
        7,
        7787001,
        900001,
        "original".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some("birth-one".into());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
    (path, row)
}
fn js_remove() -> serde_json::Value {
    let rt = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        crate::engine::ops::register_globals_with_supervisor_and_pg(
            &ctx,
            None,
            crate::supervisor::BridgeHandle::new(),
        )
        .unwrap();
        let out: String = ctx
            .eval(format!(
                "JSON.stringify(agentdesk.inflight.remove('claude','{CHANNEL}'))"
            ))
            .unwrap();
        serde_json::from_str(&out).unwrap()
    })
}
#[tokio::test]
async fn public_policy_remove_matches_nonzero_birth_once_and_missing_never_notifies() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    crate::services::discord::install_engine_probes();
    let (path, _) = seed();
    let observed = watch(&ProviderKind::Claude, CHANNEL).unwrap().unwrap();
    assert_eq!(js_remove()["ok"], true);
    assert!(!path.exists());
    assert!(observed.0.removed.load(Ordering::Acquire));
    observed.removed().await;
    assert_eq!(js_remove()["ok"], false);
    assert!(watch(&ProviderKind::Claude, CHANNEL).unwrap().is_none());
}
#[tokio::test]
async fn removal_before_wait_is_latched_and_duplicates_cannot_add_wakes() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (path, row) = seed();
    let observed = watch(&ProviderKind::Claude, CHANNEL).unwrap().unwrap();
    let signal = observed.0.clone();
    unlink(&path, || fs::remove_file(&path)).unwrap();
    removed(&path, Some(InflightEpisodePin::from_state(&row)));
    assert!(signal.removed.load(Ordering::Acquire));
    observed.removed().await;
    // The single permit is consumed; a duplicate does not leave another one behind.
    assert!(
        tokio::time::timeout(std::time::Duration::ZERO, signal.ready.notified())
            .await
            .is_err()
    );
}
