use clap::{Args, Subcommand};
use serde_json::Value;

mod owner_cache;

use crate::services::chat::decisions::requester::HEADER;

#[derive(Args)]
#[command(about = "Ask the operator to decide, and read, answer or close the request")]
pub(crate) struct DecisionArgs {
    #[command(subcommand)]
    command: DecisionCommand,
}

#[derive(Subcommand)]
pub(crate) enum DecisionCommand {
    #[command(
        about = "Ask in the forum only by default. For private decisions about memory cleanup, family, email, health or accounts, set recipient to {\"dm_only\":\"owner\"} to send only a DM. With record_only: true, get reads the answer and no session receives it."
    )]
    Ask {
        /// Path of the request JSON, or `-` for stdin
        #[arg(
            long,
            help = "Request JSON path or - for stdin. images: up to 4 {file, caption?, place?}. file is a local static PNG/JPEG path relative to the working directory, max 2 MiB and 16 megapixels each. caption is alt text (1–1024 UTF-16 units). place: context, option:<key>, or omit for end. recipient: Discord user ID to mention and take the answer from, the owner or one of the posting bot's allowed_user_ids; omit for the owner. multiple: true lets the answer take any number of up to 25 options; recommended: true marks the options its 추천대로 button confirms."
        )]
        json_file: String,
    },
    /// Read one Decision request
    Get {
        /// The request's ref, or the id the ask answered
        request: String,
    },
    #[command(about = "Reply on each available decision card")]
    Reply {
        /// The request's ref, or the id the ask answered
        request: String,
        body: String,
        /// Names this reply when the same text is meant twice
        #[arg(long)]
        key: Option<String>,
    },
    /// Close the request with its conclusion
    Close {
        /// The request's ref, or the id the ask answered
        request: String,
        conclusion: String,
    },
    #[command(
        about = "Record one or more selected decisions in order without mentions. Repeat REQUEST BODY for each result"
    )]
    Result {
        #[arg(required = true, num_args = 2.., value_names = ["REQUEST", "BODY"])]
        pairs: Vec<String>,
    },
}

pub(crate) fn run(args: DecisionArgs) -> Result<(), String> {
    let root = crate::config::runtime_root().ok_or("decision: no runtime root")?;
    let (base, read) = (super::client::api_base(), super::client::LOCAL_POST_READ);
    let unanswered = |error| format!("decision: no answer from {base}: {error:?}");
    match args.command {
        DecisionCommand::Ask { json_file } => {
            let body = read_body(&json_file)?;
            let mut presented = None;
            let (status, reply) = ask(&root, &body, |capability| {
                presented = Some(capability.to_string());
                let owner = Some((HEADER, capability));
                super::client::post_local_with(&base, "/api/decisions", &body, read, owner)
                    .map_err(unanswered)
            })?;
            print(&reply);
            let remembered = remember(&root, &body, &reply, presented.as_deref());
            match status {
                201 | 202 => remembered,
                status => Err(format!("decision ask: HTTP {status}")),
            }
        }
        DecisionCommand::Get { request } => {
            answered(owned(&root, &request, |path, capability| {
                super::client::get_local_with(&base, path, read, (HEADER, capability))
                    .map_err(unanswered)
            })?)
        }
        DecisionCommand::Reply { request, body, key } => {
            let body = serde_json::json!({"body": body, "idempotency_key": key});
            answered(owned(&root, &request, |path, capability| {
                let (path, owner) = (format!("{path}/reply"), Some((HEADER, capability)));
                super::client::post_local_with(&base, &path, &body, read, owner).map_err(unanswered)
            })?)
        }
        DecisionCommand::Result { pairs } => results(&root, &pairs, |path, owner, body| {
            let owner = Some((HEADER, owner));
            let reply = super::client::post_local_with(&base, path, body, read, owner);
            answered(reply.map_err(unanswered)?)
        }),
        DecisionCommand::Close {
            request,
            conclusion,
        } => {
            let body = serde_json::json!({"body": conclusion});
            answered(owned(&root, &request, |path, capability| {
                let (path, owner) = (format!("{path}/close"), Some((HEADER, capability)));
                super::client::post_local_with(&base, &path, &body, read, owner).map_err(unanswered)
            })?)
        }
    }
}

fn results(
    root: &std::path::Path,
    pairs: &[String],
    mut post: impl FnMut(&str, &str, &Value) -> Result<(), String>,
) -> Result<(), String> {
    let (pairs, rest) = pairs.as_chunks::<2>();
    if !rest.is_empty() || pairs.is_empty() {
        return Err("decision result: supply a request and one-line body for each result".into());
    }
    for (i, [request, body]) in pairs.iter().enumerate() {
        owned(root, request, |path, capability| {
            post(
                &format!("{path}/result"),
                capability,
                &serde_json::json!({"body": body}),
            )
        })
        .map_err(|error| format!("decision result #{}: {error}", i + 1))?;
    }
    Ok(())
}

fn answered((status, reply): (u16, Value)) -> Result<(), String> {
    print(&reply);
    match status {
        200 | 202 => Ok(()),
        status => Err(format!("decision: HTTP {status}")),
    }
}

pub(super) fn ask<T>(
    root: &std::path::Path,
    body: &Value,
    send: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, String> {
    let scope = owner_cache::Scope::of(body)?;
    let capability = owner_cache::prepare(root, &scope)?;
    send(&capability)
}

pub(super) fn remember(
    root: &std::path::Path,
    body: &Value,
    reply: &Value,
    capability: Option<&str>,
) -> Result<(), String> {
    let id = reply["request_id"].as_str().map(uuid::Uuid::parse_str);
    match (id, capability) {
        (Some(Ok(id)), Some(capability)) => {
            let request_ref = body["ref"].as_str().unwrap_or_default();
            owner_cache::remember(root, (id, request_ref), capability)
        }
        _ => Err("decision ask: the answer names no request".into()),
    }
}

pub(crate) fn owned<T>(
    root: &std::path::Path,
    request: &str,
    send: impl FnOnce(&str, &str) -> Result<T, String>,
) -> Result<T, String> {
    let id = owner_cache::named(root, request)?;
    let capability = owner_cache::of_request(root, id)?;
    send(&format!("/api/decisions/{id}"), &capability)
}

fn read_body(path: &str) -> Result<Value, String> {
    let mut body = super::utils::read_json(path, "decision ask")?;
    crate::services::chat::decisions::images::upload(&mut body, std::path::Path::new("."))?;
    Ok(body)
}

fn print(reply: &Value) {
    let pretty = serde_json::to_string_pretty(reply).unwrap_or_else(|_| reply.to_string());
    println!("{pretty}");
}

#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;
