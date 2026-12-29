use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::services::agy_acp::session_files::log_path;
use crate::services::session_host::model::{
    HostMutation, HostStatusObservation, InterruptOutcome, Osc7501State,
};

pub trait ScreenHost: Send + Sync {
    fn status(&self) -> HostStatusObservation;
    fn submit(&self, text: &str) -> HostMutation;
    fn start(&self, text: &str, _: u64) -> bool {
        !matches!(self.submit(text), HostMutation::Refused(_))
    }
    fn merge(&self);
    fn interrupt(&self) -> InterruptOutcome;
    fn close(&self) -> Result<(), String>;
}

#[derive(Clone)]
pub struct Screen(pub Arc<dyn ScreenHost>);

impl Screen {
    pub fn is_interruption(text: &str) -> bool {
        matches!(text, ENDED | STALLED | CUT)
    }

    pub fn is_notice(text: &str) -> bool {
        matches!(text, UNREAD | "화면 agy의 상태를 읽지 못하고 있어요.")
            || crate::services::session_host::model::is_agy_question(text)
    }

    pub(crate) fn steer(&self, text: &str, tool: Option<&(PathBuf, u64)>) -> bool {
        let working = || matches!(self.0.status(), HostStatusObservation::Reported(now) if now.state == Osc7501State::Working);
        if is_command(text) || text.trim().is_empty() || !working() {
            return false;
        }
        match self.0.submit(text) {
            HostMutation::Refused(_) => false,
            HostMutation::Indeterminate(_) => true,
            HostMutation::Confirmed => {
                if let Some((path, end)) = tool
                    && working()
                    && path.metadata().is_ok_and(|file| file.len() == *end)
                {
                    self.0.merge();
                }
                true
            }
        }
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        act: impl FnOnce(&dyn ScreenHost) -> T + Send + 'static,
    ) -> Result<T, String> {
        let host = self.0.clone();
        tokio::task::spawn_blocking(move || act(&*host))
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn status(&self) -> Result<HostStatusObservation, String> {
        self.run(|host| host.status()).await
    }

    pub async fn at_rest(&self) -> bool {
        match self.status().await {
            Ok(HostStatusObservation::Reported(now)) => now.rests(),
            Ok(HostStatusObservation::Exited) => true,
            _ => false,
        }
    }

    pub(super) async fn close(&self) -> Result<bool, String> {
        let closed = self.run(|host| host.close()).await?;
        if let Err(why) = &closed {
            tracing::warn!(%why, "agy screen did not close");
        }
        Ok(closed.is_ok())
    }
}

pub(super) const ENDED: &str =
    "작업 창이 닫혀 답을 끝까지 받지 못했어요. 같은 대화를 이어가려면 다시 보내 주세요.";
pub(super) const UNREAD: &str = "작업 창의 상태를 읽지 못했어요. 창이 열려 있는지 확인해 주세요.";
pub(super) const STALLED: &str = "답이 끝나기 전에 멈췄어요. 작업 창을 확인해 주세요.";
pub(super) const CUT: &str =
    "작업 창에 새 글이 들어와 답을 멈췄어요. 남은 답은 작업 창에서 확인해 주세요.";

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Step {
    #[serde(skip)]
    pub(super) end: u64,
    pub(super) step_index: u64,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) source: String,
    pub(super) status: String,
    pub(super) content: String,
    pub(super) tool_calls: Vec<serde_json::Value>,
    pub(super) thinking: Option<String>,
    pub(super) created_at: serde_json::Value,
    pub(super) exit_code: Option<i64>,
    pub(super) model: Option<String>,
}

impl Step {
    pub(super) fn cancelled(&self) -> bool {
        let status = self.status.as_str();
        matches!(status, "CANCELED" | "CANCELLED" | "ABORTED" | "INTERRUPTED")
    }

    pub(super) fn running_task_id(&self) -> Option<&str> {
        let timed = self.content.strip_prefix("Created At: ")?;
        let (_, body) = timed.split_once('\n')?;
        let task = body.strip_prefix("Tool is running as a background task with task id: ")?;
        task.lines().next()?.split_whitespace().next()
    }

    pub(super) fn command_exit(&self) -> Option<(&str, i64)> {
        if self.source != "SYSTEM" || self.status != "DONE" {
            return None;
        }
        let (_, body) = self.content.split_once("<SYSTEM_MESSAGE>\n")?;
        let message = body.strip_prefix("[Message] ")?;
        let (header, text) = message.split_once(" content=Task id \"")?;
        let sender = header
            .split_ascii_whitespace()
            .find_map(|s| s.strip_prefix("sender="))?;
        let result = text.strip_prefix(sender)?.strip_prefix("\" ")?;
        let (notice, _) = result.split_once("\n</SYSTEM_MESSAGE>")?;
        let (_, code) = notice.split_once("Command exited with code ")?;
        let code = code.lines().next()?.strip_suffix('.')?.parse().ok()?;
        Some((sender, code))
    }

    pub(super) fn timestamp(&self) -> Option<i64> {
        self.created_at.as_i64().or_else(|| {
            let date = chrono::DateTime::parse_from_rfc3339(self.created_at.as_str()?).ok()?;
            Some(date.timestamp())
        })
    }
}

#[derive(Clone)]
pub(super) struct Log {
    pub(super) path: PathBuf,
    pub(super) read: u64,
    pub(super) partial: bool,
}

impl Log {
    pub(super) fn of(folder: &Path, conversation: &str) -> Option<Self> {
        let path = log_path(folder, conversation, "transcript_full.jsonl")?;
        Some(Self::at(path, 0))
    }
    pub(super) fn at(path: PathBuf, read: u64) -> Self {
        Self {
            path,
            read,
            partial: false,
        }
    }

    pub(super) fn position(&self) -> (PathBuf, u64) {
        (self.path.clone(), self.read)
    }

    pub(super) fn take(&mut self, end: u64) -> io::Result<Vec<Step>> {
        let mut file = match std::fs::File::open(&self.path) {
            Err(error) if self.read == 0 && error.kind() == io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            file => file?,
        };
        if file.metadata()?.len() < self.read {
            return Err(io::Error::other("agy transcript truncated"));
        }
        file.seek(SeekFrom::Start(self.read))?;
        let mut text = Vec::new();
        file.take(end.saturating_sub(self.read))
            .read_to_end(&mut text)?;
        let whole = text.iter().rposition(|byte| *byte == b'\n');
        let whole = whole.map_or(0, |at| at + 1);
        self.partial = whole < text.len();
        let mut steps = Vec::new();
        for line in text[..whole].split_inclusive(|byte| *byte == b'\n') {
            self.read += line.len() as u64;
            if line.len() > 1 {
                let mut step: Step = serde_json::from_slice(line)?;
                step.end = self.read;
                steps.push(step);
            }
        }
        Ok(steps)
    }
}

pub(super) async fn read(mut log: Log) -> Result<(Log, Vec<Step>), String> {
    let read = tokio::task::spawn_blocking(move || log.take(u64::MAX).map(|steps| (log, steps)));
    read.await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

pub(super) fn squash(text: &str) -> String {
    text.split_whitespace().collect()
}

pub(super) fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    word.starts_with('!')
        || word
            .strip_prefix('/')
            .is_some_and(|name| !name.contains('/'))
}
