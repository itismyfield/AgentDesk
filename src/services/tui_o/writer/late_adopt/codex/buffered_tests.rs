use super::super::{PrefixClass, buffered};
use super::*;
use std::io::Write;

fn first() -> Vec<String> {
    vec![meta("parent"),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}).to_string(),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}).to_string()]
}

fn body() -> Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"body","content":[{"type":"output_text","text":"answer"}]}})
}

fn end(turn: Option<&str>) -> Value {
    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}})
}

#[test]
fn buffered_growth_keeps_known_bytes_and_a_closed_turn_never_accepts_new_activity() {
    let mut lines = first();
    lines.push(body().to_string());
    let file = rollout(&lines, "");
    let Verdict::Eligible(checked) = buffered(&file.source) else {
        panic!("valid prefix")
    };
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file.source.path)
            .unwrap(),
        "{}",
        end(Some("t1"))
    )
    .unwrap();
    checked.preserved_in(&file.source).unwrap();
    assert!(
        matches!(buffered(&file.source), Verdict::Eligible(ref now) if now != &checked && matches!(now.class, PrefixClass::Buffered { closed: true, .. }))
    );
    for activity in [
        body(),
        end(Some("t1")),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"hi"}}),
    ] {
        let mut closed = lines.clone();
        closed.push(end(Some("t1")).to_string());
        closed.push(activity.to_string());
        assert!(matches!(
            buffered(&rollout(&closed, "").source),
            Verdict::Refuse(_)
        ));
    }
    let changed = std::fs::read_to_string(&file.source.path)
        .unwrap()
        .replace("answer", "mutate");
    std::fs::write(&file.source.path, changed).unwrap();
    assert!(matches!(
        checked.preserved_in(&file.source),
        Err(Verdict::Refuse(_))
    ));
}

#[test]
fn an_async_message_is_first_turn_output_only_when_it_names_that_turn() {
    for (turn, eligible) in [(Some("t1"), true), (None, false), (Some("t2"), false)] {
        let mut row = json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"AgentMessage","id":"call_example","delivery":"async",
                "content":[{"type":"Text","text":"example"}]}}});
        if let Some(turn) = turn {
            row["payload"]["turn_id"] = turn.into();
        }
        let mut lines = first();
        lines.push(row.to_string());
        assert_eq!(
            matches!(buffered(&rollout(&lines, "").source), Verdict::Eligible(_)),
            eligible,
            "{turn:?}"
        );
    }
}
