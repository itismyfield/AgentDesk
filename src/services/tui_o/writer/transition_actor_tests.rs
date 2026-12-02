use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::services::tui_o::store::fault::{self, Step};
use crate::services::tui_o::writer::actor::transition_hooks as hooks;
use crate::services::tui_o::writer::rotation::transition::Watch;
use crate::services::tui_o::writer::test_support::{halt, polls, transition::*};
use crate::services::tui_o::writer::transition_port::{Hold, Outcome};

#[tokio::test(start_paused = true)]
async fn transition_apply_keeps_what_it_retired_before_a_failed_write_and_resumes_the_rest() {
    let chain = chain(3);
    let _current = chain.current();
    let actor = run(&chain);
    settle(&chain).await;
    let (dir, plants) = (chain.dir(), Rc::new(RefCell::new(Vec::new())));
    let writes = Rc::new(Cell::new(0));
    let attempted = Rc::clone(&writes);
    let planted = Rc::clone(&plants);
    let hook = hooks::on_retire(move || {
        attempted.set(attempted.get() + 1);
        if attempted.get() == 2 {
            let full = std::io::ErrorKind::StorageFull;
            planted
                .borrow_mut()
                .push(fault::plant(&dir, Step::Write, full, Some(1)));
        }
    });
    let reply = ask(&actor, chain.apply(chain.request(JOB)), chain.context()).await;
    drop(hook);
    assert_eq!(writes.get(), 2, "the failed write must stop the job");
    let done = outcomes(&reply);
    let with = |wanted: Outcome| (0..3).find(|n| done[&chain.key(*n)] == wanted);
    let retired: Vec<usize> = (0..3).filter(|n| chain.cursor(*n).retired).collect();
    let first = with(Outcome::Retired(Watch::Fd));
    assert_eq!(retired.first().copied(), first, "[T2:kept]");
    assert_eq!(retired.len(), 1, "[T2:kept]");
    let cause = actor.task.await.unwrap().unwrap();
    assert_eq!(
        cause.io,
        Some(std::io::ErrorKind::StorageFull),
        "[T2:stopped]"
    );
    let (failed, untried) = (with(Outcome::Unknown), with(Outcome::Held(Hold::NotTried)));
    assert!(
        failed.is_some() && untried.is_some(),
        "[T2:outcomes] {done:?}"
    );
    assert_eq!(reply.unsettled, None, "[T2:unsettled]");
    let first = first.unwrap();
    let kept = chain.cursor_file(first);
    let actor = run(&chain);
    polls(3).await;
    writes.set(0);
    let attempted = Rc::clone(&writes);
    let hook = hooks::on_retire(move || attempted.set(attempted.get() + 1));
    let reply = ask(&actor, chain.apply(chain.request(JOB)), chain.context()).await;
    drop(hook);
    assert_eq!(
        writes.get(),
        2,
        "the same job must write only its unfinished cursors"
    );
    assert!((0..3).all(|n| chain.cursor(n).retired), "[T2:resumed]");
    assert_eq!(chain.cursor_file(first), kept, "[T2:not_rewritten]");
    let done = outcomes(&reply);
    assert_eq!(
        done[&chain.key(first)],
        Outcome::AlreadyDone,
        "[T2:receipt]"
    );
    assert_eq!(reply.unsettled, Some(0), "[T2:settled]");
    halt(actor.stop, actor.task).await;
}
