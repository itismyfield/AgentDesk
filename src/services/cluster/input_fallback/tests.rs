use super::*;

fn snapshot(home: Home<'_>) -> Snapshot<'_> {
    Snapshot {
        fixed: false,
        home,
        pair: ["A", "B"],
        availability: [Availability::Unavailable, Availability::Available],
        gateway: Some("B"),
    }
}

#[test]
fn staged_input_recovers_after_gateway_gap_without_new_input() {
    let staged = ("source-42", "원래 본문", vec!["bundle:sha256:original"]);
    let preserved = staged.clone();
    let mut value = snapshot(Home::Known("A"));
    value.gateway = None;
    assert_eq!(choose_target(&value), Target::Held(Held::NoGateway));
    assert_eq!(staged, preserved);
    value.gateway = Some("B");
    let resumed = match choose_target(&value) {
        Target::Selected(target) => Some((target, staged)),
        Target::Held(_) => None,
    };
    assert_eq!(resumed, Some(("B", preserved)));
}
