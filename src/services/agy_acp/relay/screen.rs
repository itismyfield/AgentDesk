use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::services::agy_acp::session_files::log_path;
use crate::services::session_host::model::{BlockedKind, HostStatusObservation};

pub trait ScreenHost: Send + Sync {
    fn status(&self) -> HostStatusObservation;
    fn submit(&self, text: &str, epoch: u64) -> bool;
    fn stop(&self, end: bool) -> Result<(), String>;
}

pub struct Screen(pub Arc<dyn ScreenHost>);

impl Screen {
    pub(super) async fn run<T: Send + 'static>(
        &self,
        act: impl FnOnce(&dyn ScreenHost) -> T + Send + 'static,
    ) -> Result<T, String> {
        let host = self.0.clone();
        tokio::task::spawn_blocking(move || act(&*host))
            .await
            .map_err(|error| error.to_string())
    }

    pub(super) async fn status(&self) -> Result<HostStatusObservation, String> {
        self.run(|host| host.status()).await
    }

    pub(super) async fn stop(&self, end: bool) -> Result<bool, String> {
        let stopped = self.run(move |host| host.stop(end)).await?;
        if let Err(why) = &stopped {
            tracing::warn!(end, %why, "agy screen did not stop");
        }
        Ok(stopped.is_ok())
    }
}

pub(super) const ENDED: &str =
    "화면 agy가 끝나서 답을 끝까지 받지 못했어요. 다시 보내면 같은 대화를 다시 열어요.";
pub(super) const UNREAD: &str = "화면 agy의 상태를 읽지 못하고 있어요.";
pub(super) const STALLED: &str =
    "화면 agy가 답을 마치지 않고 멈췄어요. 터미널 화면을 확인해 주세요.";

pub(super) fn question(kind: Option<BlockedKind>) -> String {
    let asked = match kind {
        Some(BlockedKind::Auth) => "로그인을",
        Some(BlockedKind::Permission) => "폴더 신뢰나 권한을",
        Some(BlockedKind::Question) | None => "확인을",
    };
    format!("화면 agy가 {asked} 묻고 있어요. 대신 누르지 않았으니 터미널에서 직접 답해 주세요.")
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Step {
    pub(super) step_index: u64,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) status: String,
    pub(super) content: String,
    pub(super) tool_calls: Vec<serde::de::IgnoredAny>,
    pub(super) model: Option<String>,
}

pub(super) struct Log {
    path: PathBuf,
    read: u64,
}

impl Log {
    pub(super) fn of(folder: &Path, conversation: &str) -> Option<Self> {
        let path = log_path(folder, conversation, "transcript_full.jsonl")?;
        Some(Self { path, read: 0 })
    }

    fn take(&mut self) -> io::Result<Vec<Step>> {
        let mut file = match std::fs::File::open(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            file => file?,
        };
        file.seek(SeekFrom::Start(self.read))?;
        let mut text = Vec::new();
        file.read_to_end(&mut text)?;
        let whole = text.iter().rposition(|byte| *byte == b'\n');
        let whole = whole.map_or(0, |at| at + 1);
        self.read += whole as u64;
        let lines = text[..whole].split(|byte| *byte == b'\n');
        let steps = lines.filter(|line| !line.is_empty());
        Ok(steps
            .map(serde_json::from_slice)
            .collect::<Result<_, _>>()?)
    }
}

pub(super) async fn read(mut log: Log) -> Result<(Log, Vec<Step>), String> {
    let read = tokio::task::spawn_blocking(move || log.take().map(|steps| (log, steps)));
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
