use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::watch;

use super::error::HandoffError;

const REPAINT_WINDOW: Duration = Duration::from_millis(150);
pub(super) const INSPECTION_DEPTH: u64 = 100;

pub(super) async fn call(bin: &Path, tool: &str, args: Value) -> Result<Value, HandoffError> {
    fn unavailable<E>(_: E) -> HandoffError {
        HandoffError::Unavailable
    }
    let limit = Duration::from_millis(3000 + args["duration_ms"].as_u64().unwrap_or(0));
    let run = async {
        let mut command = Command::new(bin);
        command
            .args(["call", tool])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let dir;
        if tool == "get_window_state" && args["include_screenshot"] != false {
            dir = tempfile::tempdir().map_err(unavailable)?;
            command
                .arg("--screenshot-out-file")
                .arg(dir.path().join("window.png"));
        }
        let mut child = command.spawn().map_err(unavailable)?;
        let mut stdin = child.stdin.take().ok_or(HandoffError::Unavailable)?;
        stdin
            .write_all(args.to_string().as_bytes())
            .await
            .map_err(unavailable)?;
        drop(stdin);
        let finished = child.wait_with_output().await.map_err(unavailable)?;
        let mut output: Value = serde_json::from_slice(&finished.stdout).map_err(unavailable)?;
        let result = output
            .get_mut("structuredContent")
            .map(Value::take)
            .unwrap_or_else(|| output.take());
        let replies = [&result, &output];
        let code = replies
            .iter()
            .find_map(|value| value["code"].as_str().or(value["error"]["code"].as_str()));
        match code {
            Some(
                "window_id_not_found" | "window_target_not_found" | "window_owner_pid_mismatch",
            ) => Err(HandoffError::WindowClosed),
            Some(
                "secure_input"
                | "secure_text_field"
                | "synthetic_input_unsupported"
                | "input_not_supported"
                | "direct_input_required",
            ) => Err(HandoffError::DirectOnly),
            Some("background_unavailable" | "no_effect") => Err(HandoffError::NoEffect),
            Some(
                "foreground_unavailable"
                | "select_menu_would_raise_window"
                | "target_focus_unconfirmed"
                | "window_not_key",
            ) => Err(HandoffError::InputRefused),
            Some("no_focused_text_input") => Err(HandoffError::NoFocusedTextInput),
            _ if result["effect"] == "no_effect" => Err(HandoffError::NoEffect),
            _ if !finished.status.success()
                || result["effect"] == "refused"
                || (tool == "get_window_state" && code.is_some())
                || replies
                    .iter()
                    .any(|v| v["ok"] == false || v["isError"] == true || !v["error"].is_null()) =>
            {
                Err(HandoffError::Unavailable)
            }
            _ => Ok(result),
        }
    };
    tokio::time::timeout(limit, run)
        .await
        .unwrap_or(Err(HandoffError::Unavailable))
}

pub(super) type Inspection = Result<usize, &'static str>;

pub(super) async fn inspect(bin: &Path, args: &Value, browser: bool) -> Inspection {
    let state = call(bin, "get_window_state", args.clone())
        .await
        .map_err(|_| "driver")?;
    let elements = state["elements"].as_array().ok_or("invalid")?;
    let observations = match state.get("observations") {
        None => &[][..],
        Some(rows) => rows.as_array().ok_or("invalid")?.as_slice(),
    };
    if elements.is_empty()
        || state["truncated"] != false
        || state["observations_truncated"] == true
        || !state["degraded_reason"].is_null()
        || ["pid", "window_id"]
            .iter()
            .any(|&k| state.get(k).is_some_and(|v| v != &args[k]))
    {
        return Err("incomplete");
    }
    let mut has_content = !browser;
    let mut count = elements.len();
    for (position, row) in elements.iter().chain(observations).enumerate() {
        let role = row["role"].as_str().ok_or("invalid")?;
        let sub = &row["subrole"];
        if role.is_empty() || !(sub.is_null() || sub.is_string()) {
            return Err("invalid");
        }
        if role == "AXSecureTextField" || sub == "AXSecureTextField" {
            return Err("password");
        }
        let depth = row["depth"].as_u64().ok_or("depth")?;
        if depth >= INSPECTION_DEPTH {
            return Err("depth");
        }
        if depth == 1 && position < elements.len() {
            let window_button = role == "AXButton"
                && (sub == "AXCloseButton"
                    || sub == "AXMinimizeButton"
                    || sub == "AXFullScreenButton");
            if role == "AXMenuButton" || window_button {
                count -= 1;
            }
        }
        if role == "AXWebArea" {
            let index = row["element_index"].as_u64().ok_or("invalid")?;
            let child = |e: &Value| e["parent_index"] == index && e["element_index"] != index;
            if !elements.iter().any(child) {
                return Err("empty");
            }
            has_content = true;
        }
    }
    has_content.then_some(count).ok_or("browser")
}

pub(super) async fn input<T>(
    bin: &Path,
    tool: &str,
    mut args: Value,
    mut frames: watch::Receiver<T>,
) -> Result<(), HandoffError> {
    if matches!(tool, "click" | "drag") {
        args["delivery_mode"] = json!("background");
        match call(bin, tool, args.clone()).await {
            Err(HandoffError::NoEffect) => {}
            Ok(result)
                if tool == "drag"
                    && result["effect"] == "unverifiable"
                    && tokio::time::timeout(REPAINT_WINDOW, frames.changed())
                        .await
                        .is_err() => {}
            result => return result.map(drop),
        }
        args["delivery_mode"] = json!("foreground");
    }
    call(bin, tool, args).await.map(drop)
}

pub(super) async fn close(bin: &Path, driver: &str) {
    let _ = call(bin, "end_session", json!({"session": driver})).await;
}
