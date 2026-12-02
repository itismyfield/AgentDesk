//! The `decision` command line, and the order an ask keeps: capability on disk, then the request.
use super::*;
use serde_json::json;

#[derive(clap::Parser)]
struct Probe {
    #[command(flatten)]
    args: DecisionArgs,
}

#[test]
fn decision_cli_takes_ask_with_a_json_file_and_get_with_an_id() {
    use clap::Parser;
    let parsed =
        |args: &[&str]| Probe::try_parse_from(args.iter().copied()).map(|probe| probe.args.command);
    assert!(matches!(
        parsed(&["decision", "ask", "--json-file", "-"]),
        Ok(DecisionCommand::Ask { json_file }) if json_file == "-"
    ));
    assert!(matches!(
        parsed(&["decision", "get", "7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e"]),
        Ok(DecisionCommand::Get { .. })
    ));
    assert!(parsed(&["decision", "ask"]).is_err());
}

/// Asks that start together for one new request all present the same capability: nobody reads
/// a capability file that is still being written.
#[test]
fn decision_asks_that_race_for_a_new_capability_agree_on_one() {
    let root = tempfile::tempdir().unwrap();
    for round in 0..64 {
        let key = format!("race-{round}");
        let body = json!({"agent_id": "asker", "target": {"channel_id": "7"}, "ref": key});
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let racers: Vec<_> = (0..8)
            .map(|_| {
                let (start, root, body) = (start.clone(), root.path().to_path_buf(), body.clone());
                std::thread::spawn(move || {
                    start.wait();
                    ask(&root, &body, |capability| Ok(capability.to_string()))
                })
            })
            .collect();
        let cap = std::time::Duration::from_secs(30);
        let sent: Vec<Result<String, String>> = (racers.into_iter())
            .map(|racer| crate::test_support::wait::join_within(racer, cap))
            .collect();
        let first = sent[0].clone().expect("the first asker got a capability");
        assert!(
            sent.iter().all(|one| one.as_ref() == Ok(&first)),
            "{round}: {sent:?}"
        );
    }
}
