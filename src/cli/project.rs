use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use adk_runtime::services::tui_prompt_dedupe::binding_context::inherited_execution_nonce;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::domain::pipeline::{NODE_STRAINED, WaitReason};

use super::client::transport::{
    LOCAL_POST_READ, LocalPostError, Sent, get_local_with, local_request, post_local_with,
};
use super::utils::{encode_url_component, read_json, reply_error};

const AGENT: &str = "x-agent-id";
const SEAT_POLL: Duration = Duration::from_secs(3);
const SEAT_READ: Duration = Duration::from_secs(20);
const SERVER_RETURN: Duration = Duration::from_secs(300);

#[derive(Args)]
#[command(about = "Do the work a project stage assigned")]
pub(crate) struct ProjectArgs {
    #[command(subcommand)]
    command: ProjectCommand,
}

#[derive(Subcommand)]
enum ProjectCommand {
    #[command(
        about = "Show each item's current stage, elapsed time, last move, reason, next check and decision link"
    )]
    Status {
        project: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Read or submit one run", subcommand)]
    Run(RunCommand),
    #[command(about = "Store a file a run made", subcommand)]
    Artifact(ArtifactCommand),
    #[command(about = "Change one item", subcommand)]
    Item(ItemCommand),
    #[command(about = "Ask the operator before a stage starts")]
    Ask {
        project: String,
        item: String,
        #[arg(long)]
        stage: String,
        #[arg(long, default_value = "", help = "Element key of a repeated stage")]
        key: String,
        #[arg(long, help = "Your agent ID")]
        agent: String,
        #[arg(
            help = "JSON path or - for stdin: {question, options: [{key, label, detail?, ends_item?}]}. Only ends_item: true ends the item"
        )]
        file: String,
    },
}

#[derive(Subcommand)]
enum RunCommand {
    #[command(about = "Show the work, criteria, inputs, earlier failures and report form")]
    Show { id: Uuid },
    #[command(about = "Submit the report")]
    Submit {
        id: Uuid,
        #[arg(long, help = "Your agent ID")]
        agent: String,
        #[arg(long, help = "Token the assignment gave")]
        token: Option<String>,
        #[arg(help = "Report JSON path or - for stdin")]
        file: String,
    },
    #[command(about = "Take a registered resource for this session, waiting until it is free")]
    Acquire(Seat),
    #[command(about = "Give back a resource this session took")]
    Release(Seat),
}

#[derive(Args)]
struct Seat {
    #[arg(
        value_name = "RUN_OR_RESOURCE",
        help = "Run the assignment gave, or only the resource to take it as this agent session"
    )]
    first: String,
    #[arg(requires = "token", help = "Name registered under projects.resources")]
    resource: Option<String>,
    #[arg(long, help = "Your agent ID")]
    agent: String,
    #[arg(long, requires = "resource", help = "Token the assignment gave")]
    token: Option<String>,
}

impl Seat {
    fn send(
        &self,
        base: &str,
        action: &str,
        read: Duration,
    ) -> Result<(u16, Value), LocalPostError> {
        let (run, body) = match &self.resource {
            Some(name) => (
                self.first.as_str(),
                json!({"token": self.token, "resource": name, "action": action}),
            ),
            None => {
                let execution = inherited_execution_nonce().unwrap_or_default();
                let body =
                    json!({"execution": execution, "resource": self.first, "action": action});
                ("session", body)
            }
        };
        let path = format!("/api/project-runs/{run}/resource");
        post_local_with(base, &path, &body, read, Some((AGENT, &self.agent)))
    }

    fn checked(self) -> Result<Self, String> {
        if self.resource.is_some() {
            Uuid::parse_str(&self.first).map_err(|error| format!("{}: {error}", self.first))?;
        }
        Ok(self)
    }

    fn acquire(&self, base: &str) -> Result<(u16, Value), LocalPostError> {
        let (mut heard, mut told) = (None, None);
        loop {
            let answer = self.send(base, "acquire", SEAT_READ);
            let down = !matches!(answer, Ok((0..500, _)));
            if down {
                if heard.is_none_or(|at: Instant| at.elapsed() >= SERVER_RETURN) {
                    return answer;
                }
            } else if let Ok((200, reply)) = &answer
                && reply["held"] == false
            {
                let wait = if reply["reason"] == NODE_STRAINED {
                    WaitReason::NodeStrained.label().to_owned()
                } else {
                    let name = self.resource.as_ref().unwrap_or(&self.first);
                    let holders = reply["holders"].as_str().unwrap_or("먼저 온 순서");
                    format!("{name} 자원이 비기를 기다립니다. 지금 쓰는 쪽: {holders}")
                };
                if told.as_ref() != Some(&wait) {
                    eprintln!("{wait}");
                    told = Some(wait);
                }
                heard = Some(Instant::now());
            } else {
                return answer;
            }
            std::thread::sleep(SEAT_POLL);
        }
    }
}

