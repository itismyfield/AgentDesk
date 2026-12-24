//! A recorded thread child through the real boot seed, the 2 s refresh step and the writer host.

use super::*;
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};

/// Boots a home whose store holds PARENT's init and CHILD's init recorded under PARENT.
pub(super) fn booted(root: &std::path::Path, parent: u64, child: u64) {
    stored(root, parent, child);
    install(parent);
}

pub(super) fn stored(root: &std::path::Path, parent: u64, child: u64) {
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
        .unwrap()
        .unwrap();
    store
        .begin_fixture_era(&[parent, child], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "test".into(),
                at: chrono::Utc::now(),
            })
        })
        .unwrap();
    let path = root.join("o_store").join(child.to_string()).join("init");
    let mut init: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    init["policy_parent"] = parent.into();
    std::fs::write(&path, serde_json::to_vec(&init).unwrap()).unwrap();
}

/// This process's one boot over whatever the store holds now.
pub(super) fn install(parent: u64) {
    crate::services::tui_o::channel_policy::install(&config(parent)).unwrap();
}

pub(super) fn config(parent: u64) -> crate::config::Config {
    serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[parent]}}})).unwrap()
}

#[tokio::test]
async fn thread_child_execution_view_is_its_own_permit_over_its_one_adoption_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::thread_child_execution_view_is_its_own_permit_over_its_one_adoption_pg"
    )) {
        return;
    }
    use crate::services::tui_o::ownership::GatewayOwnership;
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, child) = (73_369_621, 73_369_622);
    execution::tests::admission(&pool, "claude", child, "mac-a").await;
    booted(root.path(), parent, child);
    let snapshot = cutover::boot_snapshot().unwrap();
    super::super::super::super::owner_execution::prepare(&ProviderKind::Claude, Some(&pool)).await;
    let view = snapshot
        .execution(child)
        .expect("the child is read for its own PG execution owner");
    let owned = GatewayOwnership::ExecutionOwned {
        epoch: 1,
        generation: 0,
    };
    assert_eq!(view.permit.expect("child permit").gate().current(), owned);
    assert!(
        snapshot.execution(parent).is_none(),
        "the parent neither lends nor receives the child's permit"
    );
    // The view holds the shared entry's one adoption, not a regenerated one.
    *snapshot
        .child(child)
        .unwrap()
        .unwrap()
        .candidate
        .lock_for_test() = Adoption::Held;
    assert_eq!(view.candidate.peek(), Adoption::Held);
    *view.candidate.lock_for_test() = Adoption::Committed;
    // The refresh step observes the child too: a failed read pauses it, a good one resumes it.
    let refresh = super::super::super::super::owner_execution::refresh;
    refresh(&ProviderKind::Claude, Some(&closed_pool().await)).await;
    assert!(snapshot.execution(child).unwrap().permit.is_err());
    refresh(&ProviderKind::Claude, Some(&pool)).await;
    // The paused child resumes on its own gate, under that gate's next epoch.
    let resumed = snapshot.execution(child).unwrap().permit.unwrap();
    assert!(matches!(
        resumed.gate().current(),
        GatewayOwnership::ExecutionOwned { epoch: 2, .. }
    ));
    assert!(
        cutover::boot_ownership()
            .iter()
            .any(|(id, _, candidate)| *id == child && candidate.is_some()),
        "the child's execution owner hosts its writer"
    );
    // A non-gateway role hosts the child under the child's permit, with no gateway lease.
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, parent, "worker").await;
    spawn_execution(&shared, &ProviderKind::Claude, Some(&TuiOConfig::default()));
    assert!(host::process_readiness().is_hosted(child));
    assert!(!host::process_readiness().is_hosted(parent));
    pool.close().await;
}
