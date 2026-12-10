pub(crate) mod utils {
    pub(crate) mod redact {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/utils/redact.rs"));
    }
}

pub mod services {
    pub mod decision_gate {
        pub mod capture_parser {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/decision_gate_acceptance/capture_parser.rs"
            ));
        }
        use capture_parser::types;
        pub(crate) use types::Question;

        pub(crate) mod runtime {
            use super::types::{DecisionRequest, Feature, Question, Scope};

            mod request {
                include!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/services/decision_gate/runtime/request.rs"
                ));
            }

            pub(crate) fn choice_body(question: Question) -> serde_json::Value {
                request::body(&DecisionRequest {
                    scope: Scope {
                        feature: Feature::Api,
                        repository: Some("ADK".into()),
                    },
                    template_version: "raw_contract_v1".into(),
                    input_text: "Synthetic contract capture. Host A is idle, Host B is full. No duplicate synthetic issue. Urgency medium.".into(),
                    question,
                })
                .expect("fixed capture question")
            }
        }
    }
}
