//! The periodic policy uses the same running actor and scoped Apply as the retained tests.

use crate::services::discord::health::o_transition::automatic::skip_key;
use crate::services::tui_o::writer::actor::force_execution_for_tests;
use crate::services::tui_o::writer::binding::{BindingCause, BindingRecord, BindingTarget};
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination};
use crate::services::tui_o::writer::transition_port::Idle;
use crate::services::tui_o::writer::transition_port::{Operation, Reply};
use chrono::{TimeDelta, Utc};
use std::sync::Arc;

fn aged_row(n: usize, age: i64, known: bool) -> Vec<u8> {
    let at = Utc::now() - TimeDelta::days(age);
    let mut value: serde_json::Value =
        serde_json::from_slice(&row(&format!("n{n}"), "old dialogue")).unwrap();
    if known {
        value["timestamp"] = serde_json::json!(at.to_rfc3339());
    }
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    bytes
}

async fn automatic_request(chain: &Chain, actor: &Run, request: Request, idle: Idle) -> Reply {
    let inspected = ask(actor, Operation::Inspect(request.clone()), chain.context()).await;
    let digest = inspected.scope.unwrap().unwrap().digest;
    ask(
        actor,
        Operation::AutomaticApply(request, digest, idle),
        chain.context(),
    )
    .await
}

fn idle(value: bool) -> Idle {
    Idle(Arc::new(move || Box::pin(std::future::ready(value))))
}

