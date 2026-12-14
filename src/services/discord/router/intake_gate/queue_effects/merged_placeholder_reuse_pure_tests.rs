use agentdesk::router_test_support::intake_gate::queue_effects::{
    MessageId, pick_reusable_merged_placeholder,
};
use std::collections::HashMap;

#[test]
fn second_merged_followup_reuses_rekeyed_card() {
    // After B merged and re-keyed CA under B, a third follow-up C merges:
    // source ids [A, B, C], only B currently owns the card.
    let a = MessageId::new(800_000_000_000_001);
    let b = MessageId::new(800_000_000_000_002);
    let c = MessageId::new(800_000_000_000_003);
    let card = MessageId::new(700_000_000_000_001);
    let map: HashMap<MessageId, MessageId> = [(b, card)].into_iter().collect();

    let picked = pick_reusable_merged_placeholder(&[a, b, c], c, |id| map.get(&id).copied());

    assert_eq!(picked, Some((b, card)));
}
