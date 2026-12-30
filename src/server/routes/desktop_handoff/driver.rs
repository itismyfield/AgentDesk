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

use super::capture::CaptureBackend;
use super::error::HandoffError::{self, Remote, Unavailable};
use super::error::remote_error;

pub(super) struct Desktop {
    pub driver_bin: Arc<PathBuf>,
    pub tailremote: PathBuf,
    pub creation_root: Option<PathBuf>,
    pub backend: Arc<dyn CaptureBackend>,
    pub cards: tokio::sync::Mutex<()>,
}

pub const CARDS: &str = "runtime/handoff-cards";
const DISPLAY: &str = "handoff-display";
const REPAINT_WINDOW: Duration = Duration::from_millis(150);

pub(super) struct DisplayLink {
    pub url: String,
    pub display_id: Option<String>,
}

impl DisplayLink {
    fn new(url: String, id: Option<&str>) -> Self {
        let display_id = id.filter(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        Self {
            url: display_id
                .map(|id| format!("{url}/display/{id}"))
                .unwrap_or(url),
            display_id: display_id.map(str::to_owned),
        }
    }
}

async fn tail(bin: &Path, args: &str) -> std::io::Result<()> {
    let mut cmd = Command::new(bin);
    cmd.args(args.split_ascii_whitespace()).kill_on_drop(true);
    let output = timeout(Duration::from_secs(4), cmd.output()).await??;
    output
        .status
        .success()
        .then_some(())
        .ok_or_else(|| std::io::ErrorKind::Other.into())
}

impl Desktop {
    async fn remote(&self) -> Result<(String, Vec<Value>), HandoffError> {
        let name = self
            .backend
            .tailnet_name()
            .await
            .ok_or(Remote("TailRemote 설치와 실행 상태를 확인해 주세요."))?;
        if !name.ends_with(".ts.net")
            || name.split('.').any(|label| {
                label.is_empty()
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(Remote("TailRemote의 HTTPS 주소를 확인해 주세요."));
        }
        let url = format!("https://{name}:7443");
        let displays = self.backend.displays(&url).await?;
        Ok((url, displays))
    }

    pub async fn display(
        &self,
        hash: &str,
        args: Value,
    ) -> axum::response::Result<Option<DisplayLink>> {
        let mac = self.backend.macos();
        let (url, displays) = match self.remote().await {
            Err(_) if mac => return Ok(None),
            result => result?,
        };
        if mac && !self.backend.mirrored() {
            if displays.is_empty() || self.path(DISPLAY)?.exists() {
                return Ok(None);
            }
            if virtual_id(&displays).is_none() {
                return self.isolate(hash, &url, &args).await.map_err(Into::into);
            }
        } else {
            let front = call(&self.driver_bin, "bring_to_front", args.clone()).await;
            if !front.is_ok_and(|v| v["activated"] == true && v["landed_on_target"] != false) {
                let mut message = "선택한 창을 맨 앞으로 가져오지 못했어요.".to_owned();
                if let Some(top) = self.window(&args, true).await
                    && let Some(id) = top["window_id"].as_u64()
                    && top["window_id"] != args["window_id"]
                {
                    let title = top["title"].as_str().unwrap_or_default();
                    message.push_str(&format!(" 같은 앱의 앞 창은 {id}번 {title:?}입니다."));
                }
                return Err(remote_error(&message).into());
            }
        }
        let primary = displays.iter().find(|d| d["primary"] == true);
        let target = if !mac
            && displays.len() == 2
            && let Some(main) = primary
            && let Some(row) = self.window(&args, false).await
            && outside(&row["bounds"], main) == Some(true)
        {
            displays.iter().find(|d| d["primary"] == false).or(primary)
        } else {
            primary
        };
        Ok(Some(DisplayLink::new(
            url,
            target.and_then(|d| d["id"].as_str()),
        )))
    }

    async fn window(&self, args: &Value, front: bool) -> Option<Value> {
        let filter = json!({"session":args["session"],"pid":args["pid"]});
        let list = call(&self.driver_bin, "list_windows", filter).await.ok()?;
        let rows = list.get("windows").unwrap_or(&list).as_array()?;
        let mut app = rows.iter().filter(|w| w["pid"] == args["pid"]);
        if !front {
            return app.find(|w| w["window_id"] == args["window_id"]).cloned();
        }
        app.filter(|w| w["is_on_screen"] == true && w["kind"].is_null())
            .filter(|w| matches!(w["layer"].as_i64(), None | Some(0 | 8)))
            .filter_map(|w| Some((w["z_index"].as_i64()?, w)))
            .max_by_key(|(z, _)| *z)
            .map(|(_, w)| w.clone())
    }

    pub async fn verify_view(&self, mut args: Value, text: &str) -> axum::response::Result<()> {
        args["include_accessibility_tree"] = json!(true);
        args["include_screenshot"] = json!(false);
        args["tree_format"] = json!("elements");
        args["query"] = json!(text);
        let state = match call(&self.driver_bin, "get_window_state", args.clone()).await {
            Ok(v) if v["pid"] == args["pid"] && v["window_id"] == args["window_id"] => v,
            Err(HandoffError::WindowClosed) => return Err(HandoffError::WindowClosed.into()),
            _ => Value::Null,
        };
        let rows = ["elements", "observations"].map(|key| state[key].as_array());
        let pending = &state["web_content_pending"];
        let ready =
            matches!(pending, Value::Null | Value::Bool(false)) && rows.iter().any(Option::is_some);
        let found = rows.into_iter().flatten().flatten().any(|row| {
            let role = row["role"].as_str();
            row["subrole"] != "AXTabButton"
                && !matches!(role, Some("AXWindow" | "Window" | "TabItem" | "page tab"))
                && ["label", "title", "value", "description"]
                    .iter()
                    .any(|key| row[*key].as_str().is_some_and(|s| s.contains(text)))
        });
        let truncated = state["truncated"] == true || state["observations_truncated"] == true;
        let reason = if ready && found {
            return Ok(());
        } else if !ready || truncated {
            "화면 글을 아직 다 읽지 못했어요. 잠시 후 다시 요청해 주세요."
        } else {
            "요청한 문구를 찾지 못했어요."
        };
        let window;
        let title = if let Some(title) = state["window_title"].as_str() {
            title
        } else {
            window = self.window(&args, false).await.unwrap_or_default();
            window["title"].as_str().unwrap_or("제목 확인 불가")
        };
        Err(remote_error(&format!("{reason} 현재 창 제목은 {title:?}입니다.")).into())
    }
}

fn virtual_id(displays: &[Value]) -> Option<&Value> {
    displays.iter().find(|d| d["name"] == "TailRemote Display")
}

impl Desktop {
    pub fn path(&self, name: &str) -> Result<PathBuf, HandoffError> {
        let root = self.creation_root.as_ref().ok_or(Unavailable)?;
        Ok(root.join(name))
    }