#[tokio::test(start_paused = true)]
async fn automatic_retention_uses_the_superseded_nonce_of_a_live_herdr_logical_key() {
    use std::collections::BTreeSet;

    use crate::services::discord::health::o_transition::automatic::plan;
    use crate::services::discord::health::o_transition::automatic::termination::{
        Execution, for_hop,
    };
    use crate::services::session_host::HostKind;
    use crate::services::tmux_common::host_marker::{HostKindMarker, read_host_kind_marker};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let chain = chain_named(4, true, |n| (format!("h{n}"), aged_row(n, 8, true)));
    let current_nonce = "nonce";
    let events = {
        let mut events = chain.bindings.events.lock().unwrap();
        for event in events.iter_mut() {
            event.tmux_session = chain.pane.clone();
            event.execution_nonce = if event.seq < 4 {
                "old-nonce"
            } else {
                current_nonce
            }
            .into();
        }
        events.clone()
    };
    let marker = crate::services::tmux_common::session_temp_path(&chain.pane, "host_kind");
    std::fs::write(marker, "herdr").unwrap();
    assert_eq!(
        read_host_kind_marker(&chain.pane),
        HostKindMarker::Known(HostKind::Herdr)
    );
    let _current = chain.current();
    let actor = run(&chain);
    settle(&chain).await;

    let mut request = chain.request("automatic-nonce-discovery");
    request.termination = None;
    let discovery = ask(&actor, Operation::Inspect(request), chain.context()).await;
    let ended_panes = BTreeSet::new();
    let evidence = Execution {
        channel: CHANNEL,
        logical_key: &chain.pane,
        nonce: current_nonce,
        host: "mac-mini",
        ended_panes: &ended_panes,
    };
    for (key, ended) in plan(&discovery, &events, &evidence) {
        if let Ok(end) = ended {
            assert_eq!(end.first_seq, end.last_seq, "one exact hop per retirement");
            let mut request = chain.request(&format!("automatic-nonce-hop-{key}"));
            request.cutoff = end.last_seq;
            request.termination = Some(Termination::Confirmed(end));
            automatic_request(&chain, &actor, request, idle(true)).await;
        }
    }
    assert!(
        chain.cursor(1).retired,
        "[auto:nonce_old] eight-day source of the superseded execution must retire despite the Herdr marker"
    );
    assert!(
        chain.cursor(2).retired,
        "[auto:nonce_boundary] the last source bound by the superseded execution must retire when its successor belongs to the current execution"
    );
    assert!(
        !chain.cursor(3).retired && !chain.cursor(4).retired,
        "[auto:nonce_current] the current execution's noncurrent hop and latest source must remain readable"
    );
    assert!(
        for_hop(&evidence, 99, &chain.pane, &events).is_err(),
        "[auto:nonce_unknown] missing binding evidence must preserve the source"
    );
    let missing_nonce = Execution {
        nonce: "",
        ..evidence
    };
    assert!(
        for_hop(&missing_nonce, 3, &chain.pane, &events).is_err(),
        "[auto:nonce_unknown] missing current nonce must preserve the source"
    );
    let missing_binder: Vec<_> = events
        .iter()
        .filter(|event| event.seq != 2)
        .cloned()
        .collect();
    assert!(
        matches!(
            for_hop(&evidence, 3, &chain.pane, &missing_binder),
            Err("binding_event_missing")
        ),
        "[auto:nonce_binder_missing] the source's missing bind must preserve it"
    );
    let mut duplicate_binder = events.clone();
    duplicate_binder.push(events.iter().find(|event| event.seq == 2).unwrap().clone());
    assert!(
        matches!(
            for_hop(&evidence, 3, &chain.pane, &duplicate_binder),
            Err("binding_event_unknown")
        ),
        "[auto:nonce_binder_duplicate] two binders at the latest sequence are ambiguous"
    );

    let mut pending = events.clone();
    for event in pending.iter_mut().filter(|event| event.seq >= 3) {
        event.seq += 1;
    }
    let mut resolved = {
        let binding = pending.iter_mut().find(|event| event.seq == 2).unwrap();
        let BindingRecord::Bound { new, .. } = &mut binding.record else {
            panic!("fixture source must have a Bound record");
        };
        *new = BindingTarget::Pending {
            payload_session_id: chain.sources[1].session_id.clone(),
            payload_transcript_path: chain.paths[1].clone(),
        };
        binding.clone()
    };
    resolved.seq = 3;
    resolved.execution_nonce = current_nonce.into();
    resolved.record = BindingRecord::Resolved {
        resolves_seq: 2,
        source: chain.sources[1].clone(),
    };
    pending.insert(2, resolved.clone());
    assert!(
        for_hop(&evidence, 4, &chain.pane, &pending).is_ok(),
        "[auto:nonce_pending] the Pending bind's old nonce owns the source even when Resolved has the current nonce"
    );
    let mut duplicate_resolution = pending.clone();
    for event in duplicate_resolution
        .iter_mut()
        .filter(|event| event.seq >= 4)
    {
        event.seq += 1;
    }
    resolved.seq = 4;
    duplicate_resolution.insert(3, resolved);
    assert!(
        matches!(
            for_hop(&evidence, 5, &chain.pane, &duplicate_resolution),
            Err("binding_event_unknown")
        ),
        "[auto:nonce_resolution_duplicate] two resolutions of one Pending bind are ambiguous"
    );

    let mut rebound = events.clone();
    let mut resume = events.iter().find(|event| event.seq == 2).unwrap().clone();
    resume.seq = 6;
    resume.execution_nonce = current_nonce.into();
    let BindingRecord::Bound { old, cause, .. } = &mut resume.record else {
        panic!("fixture resume must be Bound");
    };
    *old = Some(chain.sources[1].clone());
    *cause = BindingCause::Resume;
    rebound.push(resume);
    let mut later_hop = events.iter().find(|event| event.seq == 3).unwrap().clone();
    later_hop.seq = 7;
    later_hop.execution_nonce = current_nonce.into();
    rebound.push(later_hop);
    assert!(
        matches!(
            for_hop(&evidence, 7, &chain.pane, &rebound),
            Err("current_execution")
        ),
        "[auto:nonce_rebound] the latest same-source resume, with unique sequences, belongs to the current execution"
    );
    halt(actor.stop, actor.task).await;
}
