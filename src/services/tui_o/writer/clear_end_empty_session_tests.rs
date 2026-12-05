//! Startup bindings can leave both native sessions empty; the transcript still has to prove
//! exactly the expected fresh session before its old source can retire.

use super::*;

const OLD_SESSION: &str = "11111111-1111-4111-8111-111111111111";
const NEW_SESSION: &str = "22222222-2222-4222-8222-222222222222";
const OTHER_SESSION: &str = "33333333-3333-4333-8333-333333333333";

fn session_row(session: &str, id: &str) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_slice(&row(id, id)).unwrap();
    value["sessionId"] = session.into();
    let mut bytes = serde_json::to_vec(&value).unwrap();
    bytes.push(b'\n');
    bytes
}

fn started_empty() -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let body = session_row(OLD_SESSION, "before");
    let mut stored = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join("t.jsonl");
        std::fs::write(&path, &body).unwrap();
        let source_id = source_id_for("", &path).unwrap();
        stored = Some((path, source_id.clone()));
        vec![InitSource {
            source_id,
            delivery_start: body.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&body)),
        }]
    });
    let (path, source) = stored.unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(source.clone());
    bindings.commit(bound(1, None, target, BindingCause::Startup, None));
    harness.gate.acquired();
    (harness, path, source, bindings)
}

fn successor_empty(path: &Path, bytes: &[u8]) -> (PathBuf, SourceId) {
    transcript(path, &format!("{NEW_SESSION}.jsonl"), "", bytes)
}

fn bound_empty(
    bindings: &FakeBindings,
    old: &SourceId,
    new: &SourceId,
    expected: &str,
    mode: &str,
) {
    assert!(old.session_id.is_empty() && new.session_id.is_empty());
    let launch = nonce();
    launched(&launch, expected, mode);
    bindings.commit(hop(2, old, new, BindingCause::Startup, &launch));
}

fn empty_engine(harness: &Harness, bindings: Arc<FakeBindings>, dormant: bool) -> ReaderEngine {
    let policy = dormant.then_some(ReaderConfig { dormant: true });
    reader_engine_at(harness, bindings, policy, SystemTime::now())
}

async fn retires_after_quiet_validation(
    harness: &Harness,
    old: &SourceId,
    dormant: bool,
    (mut sources, mut writer, mut deriver, mut owed): ReaderEngine,
) {
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    let now = SystemTime::now();
    tend_validated(&mut sources, &mut writer, now).await;
    assert!(!retired(harness, old), "proof alone does not retire");
    tokio::time::advance(RETIRE_QUIET + Duration::from_secs(1)).await;
    let quiet = now + RETIRE_QUIET + Duration::from_secs(1);
    sources.tend_at(&mut writer, quiet).unwrap();
    if dormant {
        assert!(
            !retired(harness, old) && probe::validating(&sources),
            "quiet starts validation without retiring"
        );
        validated(&sources).await;
        assert!(!retired(harness, old), "validation must be consumed");
        sources.tend_at(&mut writer, quiet).unwrap();
    }
    assert!(
        retired(harness, old),
        "proven and validated old source retires"
    );
}

async fn empty_sessions_retire(dormant: bool) {
    let _contexts = contexts();
    let (harness, path, old, bindings) = started_empty();
    let (_, new) = successor_empty(&path, &session_row(NEW_SESSION, "after"));
    publish(&path, clear_end(&old, "nonce", 1));
    bound_empty(&bindings, &old, &new, NEW_SESSION, "fresh");
    let engine = empty_engine(&harness, bindings, dormant);
    assert_eq!(
        successor(&harness, &old).proof,
        Some(2),
        "empty sessions need a verified first-record fresh-hop proof"
    );
    retires_after_quiet_validation(&harness, &old, dormant, engine).await;
}

#[tokio::test(start_paused = true)]
async fn empty_sessions_prove_and_retire_with_the_legacy_engine() {
    empty_sessions_retire(false).await;
}

#[tokio::test(start_paused = true)]
async fn empty_sessions_never_prove_foreign_or_unprepared_fresh_hops() {
    let _contexts = contexts();
    for dormant in [false, true] {
        for case in [
            "other_session",
            "resume",
            "wrong_expected",
            "empty_expected",
            "unnamed",
        ] {
            let (harness, path, old, bindings) = started_empty();
            let session = if case == "other_session" {
                OTHER_SESSION
            } else {
                NEW_SESSION
            };
            let bytes = if case == "unnamed" {
                row("after", "after")
            } else {
                session_row(session, "after")
            };
            let (_, new) = successor_empty(&path, &bytes);
            let expected = match case {
                "wrong_expected" => OTHER_SESSION,
                "empty_expected" => "",
                _ => NEW_SESSION,
            };
            let mode = if case == "resume" { "resume" } else { "fresh" };
            publish(&path, clear_end(&old, "nonce", 1));
            bound_empty(&bindings, &old, &new, expected, mode);
            let (mut sources, mut writer, ..) = empty_engine(&harness, bindings, dormant);
            sources.follow(&mut writer).unwrap();
            assert_eq!(
                successor(&harness, &old).proof,
                None,
                "{case}, dormant={dormant}: an empty binding or matching filename proves nothing"
            );
        }
    }
}