#[derive(Subcommand)]
enum ItemCommand {
    #[command(
        about = "Send one finished stage back to be made again, or run one failed tool stage again"
    )]
    Redo {
        project: String,
        item: String,
        #[arg(
            long,
            help = "Stage that made the result, or the tool stage that failed"
        )]
        stage: String,
        #[arg(long, default_value = "", help = "Element key of a repeated stage")]
        key: String,
        #[arg(long, help = "What the next round has to fix")]
        reason: String,
        #[arg(long, help = "Your agent ID")]
        agent: String,
    },
    #[command(about = "Hold an item until a condition is met, or clear the hold")]
    Wait {
        project: String,
        item: String,
        #[arg(long, value_parser = ["blocked", "failed"], requires = "text")]
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        reason: Option<String>,
        #[arg(long, requires = "reason", help = "1 to 300 characters")]
        text: Option<String>,
        #[arg(long, requires = "reason", value_parser = str::parse::<Value>)]
        #[arg(
            help = "JSON: {kind: after, at, automatic: quota|scheduled|user_time, why, optional earlier: item_released or deployment} requires owner review, {kind: item_released, uid, required_result}, {kind: deployment, run_id}, {kind: issue_closed, repo: owner/repo, issue_number}, or {kind: decision, request_id, option, optional after, optional owner_device: true}; link human waits to a published decision; without a condition the operator is asked"
        )]
        condition: Option<Value>,
        #[arg(long, help = "Remove the hold")]
        clear: bool,
        #[arg(long, help = "Your agent ID")]
        agent: String,
    },
}

#[derive(Subcommand)]
enum ArtifactCommand {
    #[command(about = "Upload a file and print its hash")]
    Put {
        #[arg(long, help = "Your agent ID")]
        agent: String,
        #[arg(long, default_value = "application/octet-stream")]
        media: String,
        file: PathBuf,
    },
}

pub(crate) fn run(base: &str, args: ProjectArgs) -> Result<(), String> {
    let brief = matches!(&args.command, ProjectCommand::Status { json: false, .. });
    let (status, reply) = send(base, args)?;
    if brief && status == 200 {
        print!("{}", format_status(&reply)?);
    } else {
        println!("{reply:#}");
    }
    match status {
        200..300 => Ok(()),
        status => Err(reply_error(&reply, "project", status)),
    }
}

pub(crate) fn format_status(reply: &Value) -> Result<String, String> {
    let clean = |value: &Value| {
        value
            .as_str()
            .unwrap_or("-")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
    };
    let brief = |value: &Value| {
        let mut text = clean(value);
        if let Some((end, _)) = text.char_indices().nth(60) {
            text.truncate(end);
            text.push('…');
        }
        text
    };
    let at = |value: &Value| {
        let at = value
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
        at.map_or_else(
            || "-".to_owned(),
            |at| {
                let at = at.with_timezone(&chrono_tz::Asia::Seoul);
                at.format("%m-%d %H:%M").to_string()
            },
        )
    };
    let items = reply["items"]
        .as_array()
        .ok_or("project status: invalid response")?;
    let mut lines = vec![format!(
        "{} ({})",
        clean(&reply["project"]["name"]),
        clean(&reply["project"]["id"])
    )];
    for goal in reply["project"]["goals"].as_array().into_iter().flatten() {
        let measured = goal["measured"]
            .as_f64()
            .map_or_else(|| "아직 잰 값 없음".into(), |v| format!("잰 값 {v}"));
        lines.push(format!(
            "{} {} {} | {measured} | {}",
            clean(&goal["text"]),
            clean(&goal["op"]),
            goal["value"],
            clean(&goal["status"])
        ));
    }
    for item in items {
        let seconds = item["elapsed_seconds"]
            .as_u64()
            .ok_or("project status: invalid elapsed time")?;
        lines.push(format!(
            "{} {} | {} ({}) | {}h {:02}m | {} | {}",
            clean(&item["id"]),
            brief(&item["title"]),
            clean(&item["stage"]),
            clean(&item["status"]),
            seconds / 3600,
            seconds / 60 % 60,
            clean(&item["blocked_reason"]),
            clean(&item["decision_url"])
        ));
        let progress = &item["progress"];
        if progress.is_object() {
            lines.push(format!(
                "  단계 시작 {} | 마지막 움직임 {} | 진행 중 이유 {} | 다음 확인 {} (KST)",
                at(&progress["started_at"]),
                at(&progress["last_moved_at"]),
                brief(&progress["reason"]),
                at(&progress["next_check_at"])
            ));
        }
    }
    Ok(lines.join("\n") + "\n")
}

