use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub(super) fn binary(config: &crate::config::DesktopHandoffConfig) -> Option<PathBuf> {
    config
        .cua_driver_bin
        .clone()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/bin/cua-driver")))
        .filter(|path| path.is_absolute())
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Window {
    pub pid: i32,
    pub window_id: u64,
}

#[derive(Debug)]
pub(super) enum DriverError {
    Unavailable,
    WindowClosed,
    DirectOnly,
    StaleFrame,
}

pub(super) struct Frame {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

const MAX_SNAPSHOT_EDGE: u32 = 1280;
const MAX_PNG_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;

impl Window {
    pub async fn inspect(self, bin: &Path) -> Result<(String, bool), DriverError> {
        #[derive(Deserialize)]
        struct WindowInfo {
            pid: i32,
            window_id: u64,
            app_name: String,
            title: Option<String>,
            bundle_id: Option<String>,
        }

        #[derive(Deserialize)]
        struct Windows {
            windows: Vec<WindowInfo>,
        }

        let value = call(bin, "list_windows", json!({"pid": self.pid}), None).await?;
        let listed: Windows =
            serde_json::from_value(value).map_err(|_| DriverError::Unavailable)?;
        let window = listed
            .windows
            .into_iter()
            .find(|window| window.pid == self.pid && window.window_id == self.window_id)
            .ok_or(DriverError::WindowClosed)?;
        let restricted = [
            "securityagent",
            "usernotificationcenter",
            "localauthentication uiagent",
            "localauthenticationuiagent",
            "loginwindow",
            "coreauthui",
        ];
        let direct_only = [Some(window.app_name.as_str()), window.bundle_id.as_deref()]
            .into_iter()
            .flatten()
            .map(str::to_ascii_lowercase)
            .any(|name| {
                restricted
                    .iter()
                    .any(|app| name == *app || name.ends_with(&format!(".{app}")))
            });
        Ok((
            window
                .title
                .filter(|title| !title.is_empty())
                .unwrap_or(window.app_name),
            direct_only,
        ))
    }

    pub async fn capture(self, bin: &Path, session: &str) -> Result<Frame, DriverError> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().map_err(|_| DriverError::Unavailable)?;
        let path = dir.path().join("window.png");
        self.run(
            bin,
            session,
            "get_window_state",
            json!({"include_accessibility_tree": false, "max_image_dimension": MAX_SNAPSHOT_EDGE}),
            Some(&path),
        )
        .await?;
        let mut png = Vec::new();
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| DriverError::Unavailable)?;
        file.take(MAX_PNG_BYTES + 1)
            .read_to_end(&mut png)
            .await
            .map_err(|_| DriverError::Unavailable)?;
        let (width, height) = png_size(&png).ok_or(DriverError::Unavailable)?;
        Ok(Frame { png, width, height })
    }

    pub async fn input(
        self,
        bin: &Path,
        session: &str,
        tool: &'static str,
        payload: Value,
    ) -> Result<(), DriverError> {
        self.run(bin, session, tool, payload, None)
            .await
            .map(|_| ())
    }

    async fn run(
        self,
        bin: &Path,
        session: &str,
        tool: &'static str,
        mut payload: Value,
        screenshot: Option<&Path>,
    ) -> Result<Value, DriverError> {
        payload["session"] = json!(session);
        payload["pid"] = json!(self.pid);
        payload["window_id"] = json!(self.window_id);
        call(bin, tool, payload, screenshot).await
    }
}

pub(super) async fn close(bin: &Path, session: &str) {
    if let Err(error) = call(bin, "end_session", json!({"session": session}), None).await {
        tracing::warn!(?error, "desktop handoff driver session cleanup failed");
    }
}

fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() as u64 > MAX_PNG_BYTES || !png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
    ((1..=MAX_SNAPSHOT_EDGE).contains(&width) && (1..=MAX_SNAPSHOT_EDGE).contains(&height))
        .then_some((width, height))
}

async fn call(
    bin: &Path,
    tool: &'static str,
    args: Value,
    screenshot: Option<&Path>,
) -> Result<Value, DriverError> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut command = Command::new(bin);
        command
            .args(["call", tool])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(path) = screenshot {
            command.arg("--screenshot-out-file").arg(path);
        }
        let mut child = command.spawn().map_err(|_| DriverError::Unavailable)?;
        let mut stdin = child.stdin.take().ok_or(DriverError::Unavailable)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or(DriverError::Unavailable)?
            .take(MAX_OUTPUT_BYTES + 1);
        let args = args.to_string();
        let mut bytes = Vec::new();
        tokio::try_join!(
            async {
                stdin.write_all(args.as_bytes()).await?;
                drop(stdin);
                Ok::<_, std::io::Error>(())
            },
            stdout.read_to_end(&mut bytes),
        )
        .map_err(|_| DriverError::Unavailable)?;
        if bytes.len() as u64 > MAX_OUTPUT_BYTES {
            return Err(DriverError::Unavailable);
        }
        let status = child.wait().await.map_err(|_| DriverError::Unavailable)?;
        let output: Value = serde_json::from_slice(&bytes).map_err(|_| DriverError::Unavailable)?;
        let result = output.get("structuredContent").unwrap_or(&output);
        if let Some(error) = refusal(result).or_else(|| refusal(&output)) {
            return Err(error);
        }
        if !status.success()
            || result["ok"] == false
            || output["isError"] == true
            || result["effect"] == "refused"
        {
            return Err(DriverError::Unavailable);
        }
        Ok(result.clone())
    })
    .await
    .unwrap_or(Err(DriverError::Unavailable))
}

fn refusal(value: &Value) -> Option<DriverError> {
    let code = value["code"]
        .as_str()
        .or_else(|| value["error"]["code"].as_str())?;
    match code {
        "window_id_not_found" | "window_target_not_found" | "window_owner_pid_mismatch" => {
            Some(DriverError::WindowClosed)
        }
        "secure_input"
        | "secure_text_field"
        | "synthetic_input_unsupported"
        | "input_not_supported"
        | "background_unavailable"
        | "direct_input_required" => Some(DriverError::DirectOnly),
        "px_frame_mismatch" | "stale_capture_id" | "screenshot_context_missing" => {
            Some(DriverError::StaleFrame)
        }
        _ => None,
    }
}
