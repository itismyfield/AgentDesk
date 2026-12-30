use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::timeout;

use super::{
    capture::CaptureBackend,
    error::HandoffError::{self, Remote, Unavailable},
};

pub(super) struct Desktop {
    pub driver_bin: Arc<PathBuf>,
    pub tailremote: PathBuf,
    pub creation_root: Option<PathBuf>,
    pub backend: Arc<dyn CaptureBackend>,
    pub cards: Arc<tokio::sync::Mutex<()>>,
}

const REPAINT_WINDOW: Duration = Duration::from_millis(150);

async fn tail(bin: &Path, args: &str) -> std::io::Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args.split_ascii_whitespace()).kill_on_drop(true);
    let output = timeout(Duration::from_secs(4), cmd.output()).await??;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .ok_or_else(|| std::io::ErrorKind::Other.into())
}

impl Desktop {
    async fn remote_url(&self) -> Result<Option<String>, HandoffError> {
        let status = tail(&self.tailremote, "status").await.ok();
        let ready = |s: &str| {
            s.lines()
                .any(|line| line.split_whitespace().eq(["Status:", "Ready"]))
        };
        if !status.as_deref().is_some_and(ready) {
            return match status {
                _ if self.backend.macos() => Ok(None),
                None => Err(Remote("TailRemote 설치와 실행 상태를 확인해 주세요.")),
                Some(_) => Err(Remote("TailRemote가 아직 Ready 상태가 아니에요.")),
            };
        }
        let invalid = Remote("TailRemote의 HTTPS 주소를 확인해 주세요.");
        let raw = tail(&self.tailremote, "url").await.map_err(|_| invalid)?;
        let url = reqwest::Url::parse(&raw).map_err(|_| invalid)?;
        let origin = url.origin().ascii_serialization();
        if url.scheme() != "https"
            || !url.host_str().is_some_and(|h| h.ends_with(".ts.net"))
            || origin != raw.trim_end_matches('/')
        {
            return Err(invalid);
        }
        Ok(Some(origin))
    }

    pub async fn display(&self, hash: &str, args: Value) -> Result<Option<String>, HandoffError> {
        let Some(url) = self.remote_url().await? else {
            return Ok(None);
        };
        let displays = self.backend.displays(&url).await.unwrap_or_default();
        let primary = displays.iter().find(|d| d["primary"] == true);
        let target = if self.backend.macos() {
            if !displays.is_empty() && virtual_id(&displays).is_none() && !self.receipt()?.exists()
            {
                return self.isolate(hash, &url, &args).await;
            }
            primary
        } else {
            let front = call(&self.driver_bin, "bring_to_front", args.clone()).await;
            if !front.is_ok_and(|v| v["activated"] == true && v["landed_on_target"] != false) {
                return Err(Remote("선택한 창을 맨 앞으로 가져오지 못했어요."));
            }
            let session = json!({"session":args["session"]});
            let target =
                |r: &&Value| r["pid"] == args["pid"] && r["window_id"] == args["window_id"];
            if displays.len() == 2
                && let Some(main) = primary
                && let Ok(list) = call(&self.driver_bin, "list_windows", session).await
                && let Some(rows) = list.get("windows").unwrap_or(&list).as_array()
                && let Some(row) = rows.iter().find(target)
                && outside(&row["bounds"], main) == Some(true)
            {
                displays.iter().find(|d| d["primary"] == false).or(primary)
            } else {
                primary
            }
        };
        Ok(Some(
            target.and_then(|d| display_url(&url, d)).unwrap_or(url),
        ))
    }
}

fn virtual_id(displays: &[Value]) -> Option<&Value> {
    displays.iter().find(|d| d["name"] == "TailRemote Display")
}

#[cfg(target_os = "macos")]
pub(crate) fn window_list(
    terminal: bool,
    titles: bool,
    display: Option<&str>,
    target: u64,
) -> Option<Value> {
    unsafe extern "C" {
        fn adk_window_list(
            terminal: bool,
            titles: bool,
            display: *const libc::c_char,
            target: u64,
        ) -> *mut libc::c_char;
    }
    let id = display.map(std::ffi::CString::new).transpose().ok()?;
    let ptr = id.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    let raw = unsafe { adk_window_list(terminal, titles, ptr, target) };
    if raw.is_null() {
        return None;
    }
    let result = serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(raw) }.to_bytes());
    unsafe { libc::free(raw.cast()) };
    result.ok()
}

fn layout(_display: Option<&str>, _target: u64) -> Result<Value, HandoffError> {
    #[cfg(target_os = "macos")]
    if let Some(rows) = window_list(false, false, _display, _target) {
        return Ok(rows);
    }
    Err(Unavailable)
}

