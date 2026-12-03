//! The approved scope as a pure projection of the judgment's snapshot: which changes move its
//! digest, which leave it, which refuse it, and its canonical bytes.

use std::sync::Arc;

use super::*;
use crate::services::tui_o::writer::transition_cleanup::scope::{ScopeDigest, approve, encode};
use crate::services::tui_o::writer::transition_port::Context;

fn context() -> Context {
    Context {
        codex: None,
        tmux: PANE.into(),
        nonce: "nonce".into(),
        lock: Arc::default(),
    }
}

fn digest(fixture: &Fixture, context: &Context) -> ScopeDigest {
    let approved = approve(&fixture.snapshot, &fixture.request, context);
    approved
        .unwrap_or_else(|error| panic!("no scope: {error}"))
        .digest
}

fn end(fixture: &mut Fixture) -> &mut ExecutionEnd {
    match &mut fixture.request.termination {
        Some(Termination::Confirmed(end)) => end,
        other => panic!("no checked end: {other:?}"),
    }
}

fn next(fixture: &mut Fixture, n: u64) -> &mut Successor {
    fixture
        .snapshot
        .rotation
        .successors
        .get_mut(&key(n))
        .unwrap()
}

type Change = (&'static str, fn(&mut Fixture, &mut Context));

// A hop that cannot be placed in or out of the scope, an execution, its history or home not
// verified, or a request without a checked end issues no scope rather than a smaller one.
#[test]
fn transition_scope_is_refused_rather_than_narrowed_when_a_hop_cannot_be_placed() {
    let refused: [Change; 11] = [
        ("history_unread", |f, _| {
            f.snapshot.legacy_hops = Err("unread".into())
        }),
        ("no_history", |f, _| {
            drop(
                f.snapshot
                    .legacy_hops
                    .as_mut()
                    .unwrap()
                    .remove(&key(LEGACY[0])),
            );
        }),
        ("ambiguous", |f, _| {
            let legacy = f.snapshot.legacy_hops.as_mut().unwrap();
            let seen = (hop_seq(LEGACY[0]), PANE.to_string());
            legacy.insert(key(LEGACY[0]), vec![seen.clone(), seen]);
        }),
        ("no_cursor", |f, _| {
            f.snapshot.cursors.retain(|c| c.source != source(5))
        }),
        ("unverified", |f, _| f.snapshot.pinned = Err("nonce".into())),
        ("execution", |f, _| {
            f.snapshot.execution = Err("unread".into())
        }),
        ("home_moving", |f, _| f.snapshot.home = Home::Moving),
        ("home_unread", |f, _| {
            f.snapshot.home = Home::Unread("unread".into())
        }),
        ("no_end", |f, _| f.request.termination = None),
        ("implied", |f, _| {
            f.request.termination = Some(Termination::Implied("switch".into()))
        }),
        ("other_channel", |f, _| f.request.channel += 1),
    ];
    for (case, change) in refused {
        let (mut fixture, mut context) = (Fixture::synthetic(), context());
        change(&mut fixture, &mut context);
        let scope = approve(&fixture.snapshot, &fixture.request, &context);
        assert!(scope.is_err(), "[T9:{case}] {scope:?}");
    }
}

/// `n`'s source of the canonical bytes below.
fn small(n: u64) -> SourceId {
    SourceId {
        session_id: format!("s{n}"),
        path: format!("/t/s{n}.jsonl").into(),
        dev: 1,
        ino: 10 + n,
    }
}
