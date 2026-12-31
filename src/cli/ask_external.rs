use std::io::Read;
use std::time::{Duration, Instant};

use clap::Args;
use serde_json::{Value, json};
use uuid::Uuid;

use super::client::{LocalPostError, api_base, post_local};

const POLL: Duration = Duration::from_secs(3);
const MAX_READ: Duration = Duration::from_secs(10);
const UNFINISHED_EXIT: i32 = 75;

#[derive(Args)]
pub(crate) struct AskExternalArgs {
    #[arg(long, help = "Calling agent id, listed in remote_agents.callers")]
    from: String,
    #[arg(
        long,
        default_value = "dot",
        help = "Service allowed for this caller (Grok Bot and pickup accounts only search and read)"
    )]
    service: String,
    #[arg(
        long,
        required_unless_present = "request_id",
        help = "Question text, or - to read it from stdin and keep it out of the process list"
    )]
    message: Option<String>,
    #[arg(
        long,
        help = "Request to keep waiting for. Add the same --message if the server never stored it"
    )]
    request_id: Option<Uuid>,
    #[arg(
        long,
        default_value_t = 90,
        value_parser = clap::value_parser!(u64).range(0..=600),
        help = "Seconds to wait for the final answer"
    )]
    wait: u64,
}

enum Outcome {
    Final,
    Unfinished,
}

pub(crate) fn run(args: AskExternalArgs) -> Result<(), String> {
    match wait_for_answer(args)? {
        Outcome::Final => Ok(()),
        Outcome::Unfinished => std::process::exit(UNFINISHED_EXIT),
    }
}

fn question_text(message: String) -> Result<String, String> {
    if message != "-" {
        return Ok(message);
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| format!("cannot read the question from stdin: {error}"))?;
    Ok(text)
}

fn wait_for_answer(args: AskExternalArgs) -> Result<Outcome, String> {
    let base = api_base();
    let agent = super::utils::encode_url_component(&args.from);
    let path = format!("/api/agents/{agent}/remote-requests");
    let recheck = args.message.is_none();
    let request_id = args.request_id.unwrap_or_else(Uuid::new_v4);
    let mut body = json!({"request_id": request_id});
    if let Some(message) = args.message {
        body["service"] = args.service.into();
        body["text"] = question_text(message)?.into();
    }
    eprintln!("request_id={request_id}");
    let until = Instant::now() + Duration::from_secs(args.wait);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let read = left.clamp(Duration::from_secs(1), MAX_READ);
        let seen = match post_local(&base, &path, &body, read) {
            Ok((200, call)) => {
                if body["request_id"] != call["request_id"] {
                    let joined = call["request_id"].as_str().unwrap_or_default();
                    eprintln!("joined open request_id={joined}");
                }
                body = json!({"request_id": call["request_id"]});
                Ok(call)
            }
            Ok((503, reply)) => Err(super::utils::reply_error(&reply, "ask-external", 503)),
            Ok((status, reply)) => {
                return Err(super::utils::reply_error(&reply, "ask-external", status));
            }
            Err(LocalPostError::Transport(error) | LocalPostError::Body(error)) => Err(error),
            Err(LocalPostError::NotLoopback) => {
                return Err("loopback Full server required".into());
            }
            Err(LocalPostError::Redirect(_)) => {
                return Err("loopback API redirect rejected".into());
            }
        };
        let left = until.saturating_duration_since(Instant::now());
        if let Ok(call) = &seen
            && let Some(outcome) = settled(call, recheck && !left.is_zero())
        {
            super::client::print_json(call);
            return outcome;
        }
        if left.is_zero() {
            match seen {
                Ok(call) => super::client::print_json(&call),
                Err(error) => eprintln!("no usable answer from the server: {error}"),
            }
            return Ok(Outcome::Unfinished);
        }
        std::thread::sleep(left.min(POLL));
    }
}

fn settled(call: &Value, wait_for_late: bool) -> Option<Result<Outcome, String>> {
    match call["state"].as_str() {
        Some("registered" | "waiting_for_pickup" | "not_started" | "progress") => None,
        Some("final") if call["reply"].is_string() => Some(Ok(Outcome::Final)),
        Some("final") => Some(Err("the answer is no longer stored".into())),
        Some("timed_out" | "delivery_unknown") if wait_for_late && call["service"] == "grokbot" => None,
        Some("timed_out") if call["service"] == "grokbot" => {
            let message = match call["reason"].as_str() {
                Some("not_started" | "start_unconfirmed") => "상대가 시작했는지 확인하지 못했어요.",
                _ => "답변을 기다릴 시간이 지났어요.",
            };
            Some(Err(format!("{message} 늦게 온 답은 같은 요청 번호로 확인해 주세요.")))
        }
        Some("reply_too_long") => Some(Err(
            "Grok Bot reply_too_long: the answer exceeded 8000 UTF-16 units.".into()
        )),
        Some("reply_rejected") => Some(Err(
            "Grok Bot reply_rejected: the answer was empty, contained a NUL or included a registered secret.".into()
        )),
        Some("registration_failed") if call["service"] == "grokbot" => Some(Err(
            "Grok Bot registration_failed. Check grok send/read, the signed-in desktop app and the dedicated bot's availability.".into()
        )),
        Some("delivery_unknown") if call["service"] == "grokbot" => Some(Err(
            "Grok Bot delivery_unknown: could not confirm delivery or match the answer. Check the same request ID for a late answer before sending again.".into()
        )),
        state => Some(Err(format!(
            "the external agent did not answer: {}",
            state.unwrap_or("unknown state")
        ))),
    }
}
