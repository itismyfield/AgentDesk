use serde_json::Value;

pub(super) fn envelopes(value: &Value) -> Option<impl Iterator<Item = &str>> {
    let attachment = &value["attachment"];
    let envelopes = attachment["envelopes"].as_array().into_iter().flatten();
    (attachment["type"] == "poll_events").then_some(envelopes.filter_map(Value::as_str))
}

fn settled_eval(head: &str) -> Option<u64> {
    if !head.contains(" kind=\"repl-eval\"") || !head.contains(" status=\"settled\"") {
        return None;
    }
    let eval = head.split_once(" eval=\"")?.1.split_once('"')?.0;
    eval.parse().ok()
}

pub(super) fn settled_wake(text: &str) -> bool {
    let Some((head, tail)) = text.trim().split_once('>') else {
        return false;
    };
    let single = tail.is_empty()
        || tail
            .split_once("</event>")
            .is_some_and(|(_, rest)| rest.is_empty());
    single && head.starts_with("<event kind=\"repl-eval\" ") && settled_eval(head).is_some()
}

pub(super) fn settled_evals(value: &Value) -> Vec<(u64, bool)> {
    let (envelopes, result) = (envelopes(value), &value["toolUseResult"]);
    let counted = envelopes.is_none() && result["eventCount"].is_u64();
    let content = result["content"].as_str().filter(|_| counted);
    let events = envelopes.into_iter().flatten().chain(content);
    let outcome = |event: &str| {
        let (head, body) = event.split_once('>')?;
        let eval = settled_eval(head)?;
        let failed = body.lines().any(|line| line.starts_with("<error>"));
        Some((eval, failed))
    };
    let events = events.flat_map(|text| text.split("<event ").skip(1));
    events.filter_map(outcome).collect()
}