pub(crate) fn send(base: &str, args: ProjectArgs) -> Result<(u16, Value), String> {
    let read = LOCAL_POST_READ;
    let answer = match args.command {
        ProjectCommand::Status { project, .. } => {
            let path = format!("/api/projects/{}/status", encode_url_component(&project));
            get_local_with(base, &path, read, ("Accept", "application/json"))
        }
        ProjectCommand::Run(RunCommand::Show { id }) => {
            let path = format!("/api/project-runs/{id}");
            get_local_with(base, &path, read, ("Accept", "application/json"))
        }
        ProjectCommand::Run(RunCommand::Submit {
            id,
            agent,
            token,
            file,
        }) => {
            let path = format!("/api/project-runs/{id}/result");
            let mut body = json!({"token": token, "report": read_json(&file, "project run")?});
            let post = |body| post_local_with(base, &path, body, read, Some((AGENT, &agent)));
            if body["report"]["decision"].is_object() {
                let spec = &body["report"]["decision"];
                let fields = ["what", "state", "why_now", "recommend"]
                    .map(|name| spec[name].as_str().unwrap_or_default());
                body["report"]["decision"]["context"] = json!(fields.join("\n"));
            }
            if body["report"]["decision"].is_object() || body["report"]["forward"] == true {
                let root = crate::config::runtime_root().ok_or("decision: no runtime root")?;
                let scope = json!({"agent_id":agent,"ref":id,"record_only":true});
                let cap = super::decision::ask(&root, &scope, |cap| Ok(cap.to_owned()))?;
                body["owner"] = json!(crate::services::chat::decisions::requester::hash(&cap));
                let sent = post(&body);
                if let Ok((200..=299, reply)) = &sent
                    && reply["request_id"].is_string()
                {
                    super::decision::remember(&root, &scope, reply, Some(&cap))?;
                }
                sent
            } else {
                post(&body)
            }
        }
        ProjectCommand::Run(RunCommand::Acquire(seat)) => seat.checked()?.acquire(base),
        ProjectCommand::Run(RunCommand::Release(seat)) => {
            seat.checked()?.send(base, "release", read)
        }
        ProjectCommand::Artifact(ArtifactCommand::Put { agent, media, file }) => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let path = format!(
                "/api/project-artifacts?name={}",
                encode_url_component(&name)
            );
            let opened =
                File::open(&file).map_err(|error| format!("{}: {error}", file.display()))?;
            local_request(
                base,
                &path,
                Sent::File(opened, &media),
                read,
                Some((AGENT, &agent)),
            )
        }
        ProjectCommand::Item(ItemCommand::Redo {
            project,
            item,
            stage,
            key,
            reason,
            agent,
        }) => {
            let [project, item] = [&project, &item].map(|id| encode_url_component(id));
            let path = format!("/api/projects/{project}/items/{item}/actions");
            let body = json!({"action": "redo", "stage": stage, "key": key, "reason": reason});
            post_local_with(base, &path, &body, read, Some((AGENT, &agent)))
        }
        ProjectCommand::Item(ItemCommand::Wait {
            project,
            item,
            reason,
            text,
            condition,
            agent,
            ..
        }) => {
            let [project, item] = [&project, &item].map(|id| encode_url_component(id));
            let path = format!("/api/projects/{project}/items/{item}");
            let accept = ("Accept", "application/json");
            let found = get_local_with(base, &path, read, accept);
            let (status, shown) =
                found.map_err(|error| format!("no answer from {base}: {error:?}"))?;
            if status != 200 {
                return Ok((status, shown));
            }
            let waiting = reason
                .map(|reason| json!({"reason": reason, "text": text, "condition": condition}));
            let revision = &shown["item"]["revision"];
            let body = json!({"expected_item_revision": revision, "waiting": waiting});
            local_request(
                base,
                &format!("{path}/waiting"),
                Sent::Put(&body),
                read,
                Some((AGENT, &agent)),
            )
        }
        ProjectCommand::Ask {
            project,
            item,
            stage,
            key,
            agent,
            file,
        } => {
            let [project, item] = [&project, &item].map(|id| encode_url_component(id));
            let path = format!("/api/projects/{project}/items/{item}/ask");
            let asked = read_json(&file, "project ask")?;
            let (question, options) = (&asked["question"], &asked["options"]);
            let body =
                json!({"stage": stage, "key": key, "question": question, "options": options});
            post_local_with(base, &path, &body, read, Some((AGENT, &agent)))
        }
    };
    answer.map_err(|error| format!("no answer from {base}: {error:?}"))
}