    async fn isolate(
        &self,
        hash: &str,
        url: &str,
        args: &Value,
    ) -> Result<Option<DisplayLink>, HandoffError> {
        let failed = Remote("가상 모니터에 선택한 창만 표시할 수 없어 요청을 취소했어요.");
        let window = args["window_id"].as_u64();
        let target = window.filter(|w| *w > 0).ok_or(failed)?;
        let key = target.to_string();
        let before = self.backend.layout(None, target)?;
        if before[&key].is_null() {
            return Ok(None);
        }
        if before[&key]["pid"] != args["pid"] {
            return Err(failed);
        }
        let path = self.path(DISPLAY)?;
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
            let _ = self.restore(Some(hash)).await;
            return Ok(None);
        };
        uuid::Uuid::parse_str(id).map_err(|_| failed)?;
        receipt["id"] = json!(id);
        crate::services::disk_monitor::atomic_write(&path, &receipt.to_string())
            .map_err(|_| failed)?;
        let current = self.backend.layout(Some(id), target)?;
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
        let checked = self.backend.layout(Some(id), target)?;
        if checked["present"] != true
            || checked["other"] == true
            || checked[&key]["pid"] != args["pid"]
        {
            return Err(failed);
        }
        Ok(Some(DisplayLink::new(url.to_owned(), Some(id))))
    }

    pub async fn restore(&self, hash: Option<&str>) -> Option<()> {
        let path = self.path(DISPLAY).ok()?;
        let info: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
        let owner = info["owner"].as_str()?;
        self.backend.macos().then_some(())?;
        hex::decode_to_slice(owner, &mut [0; 32]).ok()?;
        match hash {
            Some(id) if id != owner => return None,
            None if self.path(CARDS).ok()?.join(owner).exists() => return None,
            _ => {}
        }
        let (_, list) = self.remote().await.ok()?;
        let id = info["id"].as_str();
        match virtual_id(&list) {
            Some(d) if id.is_none_or(|id| d["id"] == id) => {
                tail(&self.tailremote, "display remove").await.ok()?;
                let frame = &info["frame"];
                let key = frame["window_id"].to_string();
                if let Some(target) = frame["window_id"].as_u64()
                    && let Ok(now) = self.backend.layout(None, target)
                    && now[&key]["pid"] == frame["pid"]
                    && now[&key] != *frame
                {
                    let _ = call(&self.driver_bin, "set_window_frame", frame.clone()).await;
                }
            }
            None if list.is_empty() || (id.is_none() && hash.is_some()) => return None,
            _ => {}
        }
        fs::remove_file(path).ok()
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

pub(super) async fn call(bin: &Path, tool: &str, args: Value) -> Result<Value, HandoffError> {
    let read_tree = tool == "get_window_state" && args["include_accessibility_tree"] == true;
    let base_ms = if read_tree { 7000 } else { 3000 };
    let limit = Duration::from_millis(base_ms + args["duration_ms"].as_u64().unwrap_or(0));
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
            dir = tempfile::tempdir().map_err(|_| Unavailable)?;
            command
                .arg("--screenshot-out-file")
                .arg(dir.path().join("window.png"));
        }
        let mut child = command.spawn().map_err(|_| Unavailable)?;
        let mut stdin = child.stdin.take().ok_or(Unavailable)?;
        let write = stdin.write_all(args.to_string().as_bytes()).await;
        write.map_err(|_| Unavailable)?;
        drop(stdin);
        let finished = child.wait_with_output().await.map_err(|_| Unavailable)?;
        let mut output: Value =
            serde_json::from_slice(&finished.stdout).map_err(|_| Unavailable)?;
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
