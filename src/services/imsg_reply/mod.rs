//! iMessage reply contracts layered over durable origin admission.

pub mod admission;
pub mod agy_input;
pub mod audit_receipts;
pub mod episode;

use std::future::Future;
use std::sync::OnceLock;

use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::imsg_reply::{bind_episode, bind_queued, hand_back_busy, release_episode};
use crate::domain::human_input::{HumanInputDelivery, HumanInputError};

pub use admission::{AdmissionInput, AdmissionResponse};

/// The delivery error when a GUID could not be bound before an effect; nothing was delivered.
pub const UNBOUND: &str = "reply_unbound";

/// Marks a started turn's metadata as the admitted GUID's own, so its prompt carries the contract.
const STARTED_MARK: &str = "reply_contract";

/// An admitted iMessage being delivered; each delivery binds the GUID before its own effect.
#[derive(Clone)]
pub struct ReplyObligation {
    pool: PgPool,
    origin_id: String,
}

/// Only one committed row counts; a storage error reads as unbound.
fn committed(result: Result<bool, sqlx::Error>, step: &str) -> bool {
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, step, "iMessage reply binding not committed");
        false
    })
}

const CONTRACT_OPEN: &str = "[iMessage reply contract v1]";
const CONTRACT_CLOSE: &str = "[/iMessage reply contract]";

/// Single-quotes `value` for a POSIX shell, so the GUID stays one literal argument.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn render_contract(origin_id: &str) -> String {
    let quoted = shell_quote(origin_id);
    [
        CONTRACT_OPEN.to_string(),
        format!("origin: {origin_id}"),
        "진행 상태 회신:".to_string(),
        format!("  imsg_reply.py --origin {quoted}"),
        "최종 회신:".to_string(),
        format!("  imsg_reply.py --origin {quoted} --final"),
        "Discord 채널에 답변하는 것만으로 이 의무는 종료되지 않습니다.".to_string(),
        CONTRACT_CLOSE.to_string(),
    ]
    .join("\n")
}

/// The contract ahead of `text`, added only when the server-rendered block for this GUID is not
/// already there; a person's own `--origin` text never stands in for it.
fn prepend_contract(origin_id: &str, text: &str) -> String {
    let contract = render_contract(origin_id);
    if text.starts_with(&format!("{contract}\n")) {
        return text.to_string();
    }
    format!("{contract}\n\n{text}")
}

impl ReplyObligation {
    pub fn new(pool: PgPool, origin_id: &str) -> Self {
        let origin_id = origin_id.to_string();
        Self { pool, origin_id }
    }

    /// The text a busy pane receives: the contract, then the person's text unchanged.
    pub fn frame(&self, text: &str) -> String {
        prepend_contract(&self.origin_id, text)
    }

    pub fn contract(&self) -> String {
        render_contract(&self.origin_id)
    }

    pub fn mark_started(&self, metadata: Option<Value>) -> Option<Value> {
        let mut metadata = metadata.unwrap_or_else(|| json!({}));
        metadata["human_input"][STARTED_MARK] = json!("v1");
        Some(metadata)
    }

    pub async fn bind_episode(&self, episode: &str, nonce: Option<&str>) -> bool {
        let bound = bind_episode(&self.pool, &self.origin_id, episode, nonce).await;
        committed(bound, "episode")
    }

    pub async fn release_episode(&self, episode: &str) -> bool {
        let released = release_episode(&self.pool, &self.origin_id, episode).await;
        committed(released, "release")
    }

    pub async fn bind_queued(&self, queued_message_id: u64) -> bool {
        let queued = queued_message_id.to_string();
        committed(
            bind_queued(&self.pool, &self.origin_id, &queued).await,
            "queue",
        )
    }

    pub async fn hand_back(&self, episode: &str, nonce: &str, queued_message_id: u64) -> bool {
        let queued = queued_message_id.to_string();
        let handed = hand_back_busy(&self.pool, &self.origin_id, (episode, nonce), &queued);
        committed(handed.await, "handback")
    }
}

fn started_contract(source: Option<&str>, metadata: Option<&Value>) -> Option<String> {
    let human = metadata?.get("human_input")?;
    if source != Some("imessage") || human.get(STARTED_MARK) != Some(&json!("v1")) {
        return None;
    }
    human.get("origin_id")?.as_str().map(render_contract)
}

/// A started turn's reply context, led by the contract when its delivery marked the metadata.
pub fn with_started_contract(
    reply: Option<String>,
    source: Option<&str>,
    metadata: Option<&Value>,
) -> Option<String> {
    let Some(contract) = started_contract(source, metadata) else {
        return reply;
    };
    Some(reply.map_or_else(
        || contract.clone(),
        |reply| format!("{contract}\n\n{reply}"),
    ))
}

fn enabled_from_env() -> bool {
    crate::utils::env_flag("ADK_IMSG_OBLIGATIONS", false)
}

#[cfg(any(test, feature = "test-support"))]
pub fn parse_enabled(raw: Option<&str>) -> bool {
    crate::utils::parse_env_flag_for_test("ADK_IMSG_OBLIGATIONS", raw, false)
}

