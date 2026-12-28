use clap::Parser;
use serde_json::{Value, json};

use super::{PASSED, Turn, World, reasons};
use crate::cli::args::Commands;
use crate::cli::project::send;

#[derive(Parser)]
struct Typed {
    #[command(subcommand)]
    command: Commands,
}

impl World {
    pub(crate) async fn cli(&self, line: &str) -> (u16, Value) {
        let typed = Typed::try_parse_from(line.split_whitespace()).unwrap();
        let Commands::Project(args) = typed.command else {
            panic!("{line}")
        };
        let base = format!("http://127.0.0.1:{}", self.port);
        let sent = tokio::task::spawn_blocking(move || send(&base, args));
        sent.await.unwrap().unwrap()
    }

    pub(crate) async fn work(&self, turn: &Turn) -> Value {
        let (_, mut shown) = self.cli(turn.told("run show")).await;
        shown["work"].take()
    }

    pub(crate) async fn submit(&self, turn: &Turn, report: &Value) -> (u16, Value) {
        let report = self.file("report.json", &report.to_string());
        let line = turn.told("run submit").replace("<JSON 파일>", &report);
        self.cli(&line).await
    }

    pub(crate) async fn report(&self, turn: &Turn, report: Value) {
        let (status, reply) = self.submit(turn, &report).await;
        assert_eq!((status, &reply["accepted"]), (200, &json!(true)), "{reply}");
    }

    pub(crate) async fn report_as(&self, model: &str, turn: &Turn, report: Value) {
        let run = turn.origin.trim_start_matches("project-run:");
        let begun = |run: &Value| run["evidence"]["turn_id"] == *turn.origin;
        let path = format!("/project-runs/{run}");
        self.until(&path, "run", begun).await;
        self.record_model(turn, model).await;
        self.report(turn, report).await;
    }

    pub(crate) async fn write(&self, turn: &Turn) -> Value {
        let work = self.work(turn).await;
        let text = [vec!["초안"], reasons(&work)].concat().join(" ");
        let report = json!({"status": "ok", "outputs": {"doc": {"text": text}}});
        self.report(turn, report).await;
        work
    }

    pub(crate) async fn pass(&mut self, project: &str, id: &str) {
        self.add(project, id, "초안").await;
        let turn = self.turn().await;
        assert!(turn.prompt.contains(id), "{}", turn.prompt);
        self.write(&turn).await;
        assert_eq!(self.steps(project, id).await, PASSED);
        assert!(self.quiet());
    }
}
