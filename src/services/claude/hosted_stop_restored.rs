use std::time::Duration;

use crate::services::claude::hosted_unanswered_stop;
use crate::services::claude_tui::composer_lock::with_composer_mutation_lock;
use crate::services::claude_tui::host_input::{HostedPane, InputRun};

const PUT_BACK: Duration = Duration::from_millis(500);

fn put_back(transcript: &str, submitted_at: chrono::DateTime<chrono::Utc>) -> bool {
    let read = || {
        let mut file = std::fs::File::open(transcript).ok()?;
        let len = file.metadata().ok()?.len();
        hosted_unanswered_stop::read(&mut file, submitted_at, len)?.prompt
    };
    read().is_some()
}

pub(crate) fn clear_put_back(
    target: &dyn HostedPane,
    logical: &str,
    transcript: &str,
    submitted_at: chrono::DateTime<chrono::Utc>,
) -> Option<InputRun> {
    with_composer_mutation_lock(logical, || {
        put_back(transcript, submitted_at).then(|| target.empty_composer())
    })
}

pub async fn with_restored_composer<T: Send + 'static>(
    logical: String,
    action: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String> {
    tokio::time::sleep(PUT_BACK).await;
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        with_composer_mutation_lock(&logical, || runtime.block_on(action))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub fn spawn(
    target: Box<dyn HostedPane>,
    logical: String,
    transcript: String,
    submitted_at: chrono::DateTime<chrono::Utc>,
) {
    let cleanup = move || {
        std::thread::sleep(PUT_BACK);
        let run = clear_put_back(&*target, &logical, &transcript, submitted_at);
        tracing::info!(
            event = "hosted_stop_restored_input",
            logical = %logical,
            ?run,
            "hosted composer emptied after an unanswered stop"
        );
    };
    let spawned = std::thread::Builder::new()
        .name("hosted-stop-restored".into())
        .spawn(cleanup);
    if let Err(error) = spawned {
        tracing::warn!(%error, "hosted stop restored input cleanup not started");
    }
}
