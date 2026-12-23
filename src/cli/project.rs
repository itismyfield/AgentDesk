use std::fs::File;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

use super::client::transport::{LOCAL_POST_READ, get_local_with, post_local_with, put_local_file};
use super::utils::{encode_url_component, read_json, reply_error};

const AGENT: &str = "x-agent-id";

#[derive(Args)]
#[command(about = "Do the work a project stage assigned")]
pub(crate) struct ProjectArgs {
    #[command(subcommand)]
    command: ProjectCommand,
}

#[derive(Subcommand)]
enum ProjectCommand {
    #[command(about = "Read or submit one run", subcommand)]
    Run(RunCommand),
    #[command(about = "Store a file a run made", subcommand)]
    Artifact(ArtifactCommand),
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
        #[arg(help = "JSON path or - for stdin: {question, options: [{key, label}]}")]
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
    let (status, reply) = send(base, args)?;
    println!("{reply:#}");
    match status {
        200..300 => Ok(()),
        status => Err(reply_error(&reply, "project", status)),
    }
}

pub(crate) fn send(base: &str, args: ProjectArgs) -> Result<(u16, Value), String> {
    let read = LOCAL_POST_READ;
    let answer = match args.command {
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
            let body = json!({"token": token, "report": read_json(&file, "project run")?});
            post_local_with(base, &path, &body, read, Some((AGENT, &agent)))
        }
        ProjectCommand::Artifact(ArtifactCommand::Put { agent, media, file }) => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let path = format!(
                "/api/project-artifacts?name={}",
                encode_url_component(&name)
            );
            let opened =
                File::open(&file).map_err(|error| format!("{}: {error}", file.display()))?;
            put_local_file(base, &path, (opened, &media), read, (AGENT, &agent))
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
