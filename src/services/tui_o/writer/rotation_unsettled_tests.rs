use super::*;
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::actor::run_channel;

fn clear_hop(seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, BindingCause::Clear, Some(old))
}

fn beside(path: &Path, name: &str, session: &str, body: &[u8]) -> (PathBuf, SourceId) {
    let next = path.with_file_name(name);
    std::fs::write(&next, body).unwrap();
    let source = source_id_for(session, &next).unwrap();
    (next, source)
}

fn hosted_configured() -> crate::config::session_hosts::ForcedSessionHosts {
    crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(CHANNEL, "mac-mini")])
}

#[tokio::test(start_paused = true)]
async fn a_cleared_source_stays_unsettled_until_retired_and_its_tail_posts_once() {
    let (harness, a_path, a) = switched_over(&row("m0", "before the clear"));
    let _hosts = hosted_configured();
    let bindings = Arc::new(FakeBindings::new());
    let startup = BindingTarget::Source(a.clone());
    bindings.commit(bound(1, None, startup, BindingCause::Startup, None));
    harness.gate.acquired();
    let (stop, stopped) = watch::channel(false);
    let resumed = watch::channel(false).0;
    let writer = harness.writer();
    let actor = run_channel(
        writer,
        ShadowProvider::Claude,
        bindings.clone(),
        stopped,
        resumed,
    );
    let task = tokio::spawn(actor);
    append(&a_path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);
    append(&a_path, &row("m2", "old tail"));
    let (_, b) = beside(&a_path, "b.jsonl", "s2", &row("n1", "new first"));
    bindings.commit(clear_hop(2, &a, &b));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "old tail", "new first"]);
    {
        let store = harness.channel();
        assert!(
            store
                .rotation()
                .unwrap()
                .successors
                .contains_key(&source_key(&a))
        );
        assert!(!store.cursor(&a).unwrap().retired);
    }
    polls(12).await;
    assert!(harness.channel().cursor(&a).unwrap().retired);
    assert_eq!(harness.port.posts(), ["first", "old tail", "new first"]);
    halt(stop, task).await;
}
