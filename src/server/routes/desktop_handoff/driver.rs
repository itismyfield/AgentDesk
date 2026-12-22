use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::error::HandoffError;

pub(super) async fn call(bin: &Path, tool: &str, args: Value) -> Result<(), HandoffError> {
    fn unavailable<E>(_: E) -> HandoffError {
        HandoffError::Unavailable
    }
    let run = async {
        let mut command = Command::new(bin);
        command
            .args(["call", tool])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let dir;
        if tool == "get_window_state" {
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
        let output: Value = serde_json::from_slice(&finished.stdout).map_err(unavailable)?;
        let result = output.get("structuredContent").unwrap_or(&output);
        let code = [result, &output]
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
            Some("background_unavailable" | "no_effect") => {
                Err(HandoffError::BackgroundUnavailable)
            }
            Some(
                "foreground_unavailable"
                | "select_menu_would_raise_window"
                | "target_focus_unconfirmed"
                | "window_not_key",
            ) => Err(HandoffError::InputRefused),
            Some("no_focused_text_input") => Err(HandoffError::NoFocusedTextInput),
            _ if result["effect"] == "no_effect" => Err(HandoffError::BackgroundUnavailable),
            _ if !finished.status.success()
                || result["ok"] == false
                || output["isError"] == true
                || result["effect"] == "refused" =>
            {
                Err(HandoffError::Unavailable)
            }
            _ => Ok(()),
        }
    };
    tokio::time::timeout(Duration::from_secs(3), run)
        .await
        .unwrap_or(Err(HandoffError::Unavailable))
}

pub(super) async fn input(bin: &Path, tool: &str, mut args: Value) -> Result<(), HandoffError> {
    if matches!(tool, "click" | "drag") {
        args["delivery_mode"] = json!("background");
        match call(bin, tool, args.clone()).await {
            Err(HandoffError::BackgroundUnavailable) => args["delivery_mode"] = json!("foreground"),
            result => return result,
        }
    }
    call(bin, tool, args).await
}

pub(super) async fn close(bin: &Path, driver: &str) {
    let _ = call(bin, "end_session", json!({"session": driver})).await;
}
