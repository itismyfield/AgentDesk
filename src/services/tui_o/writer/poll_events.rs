use serde_json::Value;

pub(super) fn envelopes(value: &Value) -> Option<impl Iterator<Item = &str>> {
    let attachment = &value["attachment"];
    let envelopes = attachment["envelopes"].as_array().into_iter().flatten();
    (attachment["type"] == "poll_events").then_some(envelopes.filter_map(Value::as_str))
}

pub(super) fn settled_evals(value: &Value) -> Vec<(u64, bool)> {
    let (envelopes, result) = (envelopes(value), &value["toolUseResult"]);
    let counted = envelopes.is_none() && result["eventCount"].is_u64();
    let content = result["content"].as_str().filter(|_| counted);
    let events = envelopes.into_iter().flatten().chain(content);
    let outcome = |event: &str| {
        let (head, body) = event.split_once('>')?;
        let settled = head.contains(" kind=\"repl-eval\"") && head.contains(" status=\"settled\"");
        let eval = head.split_once(" eval=\"")?.1.split('"').next()?;
        let failed = body.lines().any(|line| line.starts_with("<error>"));
        settled.then_some((eval.parse().ok()?, failed))
    };
    let events = events.flat_map(|text| text.split("<event ").skip(1));
    events.filter_map(outcome).collect()
}
