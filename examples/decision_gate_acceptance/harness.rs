#[path = "sources.rs"]
pub mod sources;
pub use sources::services;
pub(crate) use sources::utils;
#[path = "capture.rs"]
mod capture;
#[path = "transport.rs"]
pub(crate) mod transport;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const MODEL: &str = "gemini-decision-1";
const SENTINEL: &str = "acceptance-loopback-only-secret-sentinel";
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn main() {
    // Parse and handle the absent key before creating threads, files, or clients.
    let result = options().and_then(|(out, self_test)| {
        let key = if self_test {
            SENTINEL.to_string()
        } else {
            match std::env::var("GEMINI_API_KEY") {
                Ok(key) if !key.trim().is_empty() => key.trim().to_owned(),
                _ => {
                    println!("SKIPPED_NO_KEY");
                    return Ok(());
                }
            }
        };
        let out = out.ok_or("missing_--out_DIR")?;
        utils::redact::register_known_secret(&key);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "runtime_unavailable")?
            .block_on(run(&out, key, self_test))
    });
    if let Err(reason) = result {
        eprintln!("HARNESS_FAILED reason={reason}");
        std::process::exit(1);
    }
}

fn options() -> Result<(Option<PathBuf>, bool)> {
    let mut args = std::env::args_os().skip(1);
    let mut out = None;
    let mut self_test = false;
    while let Some(arg) = args.next() {
        if arg == "--out" && out.is_none() {
            out = Some(PathBuf::from(args.next().ok_or("missing_out_directory")?));
        } else if arg == "--self-test" && !self_test {
            self_test = true;
        } else {
            return Err("usage_--out_DIR_[--self-test]");
        }
    }
    Ok((out, self_test))
}

async fn run(out: &Path, key: String, self_test: bool) -> Result<()> {
    if out.exists()
        && std::fs::read_dir(out)
            .map_err(|_| "out_directory_failed")?
            .next()
            .is_some()
    {
        return Err("output_directory_not_empty");
    }
    std::fs::create_dir_all(out).map_err(|_| "out_directory_failed")?;
    let (relay, task) = transport::start(key, self_test).await?;
    let result = capture::capture(out, &relay, self_test).await;
    task.abort();
    let _ = task.await;
    result?;
    let requests = relay.request_count();
    if requests != 1 {
        return Err("unexpected_capture_request_count");
    }
    if self_test {
        println!("LOOPBACK_E2E_OK requests={requests}");
    } else {
        println!("CAPTURE_MEASURED raw_requests={requests}");
    }
    Ok(())
}

fn write_json(out: &Path, name: &str, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(|_| "json_serialization_failed")?;
    write_safe(out, name, &text)
}

fn write_safe(out: &Path, name: &str, text: &str) -> Result<()> {
    check_safe(text)?;
    std::fs::write(out.join(name), text).map_err(|_| "output_write_failed")
}

fn check_safe(text: &str) -> Result<()> {
    if utils::redact::contains_registered_secret(text)
        || utils::redact::contains_sensitive_header_prefix(text)
        || text.to_ascii_lowercase().contains("x-goog-api-key")
    {
        return Err("unsafe_output_rejected");
    }
    Ok(())
}
