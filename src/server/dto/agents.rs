use crate::services::agents::serialization::{AgentSkillView, DispatchedSessionView};
use serde::Serialize;
use serde_json::Value;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentSkillsResponse {
    pub skills: Vec<AgentSkillView>,
    #[serde(rename = "sharedSkills")]
    pub shared_skills: Vec<AgentSkillView>,
    #[serde(rename = "totalCount")]
    pub total_count: usize,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentDispatchedSessionsResponse {
    pub sessions: Vec<DispatchedSessionView>,
}

#[derive(Debug, Serialize)]
pub struct AgentTimelineResponse {
    pub events: Vec<Value>,
}

#[derive(Debug, Serialize)]
pub struct AgentTranscriptsResponse {
    pub agent_id: String,
    pub transcripts: Vec<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_container_response_shapes_are_stable() {
        let skills = serde_json::to_value(AgentSkillsResponse {
            skills: vec![crate::services::agents::serialization::agent_skill(
                "skill-1".into(),
                None,
                None,
                None,
                None,
                None,
            )],
            shared_skills: Vec::new(),
            total_count: 1,
        })
        .unwrap();
        assert_eq!(
            skills,
            json!({
                "skills": [{"id": "skill-1","name":null,"description":null,"source_path":null,"trigger_patterns":null,"updated_at":null}],
                "sharedSkills": [],
                "totalCount": 1,
            })
        );

        let transcripts = serde_json::to_value(AgentTranscriptsResponse {
            agent_id: "agent-1".to_string(),
            transcripts: vec![json!({"turn_id": "turn-1"})],
        })
        .unwrap();
        assert_eq!(
            transcripts,
            json!({
                "agent_id": "agent-1",
                "transcripts": [{"turn_id": "turn-1"}],
            })
        );
    }
}
