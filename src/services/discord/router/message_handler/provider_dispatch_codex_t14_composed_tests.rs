//! One live fake Codex execution: executor, native direct input, real idle relay, executor.
//! This protocol fixture does not drive Discord FullEvent ingress or a real provider client.
use super::*;
use crate::services::discord::tui_prompt_relay::{self, relay_e2e::discord_mock};
use crate::services::discord::{self, inflight};
use crate::services::tui_prompt_dedupe::{self as dedupe, hosted_source};
use poise::serenity_prelude::{ChannelId, HttpBuilder};

// A new process owns the one global idle relay; this is test isolation, not a feature switch.
fn isolated() -> bool {
    const CHILD: &str = "ADK_CODEX_T14_COMPOSED_CHILD";
    let exact = format!(
        "{}::codex_direct_idle_relay_and_followup_keep_the_same_bound_execution_pg",
        module_path!().split_once("::").unwrap().1
    );
    if let Some(name) = std::env::var_os(CHILD) {
        assert_eq!(name, exact.as_str());
        return true;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &exact, "--nocapture", "--test-threads=1"])
        .env(CHILD, &exact);
    let binary = command
        .get_program()
        .to_str()
        .expect("lib-test binary UTF-8")
        .to_owned();
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().expect("lib-test argument UTF-8").to_owned())
        .collect();
    let output = command.output().unwrap();
    // One physical JSON line retains every byte without emitting a second lib-test summary.
    eprintln!(
        "T14_CHILD_RAW {}",
        json!({"exact":exact,"binary":binary,"args":args,
        "status":output.status.to_string(),"success":output.status.success(),
        "stdout_bytes":output.stdout,"stderr_bytes":output.stderr})
    );
    let stdout = std::str::from_utf8(&output.stdout).expect("child stdout UTF-8");
    let stderr = std::str::from_utf8(&output.stderr).expect("child stderr UTF-8");
    let summaries: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("test result:"))
        .collect();
    // Keep the outer exact runner's soft-skip contract over the raw child lines, too.
    let skip = regex::Regex::new(r"(?i)(?:\bsoft[-_ ]?skip\b|\bPG_NOT_RUN\b|\bPG_THROWAWAY_UNAVAILABLE\b|\bNOT_RUN\b|\bskipping\b.*(?:\btest\b|postgres unavailable|database unavailable)|postgres.*not configured)").unwrap();
    let skipped = stdout.lines().chain(stderr.lines()).any(|line| {
        skip.is_match(line)
            && !line.contains("skipping postgres test database cleanup without an ownership token")
    });
    assert!(
        output.status.success()
            && summaries.len() == 1
            && summaries[0]
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")
            && !skipped,
        "{exact}: {}; inspect T14_CHILD_RAW",
        output.status
    );
    eprintln!("isolated child verified: {exact}; selected=1");
    false
}

struct AbortServer(tokio::task::AbortHandle);
impl Drop for AbortServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[path = "provider_dispatch_codex_t14_actual_tests.rs"]
mod real_tests;
