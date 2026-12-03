use super::*;
use crate::services::tui_o::store::ledger::input_notices::NoticeEvidence;
use crate::services::tui_o::writer::actor::notice_work::EVALUATIONS;

fn retained(c: &Case, actor: &mut Host, id: &str, prompt: &str) {
    let raw = row(id, prompt);
    let raw_record = raw[..raw.len() - 1].to_vec();
    actor
        .writer_mut_for_test()
        .record_for_test(LedgerEntry::InputNotice {
            entry: Box::new(NoticeEntry::Materialized {
                evidence: Box::new(NoticeEvidence {
                    record: crate::services::tui_o::shadow::SourceRange {
                        source: c.source.clone(),
                        start: 0,
                        end: raw.len() as u64,
                    },
                    raw_record,
                    prompt: Some(prompt.into()),
                    prompt_sha256: Some(hex::encode(Sha256::digest(prompt.as_bytes()))),
                    unit_key: None,
                    payload: None,
                    origin: None,
                }),
            }),
        })
        .unwrap();
}

/// Each native append reopens a pending notice, yet an unchanged history is neither read nor
/// classified against again.
#[tokio::test(start_paused = true)]
async fn native_appends_do_not_reread_an_unchanged_history() {
    let c = Case::new("settle-history-kept");
    let frame = c.frame();
    let key = registration(&c.path, &c.logical, "foreign", 8913, false);
    let registry = history::v2::Registry::runtime().unwrap();
    registry
        .prepare(NAMESPACE, &registered_input(&key, &frame))
        .unwrap();
    c.input("mismatch", &frame);
    let history_path = c._guard.path().join("runtime/injected_frames.json");
    let at = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let file = std::fs::File::options().write(true).open(&history_path);
    file.unwrap().set_modified(at).unwrap();
    let mut actor = c.open();
    let fresh = actor.read_sources_for_test();
    actor.prepare_notices_for_test(&fresh).await;
    history::HISTORY_READS.with(|reads| reads.set(0));
    crate::services::discord::session_notice::input_notice::INPUT_NOTICE_RUNS
        .with(|runs| runs.set(0));
    for _ in 0..4 {
        EVALUATIONS.with(|c| c.set((0, 0)));
        append(&c.path, b" ");
        actor.prepare_notices_for_test(&[]).await;
        assert_eq!(EVALUATIONS.with(|c| c.get().0), 1, "the append reopens it");
    }
    assert_eq!(history::HISTORY_READS.with(|reads| reads.get()), 0);
    let runs = crate::services::discord::session_notice::input_notice::INPUT_NOTICE_RUNS
        .with(|runs| runs.get());
    assert_eq!(runs, 0, "the same prompt is not classified again");
    assert_eq!(actor.notice_debt_extra_for_test(), 1);
}

async fn evaluations(actor: &mut Host) -> usize {
    EVALUATIONS.with(|c| c.set((0, 0)));
    actor.prepare_notices_for_test(&[]).await;
    EVALUATIONS.with(|c| c.get().0)
}
