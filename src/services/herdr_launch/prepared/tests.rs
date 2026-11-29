use super::*;

#[test]
fn create_facts_distinguish_not_sent_from_unknown_effects() {
    let confirmed = HerdrCreateOutcome::Created {
        pane_id: "p1".into(),
    };
    let unconfirmed = HerdrCreateOutcome::CreatedUnconfirmed {
        pane_id: "p2".into(),
        detail: "command confirmation lost".into(),
    };
    let invalid = HerdrCreateOutcome::Created {
        pane_id: " ".into(),
    };
    let lost = HerdrCreateOutcome::Indeterminate("create confirmation lost".into());
    let unsent = HerdrCreateOutcome::NotSent("connect refused".into());

    for (reply, fact) in [
        (Some(&confirmed), Fact::CreateConfirmed),
        (Some(&unconfirmed), Fact::CreateUnconfirmed),
        (Some(&invalid), Fact::CreateIndeterminate),
        (Some(&lost), Fact::CreateIndeterminate),
        (Some(&unsent), Fact::CreateNotSent),
        (None, Fact::CreateWorkerUnobserved),
    ] {
        assert_eq!(create_fact(reply), fact, "{reply:?}");
    }
}