/// Cache the kill switch once so activation requires a process restart.
pub fn is_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(enabled_from_env)
}

pub fn enabled_for_source(enabled: bool, source: &str) -> bool {
    enabled && source.trim() == "imessage"
}

/// The iMessage route retains its reply binding and original admission source.
pub async fn deliver_once<A, AF, D, DF, S>(
    pool: &PgPool,
    input: &AdmissionInput<'_>,
    authorize: A,
    deliver: D,
    serialize: S,
) -> AdmissionResponse
where
    A: FnOnce() -> AF,
    AF: Future<Output = Result<(), HumanInputError>>,
    D: FnOnce() -> DF,
    DF: Future<Output = admission::AuditedDelivery>,
    S: FnOnce(Result<HumanInputDelivery, HumanInputError>) -> AdmissionResponse,
{
    admission::deliver_once(pool, input, "imessage", authorize, deliver, serialize).await
}

#[cfg(test)]
mod tests {
    use super::admission::request_hash;
    use super::*;

    #[test]
    fn obligations_flag_defaults_off_and_only_imessage_uses_it() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _restore = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock(
            "ADK_IMSG_OBLIGATIONS",
        );
        for (value, expected) in [
            (None, false),
            (Some(""), false),
            (Some("off"), false),
            (Some("garbage"), false),
            (Some("1"), true),
            (Some("TRUE"), true),
            (Some(" on "), true),
            (Some("yes"), true),
        ] {
            match value {
                Some(value) => unsafe { std::env::set_var("ADK_IMSG_OBLIGATIONS", value) },
                None => unsafe { std::env::remove_var("ADK_IMSG_OBLIGATIONS") },
            }
            assert_eq!(enabled_from_env(), expected);
        }
        assert!(enabled_for_source(true, " imessage "));
        assert!(!enabled_for_source(false, "imessage"));
        assert!(!enabled_for_source(true, "discord"));
        assert!(!enabled_for_source(true, "iMessage"));
    }

    #[test]
    fn s1b_started_contract_leads_only_a_marked_imessage_start() {
        let metadata = json!({"human_input": {"source": "imessage", "origin_id": "p:0/G"}});
        let marked = json!({"human_input": {
            "source": "imessage", "origin_id": "p:0/G", STARTED_MARK: "v1",
        }});
        let retry = Some("retry context".to_string());
        let lead = |source, metadata| with_started_contract(retry.clone(), source, metadata);
        assert_eq!(lead(Some("imessage"), Some(&metadata)), retry);
        assert_eq!(lead(Some("external"), Some(&marked)), retry);
        let contract = render_contract("p:0/G");
        assert_eq!(
            lead(Some("imessage"), Some(&marked)),
            Some(format!("{contract}\n\nretry context"))
        );
        let alone = with_started_contract(None, Some("imessage"), Some(&marked));
        assert_eq!(alone, Some(contract));
    }

    #[test]
    fn hash_tracks_delivered_text_and_canonical_identity() {
        let mut input = AdmissionInput {
            origin_id: "Case-Preserved-GUID",
            agent_id: "agent-a",
            provider: "claude",
            channel_id: 7,
            author_id: 9,
            source: " imessage ",
            text: " text \n",
        };
        let hash = request_hash(&input);
        input.source = "imessage";
        input.text = "text";
        assert_eq!(request_hash(&input), hash);
        input.text = "text changed";
        assert_ne!(request_hash(&input), hash);
        input.text = "text";
        input.author_id = 10;
        assert_ne!(request_hash(&input), hash);
        input.author_id = 9;
        input.channel_id = 8;
        assert_ne!(request_hash(&input), hash);
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn the_v1_contract_names_the_guid_and_both_reply_commands() {
        assert_eq!(
            render_contract("p:0/ABCD-1234"),
            "[iMessage reply contract v1]\n\
             origin: p:0/ABCD-1234\n\
             진행 상태 회신:\n  imsg_reply.py --origin 'p:0/ABCD-1234'\n\
             최종 회신:\n  imsg_reply.py --origin 'p:0/ABCD-1234' --final\n\
             Discord 채널에 답변하는 것만으로 이 의무는 종료되지 않습니다.\n\
             [/iMessage reply contract]"
        );
        let hostile = render_contract("a'b; touch x $(id)");
        assert!(hostile.contains("--origin 'a'\\''b; touch x $(id)' --final"));
    }

    #[test]
    fn p1_2_d_contract_rendered_exactly_once() {
        let guid = "p:0/GUID-ONCE";
        let human = "please run imsg_reply.py --origin 'p:0/GUID-ONCE' --final yourself";
        let once = prepend_contract(guid, human);
        assert_eq!(once, format!("{}\n\n{human}", render_contract(guid)));
        assert_eq!(prepend_contract(guid, &once), once);
        assert_eq!(once.matches("[iMessage reply contract v1]").count(), 1);
        let other = prepend_contract("p:0/OTHER", &once);
        assert_eq!(other.matches("[iMessage reply contract v1]").count(), 2);
    }
}
