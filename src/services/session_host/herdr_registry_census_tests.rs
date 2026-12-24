use super::super::herdr::contract::{HerdrTransportError, ServerWitness};
use super::super::herdr::model::{
    HERDR_PROTOCOL, HerdrPane, HerdrReply, HerdrRequest, HerdrResult, HerdrSnapshot,
};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CensusTransport {
    panes: Vec<String>,
    fault: &'static str,
    reads: AtomicUsize,
}
impl HerdrTransport for CensusTransport {
    fn call(&self, call: &HerdrCall) -> (HerdrOutcome, Witnessed) {
        assert!(matches!(call.request, HerdrRequest::SessionSnapshot {}));
        self.reads.fetch_add(1, Ordering::SeqCst);
        let witness = if self.fault == "witness" {
            ServerWitness::for_test(9)
        } else {
            ServerWitness::for_test(8)
        };
        let result = if self.fault == "partial" {
            return (
                Err(HerdrTransportError::NotSent("partial frame".into())),
                Ok(witness),
            );
        } else if self.fault == "result" {
            HerdrResult::Other
        } else {
            HerdrResult::SessionSnapshot {
                snapshot: HerdrSnapshot {
                    protocol: if self.fault == "protocol" {
                        0
                    } else {
                        HERDR_PROTOCOL
                    },
                    version: "0.9.3".into(),
                    workspaces: None,
                    tabs: None,
                    panes: self
                        .panes
                        .iter()
                        .map(|pane| HerdrPane {
                            pane_id: pane.clone(),
                            workspace_id: "w1".into(),
                            tab_id: "t1".into(),
                            revision: 1,
                            cwd: None,
                            foreground_cwd: None,
                            terminal_title: None,
                        })
                        .collect(),
                },
            }
        };
        (
            Ok(HerdrReply {
                id: if self.fault == "id" {
                    "other".into()
                } else {
                    call.id.clone()
                },
                body: Ok(result),
            }),
            Ok(witness),
        )
    }
    fn call_with_witness(&self, _: &HerdrCall, _: &ServerWitness) -> HerdrOutcome {
        panic!("census must never mutate")
    }
    fn server_witness(&self) -> Witnessed {
        Ok(ServerWitness::for_test(8))
    }
}
fn registry(panes: &[&str], fault: &'static str) -> (HerdrRegistry, Arc<CensusTransport>) {
    let transport = Arc::new(CensusTransport {
        panes: panes.iter().map(|p| p.to_string()).collect(),
        fault,
        reads: AtomicUsize::new(0),
    });
    let endpoint = HerdrEndpoint::new(
        "local",
        "local",
        std::path::Path::new("/tmp/herdr-test.sock"),
        "agentdesk",
    )
    .unwrap();
    (
        HerdrRegistry::with_transport(endpoint, transport.clone()),
        transport,
    )
}

#[test]
fn partial_mismatched_witness_protocol_id_and_duplicate_are_not_complete() {
    for fault in ["partial", "witness", "protocol", "id", "result"] {
        assert!(
            registry(&["w1-1"], fault)
                .0
                .visit_panes(10, |_, _, _| Ok(()))
                .is_err(),
            "{fault}"
        );
    }
    assert!(
        registry(&["w1-1", "w1-1"], "")
            .0
            .visit_panes(10, |_, _, _| Ok(()))
            .is_err()
    );
    assert!(
        registry(&["w1-1"], "")
            .0
            .visit_panes(0, |_, _, _| Ok(()))
            .is_err()
    );
}

#[test]
fn boot_registry_stays_unset_until_local_endpoints_are_available() {
    use crate::config::session_hosts;
    use std::ptr::eq;

    let cell = OnceLock::new();
    let calls = std::cell::Cell::new(0);
    let lookup = |installed| {
        cached_registry(&cell, |build| {
            calls.set(calls.get() + 1);
            if installed {
                session_hosts::with_boot(|boot| boot.map(build))
            } else {
                None
            }
        })
    };
    assert!(eq(lookup(false), &EMPTY));
    assert!(cell.get().is_none());
    let _boot = session_hosts::force_for_test(Some("local"), &[(41, "local"), (42, "away")]);
    let first = lookup(true);
    assert_eq!(first.endpoints.len(), 1);
    assert_eq!(first.endpoints[0].endpoint.execution_node(), "local");
    assert!(eq(first, lookup(false)));
    assert_eq!(calls.get(), 2);
    let previous = super::registry();
    let outer = force_for_test(registry(&[], "").0);
    let outer_registry = super::registry();
    {
        let _inner = force_for_test(HerdrRegistry::EMPTY);
        assert!(!eq(outer_registry, super::registry()));
    }
    assert!(eq(outer_registry, super::registry()));
    drop(outer);
    assert!(eq(previous, super::registry()));
}
