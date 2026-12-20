use super::*;

#[test]
fn completion_or_pane_replacement_during_preparation_cannot_open_a_new_turn() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for replaced in [false, true] {
        let fake = Fake::new();
        if replaced {
            fake.flag("replace_pane");
        } else {
            fs::write(
                fake.dir.path().join("on_load"),
                ended("task_complete", Some(T)),
            )
            .unwrap();
        }
        let ledger = FakeLedger::default();
        let expected = if replaced {
            Veto::PaneUnavailable
        } else {
            Veto::NotBusy
        };
        assert_eq!(fake.run(&ledger), Outcome::NotSent(expected));
        assert_eq!((fake.calls("paste-buffer"), fake.enters()), (0, 0));
        assert_eq!(ledger.withdrawn.get(), 1);
    }
}
