use super::*;
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};

pub(super) fn booted(root: &std::path::Path, parent: u64, child: u64) {
    stored(root, parent, child);
    install(parent);
}

pub(super) fn stored(root: &std::path::Path, parent: u64, child: u64) {
    stored_threads(root, parent, &[child]);
}

pub(super) fn stored_threads(root: &std::path::Path, parent: u64, children: &[u64]) {
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
        .unwrap()
        .unwrap();
    store
        .begin_fixture_era(
            &[&[parent], children].concat(),
            chrono::Utc::now(),
            |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    policy_parent: None,
                    channel,
                    sources: vec![],
                    initial_anchor: 100,
                    build_digest: "test".into(),
                    at: chrono::Utc::now(),
                })
            },
        )
        .unwrap();
    for child in children {
        let path = root.join("o_store").join(child.to_string()).join("init");
        let mut init: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        init["policy_parent"] = parent.into();
        std::fs::write(&path, serde_json::to_vec(&init).unwrap()).unwrap();
    }
}

pub(super) fn install(parent: u64) {
    let config = config(parent);
    crate::services::provider_hosting::install_provider_hosting_config(&config);
    crate::services::tui_o::channel_policy::install(&config).unwrap();
}

pub(super) fn config(parent: u64) -> crate::config::Config {
    serde_json::from_value(json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[parent]}}})).unwrap()
}
