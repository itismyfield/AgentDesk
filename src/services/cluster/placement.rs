use serde_json::Value;

pub(crate) struct PlacementEvidence {
    pub agent_default_matched: bool,
    pub preferred_labels_matched: bool,
    pub eligible_candidates: usize,
}

pub(crate) fn pick_intake_target(
    nodes: &[Value],
    preferred_labels: &[String],
    agent_default: bool,
    required: bool,
    leader_instance_id: &str,
) -> (Option<String>, PlacementEvidence) {
    let mut matching = Vec::new();
    let mut fallback = Vec::new();
    for node in nodes {
        let Some(id) = node["instance_id"].as_str() else {
            continue;
        };
        let status = node["status"]
            .as_str()
            .or_else(|| node["computed_status"].as_str());
        if status != Some("online") {
            continue;
        }
        let labels = node["labels"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if agent_default
            || preferred_labels
                .iter()
                .all(|label| labels.iter().any(|value| value == label.as_str()))
        {
            matching.push(id);
        } else if required {
            fallback.push(id);
        }
    }
    let preferred_labels_matched =
        !agent_default && !preferred_labels.is_empty() && !matching.is_empty();
    let eligible = if matching.is_empty() {
        fallback
    } else {
        matching
    };
    let evidence = PlacementEvidence {
        agent_default_matched: agent_default && !eligible.is_empty(),
        preferred_labels_matched,
        eligible_candidates: eligible.len(),
    };
    let target = eligible
        .into_iter()
        .min_by_key(|&id| (id == leader_instance_id, id))
        .map(str::to_owned);
    (target, evidence)
}
