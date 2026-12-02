//! Verifies the approved scope on each retirement after transition apply is admitted.

use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::actor::transition_hooks as hooks;
use crate::services::tui_o::writer::binding::BindingCause;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::test_support::{FakeBindings, halt, row};
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination};
use crate::services::tui_o::writer::transition_port::{Hold, Outcome};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// `chain`'s request whose cutoff and checked end also cover the hop it rotates to next.
fn request_past(chain: &Chain, job: &str) -> Request {
    let mut request = chain.request(job);
    request.cutoff += 1;
    if let Some(Termination::Confirmed(end)) = &mut request.termination {
        end.last_seq += 1;
    }
    request
}

/// Binds `chain`'s pane on to a new source, so its current one becomes the next old hop.
struct Rotation {
    first: PathBuf,
    bindings: Arc<FakeBindings>,
    pane: String,
    current: SourceId,
    n: usize,
}

impl Rotation {
    fn of(chain: &Chain) -> Self {
        Self {
            first: chain.paths[0].clone(),
            bindings: Arc::clone(&chain.bindings),
            pane: chain.pane.clone(),
            current: chain.sources.last().unwrap().clone(),
            n: chain.sources.len(),
        }
    }

    fn rotate(&self) -> SourceId {
        let n = self.n;
        let body = row(&format!("n{n}"), &format!("h{n} one"));
        let (name, session) = (format!("h{n}.jsonl"), format!("h{n}"));
        let (_, next) = transcript(&self.first, &name, &session, &body);
        let cause = BindingCause::Startup;
        let bound = hop_at(
            n as u64 + 1,
            &self.pane,
            Some(&self.current),
            &next,
            cause,
            "",
        );
        self.bindings.commit(bound);
        next
    }
}

fn audited(chain: &Chain, job: &str) -> usize {
    let audited = |n: &usize| chain.audit(*n).as_deref() == Some(job);
    (0..chain.sources.len() - 1).filter(audited).count()
}
// A scope change after admission holds every source still to write, keeping one already retired;
// Common's check would hold them too, so this guards the final write path, not the digest alone.
#[tokio::test(start_paused = true)]
async fn transition_apply_holds_the_rest_once_its_scope_changes_after_admission() {
    for after_first in [false, true] {
        let chain = chain(3);
        let _current = chain.current();
        let actor = run(&chain);
        settle(&chain).await;
        let (rotation, rotated) = (Rotation::of(&chain), Rc::new(Cell::new(false)));
        let once = Rc::clone(&rotated);
        let _hook = hooks::on_retire(move || {
            if after_first && !once.replace(true) {
                rotation.rotate();
            }
        });
        let asked = send(
            &actor,
            chain.apply(request_past(&chain, JOB)),
            chain.context(),
        );
        let rotation = Rotation::of(&chain);
        let reply = answered_after(asked, 2, || {
            if !after_first {
                rotation.rotate();
            }
        });
        let reply = reply.await.unwrap();
        let held = Outcome::Held(Hold::InspectScopeChanged);
        let held = (0..3).filter(|n| outcomes(&reply)[&chain.key(*n)] == held);
        let written = usize::from(after_first);
        assert_eq!(audited(&chain, JOB), written, "[T6:{after_first}] written");
        assert_eq!(held.count(), 3 - written, "[T6:{after_first}] held");
        halt(actor.stop, actor.task).await;
    }
}
