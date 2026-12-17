use super::*;
use crate::services::herdr_launch::{HerdrCreateRequest, HerdrPlacement};

#[derive(Default)]
pub(super) struct Tabs {
    child: HashMap<String, (String, String)>,
    duplicate: bool,
    missing: bool,
}

impl Herdr {
    pub(super) fn snapshot(&self) -> Value {
        let (mut panes, mut tabs, mut spaces) = (vec![], vec![], vec![]);
        for w in &self.workspaces {
            let mut space = w.info();
            let root = format!("{}:t1", w.id);
            let mut root_count = 0;
            let start = tabs.len();
            for p in &w.panes {
                let (tab, cwd) = match self.tabs.child.get(p) {
                    None => {
                        root_count += 1;
                        (root.clone(), "/tmp")
                    }
                    Some((label, cwd)) => {
                        let tab = format!("{p}:child");
                        tabs.push(
                            json!({"workspace_id":w.id,"tab_id":tab,"label":label,"pane_count":1}),
                        );
                        (tab, cwd.as_str())
                    }
                };
                panes.push(
                    json!({"pane_id":p,"workspace_id":w.id,"tab_id":tab,"revision":0,"cwd":cwd}),
                );
            }
            if root_count > 0 {
                tabs.push(json!({"workspace_id":w.id,"tab_id":root,"label":"parent","pane_count":root_count}));
            }
            space["tab_count"] = json!(tabs.len() - start);
            spaces.push(space);
        }
        json!({"type":"session_snapshot","snapshot":{"version":"0.9.3","protocol":22,
            "panes":panes,"workspaces":spaces,"tabs":tabs}})
    }

    pub(super) fn tab_create(&mut self, params: &Value) -> Value {
        assert_eq!(params["focus"], false);
        let parent = self
            .workspaces
            .iter()
            .find(|w| params["workspace_id"] == w.id)
            .map(|w| w.panes[0].clone());
        let Some(parent) = parent.filter(|_| !self.tabs.missing) else {
            return json!({"error":{"code":"workspace_not_found","message":"missing workspace"}});
        };
        let label = params["label"].as_str().unwrap();
        let cwd = params["cwd"].as_str().unwrap();
        let child = self.split(&parent);
        self.tabs
            .child
            .insert(child.clone(), (label.into(), cwd.into()));
        if self.tabs.duplicate {
            let other = self.split(&parent);
            self.tabs.child.insert(other, (label.into(), cwd.into()));
        }
        let snapshot = self.snapshot();
        let pane = snapshot["snapshot"]["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pane_id"] == child)
            .unwrap();
        let tab = snapshot["snapshot"]["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["tab_id"] == pane["tab_id"])
            .unwrap();
        json!({"type":"tab_created","tab":tab,"root_pane":pane})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn child_tab_uses_the_parent_once_and_adopts_only_one_exact_lost_reply_pg() {
    for (lost, missing, duplicate) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        let rig = Rig::new().await;
        let host = rig.host();
        let parent = rig.state().workspace("parent");
        let endpoint = launch_endpoint(&rig.server);
        let witness = host
            .restore_resume(&endpoint)
            .admitted_witness_for_test()
            .unwrap();
        let workspace_id = host.parent_workspace(&endpoint, &parent, &witness).unwrap();
        let (nonce, context) = other_execution(&rig);
        let marker = workspace_marker(KEY, &nonce);
        let (dir, cwd) = workdir();
        {
            let mut state = rig.state();
            state.lose_reply = lost.then_some("tab.create");
            state.tabs.missing = missing;
            state.tabs.duplicate = duplicate;
        }
        let outcome = host.create(&HerdrCreateRequest {
            endpoint: endpoint.clone(),
            label: KEY.into(),
            nonce,
            cwd,
            placement: HerdrPlacement::ParentTab {
                workspace_id,
                parent_pane_id: parent.clone(),
            },
            command: format!("provider {}", context.display()),
            restore_off_witness: witness.clone(),
        });
        let panes = host.child_panes(&endpoint, &marker, &witness);
        if missing || duplicate {
            assert!(!matches!(outcome, HerdrCreateOutcome::Created { .. }));
            if missing {
                assert!(panes.unwrap().is_empty());
            } else {
                assert!(panes.is_err());
            }
            assert_eq!(rig.state().inputs, 0);
        } else {
            let HerdrCreateOutcome::Created { pane_id } = outcome else {
                panic!("{outcome:?}")
            };
            assert_ne!(pane_id, parent);
            let panes = panes.unwrap();
            assert_eq!(panes.len(), 1);
            assert_eq!(panes[0].pane_id, pane_id);
            assert_eq!(rig.state().inputs, 1);
        }
        assert_eq!(rig.state().labels(), ["parent"]);
        assert_eq!(
            rig.state().workspaces[0].panes.len(),
            if missing {
                1
            } else if duplicate {
                3
            } else {
                2
            }
        );
        assert!(rig.state().shells.contains_key(&parent));
        if lost && !duplicate {
            rig.state().drop_pane(&parent);
            let recovered = host.child_panes(&endpoint, &marker, &witness).unwrap();
            assert!(
                matches!(recovered.as_slice(), [pane] if pane.label == marker && pane.pane_id != parent)
            );
        }
        drop(dir);
        rig.end().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unplaced_child_without_a_created_tab_retires_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, install_pending_pg, test_support,
    };
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};

    let rig = Rig::new().await;
    let parent = CHANNEL - 1;
    let endpoint = launch_endpoint(&rig.server);
    let config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"instance_id": endpoint.execution_node},
        "agents": [{"id":"a","name":"A","channels":{"claude":{"id":parent.to_string(),"runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(endpoint.config_key.clone()): {
                "execution_node": endpoint.execution_node,
                "socket_path": endpoint.socket_addr,
                "herdr_home": rig.owner.runtime_root,
                "herdr_session": endpoint.herdr_session
            }},
            "channels": {(parent.to_string()): endpoint.config_key}
        }}
    })).unwrap();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _relation = force_relation_for_test(CHANNEL, Relation::Child { parent });
    let parent_pane = rig.state().workspace("parent");
    let (nonce, _) = fresh_execution(&rig, Some(parent));
    let HostedLookup::Found(row) = herdr_turn::load(&rig.pool, &rig.owner).await else {
        panic!("missing child session");
    };
    let pending = test_support::pending(&rig.owner, &nonce);
    assert_eq!(
        install_pending_pg(&rig.pool, &row, pending).await.unwrap(),
        HostedCasOutcome::Written
    );
    assert_eq!(rig.resolve(&rig.host(), &nonce).await, Resolution::Retired);
    let record = rig.record().await;
    assert_eq!(record.execution_nonce, nonce);
    assert_eq!(record.state, HostedState::Retired);
    assert!(rig.state().shells.contains_key(&parent_pane));
    rig.end().await;
}