impl Desktop {
    fn receipt(&self) -> Result<PathBuf, HandoffError> {
        let root = self.creation_root.as_ref().ok_or(Unavailable)?;
        Ok(root.join("handoff-display"))
    }

    fn record(&self) -> Option<Value> {
        serde_json::from_slice(&fs::read(self.receipt().ok()?).ok()?).ok()
    }

    pub fn owner(&self) -> Option<String> {
        let id = self.record()?["owner"].as_str()?.to_owned();
        (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
    }

    async fn isolate(
        &self,
        hash: &str,
        url: &str,
        args: &Value,
    ) -> Result<Option<String>, HandoffError> {
        let failed = Remote("가상 모니터에 선택한 창만 표시할 수 없어 요청을 취소했어요.");
        let target = args["window_id"]
            .as_u64()
            .filter(|w| *w > 0)
            .ok_or(failed)?;
        let key = target.to_string();
        let before = layout(None, target)?;
        if before[&key]["pid"] != args["pid"] {
            return Err(failed);
        }
        let path = self.receipt()?;
        let mut receipt = json!({"owner":hash,"frame":before[&key]});
        let dir = path.parent().ok_or(Unavailable)?;
        let file = tempfile::NamedTempFile::new_in(dir).map_err(|_| Unavailable)?;
        serde_json::to_writer(file.as_file(), &receipt).map_err(|_| Unavailable)?;
        file.persist_noclobber(&path).map_err(|_| Unavailable)?;
        let add = "display add --width 720 --height 960 --hidpi";
        if let Err(error) = tail(&self.tailremote, add).await {
            if error.kind() != std::io::ErrorKind::TimedOut {
                let _ = fs::remove_file(&path);
            }
            return Err(failed);
        }
        let displays = self.backend.displays(url).await.unwrap_or_default();
        let Some(id) = virtual_id(&displays).and_then(|d| d["id"].as_str()) else {
            self.restore(hash).await;
            return Ok(None);
        };
        uuid::Uuid::parse_str(id).map_err(|_| failed)?;
        receipt["id"] = json!(id);
        crate::services::disk_monitor::atomic_write(&path, &receipt.to_string())
            .map_err(|_| failed)?;
        let current = layout(Some(id), target)?;
        for (win, frame) in before.as_object().ok_or(failed)? {
            if win != &key && current[win]["pid"] == frame["pid"] && current[win] != *frame {
                let _ = call(&self.driver_bin, "set_window_frame", frame.clone()).await;
            }
        }
        let mut area = current["display"].clone();
        for attr in ["pid", "window_id", "session"] {
            area[attr] = args[attr].clone();
        }
        call(&self.driver_bin, "set_window_frame", area)
            .await
            .map_err(|_| failed)?;
        let checked = layout(Some(id), target)?;
        if checked["present"] != true
            || checked["other"] == true
            || checked[&key]["pid"] != args["pid"]
        {
            return Err(failed);
        }
        Ok(Some(format!("{url}/display/{id}")))
    }

    pub async fn restore(&self, hash: &str) {
        let Some(info) = self
            .record()
            .filter(|r| self.backend.macos() && r["owner"] == hash)
        else {
            return;
        };
        let Ok(path) = self.receipt() else { return };
        if let Some(id) = info["id"].as_str() {
            let Ok(Some(url)) = self.remote_url().await else {
                return;
            };
            let Ok(list) = self.backend.displays(&url).await else {
                return;
            };
            if virtual_id(&list).is_none_or(|d| d["id"] != id) {
                let _ = fs::remove_file(path);
                return;
            }
        }
        if tail(&self.tailremote, "display remove").await.is_err() {
            return;
        }
        let frame = &info["frame"];
        let key = frame["window_id"].to_string();
        if let Some(target) = frame["window_id"].as_u64()
            && let Ok(now) = layout(None, target)
            && now[&key]["pid"] == frame["pid"]
            && now[&key] != *frame
        {
            let _ = call(&self.driver_bin, "set_window_frame", frame.clone()).await;
        }
        let _ = fs::remove_file(path);
    }
}

fn outside(rect: &Value, display: &Value) -> Option<bool> {
    let (x, y) = (rect["x"].as_f64()?, rect["y"].as_f64()?);
    let (w, h) = (rect["width"].as_f64()?, rect["height"].as_f64()?);
    let width = display["pixelWidth"].as_f64()?;
    let height = display["pixelHeight"].as_f64()?;
    let valid = w > 0. && h > 0. && width > 0. && height > 0.;
    valid.then_some(x + w <= 0. || y + h <= 0. || x >= width || y >= height)
}

fn display_url(url: &str, display: &Value) -> Option<String> {
    let id = display["id"].as_str()?;
    let valid = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid.then(|| format!("{url}/display/{id}"))
}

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
