use super::*;

#[test]
fn editor_refuses_invalid_duplicate_and_non_boolean_policy() {
    for raw in [
        "[session]\nresume_agents_on_restore=true\nresume_agents_on_restore=false\n",
        "[session",
        "[session]\nresume_agents_on_restore='true'\n",
        "[session]\nresume_agents_on_restore=1\n",
        "session = false\n",
    ] {
        assert!(
            candidate(raw).is_err(),
            "invalid_policy_refusal_contract: {raw}"
        );
    }
}
