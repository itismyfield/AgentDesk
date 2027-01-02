use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Json;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::capture::CaptureBackend;
use super::error::HandoffError::{self, Remote, Unavailable, WindowClosed};
use super::error::{Reply, remote_error};
use crate::services::platform::binary_resolver::runtime_command;

pub(super) struct Desktop {
    pub driver_bin: Arc<PathBuf>,
    pub tailremote: PathBuf,
    pub creation_root: Option<PathBuf>,
    pub backend: Arc<dyn CaptureBackend>,
    pub cards: tokio::sync::Mutex<CardOpens>,
    pub opening: AtomicUsize,
}

pub(super) struct OpeningGuard(Arc<Desktop>);

impl Drop for OpeningGuard {
    fn drop(&mut self) {
        self.0.opening.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub(super) struct CardOpens {
    pub last: Option<Opened>,
    watcher: Option<String>,
}

struct Isolated {
    id: String,
    screen: u32,
    size: (f64, f64),
    baseline: HashSet<u64>,
    followed: HashSet<u64>,
    ignored: HashSet<u64>,
    active_follow: Option<u64>,
}

pub(super) struct Opened {
    pub hash: String,
    pub at: Instant,
    pub result: Result<Value, Reply>,
}

pub const CARDS: &str = "runtime/handoff-cards";
const DISPLAY: &str = "handoff-display";
const VIRTUAL_DISPLAY: &str = "TailRemote Display";
const REPAINT_WINDOW: Duration = Duration::from_millis(150);
const PLATE_LIFE: Duration = Duration::from_secs(12);
const SECOND: Duration = Duration::from_secs(1);
const WATCH_GRACE: Duration = Duration::from_secs(30);
const WATCH_MAX: Duration = Duration::from_secs(600);
const WATCH_INTERVAL: Duration = Duration::from_millis(500);

const FAILED: &str = "screen_failed";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Space {
    #[serde(default)]
    id: Value,
    name: String,
    tab: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Target {
    pub title: String,
    pub pid: i32,
    pub window_id: u64,
    pub space: Option<Space>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_text: Option<String>,
    pub terminal: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundsState {
    Rect,
    Empty,
    Missing,
}

enum ViewCheckError {
    Driver(HandoffError),
    Message(String),
}

fn is_non_occluding_kind(window: &Value) -> bool {
    matches!(
        window["kind"].as_str(),
        Some("window_sharing_indicator" | "passive_popup")
    )
}

fn normalize_identity(raw: &str) -> String {
    let lowered = raw.trim().to_ascii_lowercase();
    lowered
        .strip_suffix(".exe")
        .or_else(|| lowered.strip_suffix(".app"))
        .unwrap_or(&lowered)
        .trim()
        .to_owned()
}

fn matches_browser_identity(raw: &str) -> bool {
    let trimmed = normalize_identity(raw);
    if trimmed.is_empty() {
        return false;
    }
    const BUNDLE_PREFIXES: [&str; 15] = [
        "com.citrolabs.ego",
        "com.apple.safari",
        "com.google.chrome",
        "org.mozilla.firefox",
        "company.thebrowser.browser",
        "company.thebrowser.dia",
        "com.brave.browser",
        "com.microsoft.edgemac",
        "com.microsoft.edge",
        "org.chromium.chromium",
        "com.vivaldi.",
        "com.operasoftware.opera",
        "app.zen-browser.",
        "ai.perplexity.comet",
        "com.kagi.kagimacos",
    ];
    if BUNDLE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return true;
    }
    let tokens: Vec<&str> = trimmed
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let joined = tokens.join(" ");
    const PHRASES: [&str; 10] = [
        "ego lite",
        "ego browser",
        "google chrome",
        "microsoft edge",
        "brave browser",
        "zen browser",
        "arc browser",
        "dia browser",
        "orion browser",
        "comet browser",
    ];
    if PHRASES.iter().any(|phrase| {
        joined == *phrase
            || (joined.starts_with(phrase) && joined.as_bytes().get(phrase.len()) == Some(&b' '))
    }) || matches!(
        joined.as_str(),
        "arc" | "brave" | "msedge" | "zen" | "comet" | "dia"
    ) {
        return true;
    }
    matches!(
        tokens[0],
        "safari" | "chromium" | "chrome" | "firefox" | "vivaldi" | "opera" | "orion"
    )
}

pub(crate) fn is_browser_window(row: &Value, app_name: Option<&str>) -> bool {
    ["bundle_id", "app", "app_name", "process_name", "owner_name"]
        .into_iter()
        .filter_map(|key| row[key].as_str())
        .chain(app_name)
        .any(matches_browser_identity)
}

fn matches_security_prompt_identity(raw: &str) -> bool {
    let trimmed = normalize_identity(raw);
    if trimmed.is_empty() {
        return false;
    }
    const PREFIXES: [&str; 12] = [
        "coreautha",
        "securityagent",
        "usernotificationcenter",
        "authorizationhost",
        "universalaccessauthwarn",
        "authenticationservicesagent",
        "com.apple.localauthentication",
        "com.apple.securityagent",
        "com.apple.usernotificationcenter",
        "com.apple.authorizationhost",
        "com.apple.universalaccessauthwarn",
        "com.apple.authenticationservices",
    ];
    if PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix)) {
        return true;
    }
    let compact: String = trimmed
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    matches!(
        compact.as_str(),
        "coreautha"
            | "securityagent"
            | "usernotificationcenter"
            | "authorizationhost"
            | "universalaccessauthwarn"
            | "authenticationservicesagent"
    )
}

fn is_security_prompt_window(row: &Value) -> bool {
    if matches!(
        row["kind"].as_str(),
        Some("security_prompt" | "permission_prompt" | "system_alert")
    ) {
        return true;
    }
    ["bundle_id", "app", "app_name", "process_name", "owner_name"]
        .into_iter()
        .filter_map(|key| row[key].as_str())
        .any(matches_security_prompt_identity)
}

fn normalized_window_field(row: &Value, key: &str) -> Option<String> {
    row[key]
        .as_str()
        .map(normalize_identity)
        .filter(|value| !value.is_empty())
}

fn is_verified_target_app_window(
    row: &Value,
    target_pid: i64,
    target_row: &Value,
    layout: &Value,
) -> bool {
    let Some(wid) = row["window_id"].as_u64() else {
        return false;
    };
    let Some(pid) = row["pid"].as_i64() else {
        return false;
    };
    if wid == 0 || target_pid <= 0 || i32::try_from(target_pid).is_err() || pid != target_pid {
        return false;
    }
    let layout_pid = &layout[wid.to_string()]["pid"];
    if !layout_pid.is_null() && layout_pid.as_i64() != Some(target_pid) {
        return false;
    }
    for key in ["bundle_id", "app", "app_name", "process_name", "owner_name"] {
        if let (Some(expected), Some(actual)) = (
            normalized_window_field(target_row, key),
            normalized_window_field(row, key),
        ) && expected != actual
        {
            return false;
        }
    }
    true
}

fn bounds_state(rect: &Value) -> BoundsState {
    let [x, y, w, h] = ["x", "y", "width", "height"].map(|k| rect[k].as_f64());
    match (x, y, w, h) {
        (Some(x), Some(y), Some(w), Some(h))
            if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() =>
        {
            if w > 0. && h > 0. {
                BoundsState::Rect
            } else {
                BoundsState::Empty
            }
        }
        _ => BoundsState::Missing,
    }
}

fn is_in_front_of(other: &Value, target: &Value) -> bool {
    let other_layer = other["layer"].as_i64().unwrap_or(0);
    let target_layer = target["layer"].as_i64().unwrap_or(0);
    if other_layer != target_layer {
        return other_layer > target_layer;
    }
    match (other["z_index"].as_i64(), target["z_index"].as_i64()) {
        (Some(oz), Some(tz)) => oz > tz,
        _ => false,
    }
}

fn center_in(rect: &Value, area: &Value) -> bool {
    let Some((cx, cy)) = middle(rect) else {
        return false;
    };
    let (Some(ax), Some(ay), Some(aw), Some(ah)) = (
        area["x"].as_f64(),
        area["y"].as_f64(),
        area["width"].as_f64(),
        area["height"].as_f64(),
    ) else {
        return false;
    };
    aw > 0. && ah > 0. && cx >= ax && cx <= ax + aw && cy >= ay && cy <= ay + ah
}

fn window_frame(row: &Value, layout: &Value) -> Option<Value> {
    let wid = row["window_id"].as_u64()?;
    let pid = row["pid"].as_i64()?;
    let key = wid.to_string();
    let from_layout = &layout[&key];
    if from_layout["pid"] == row["pid"] && bounds_state(from_layout) == BoundsState::Rect {
        return Some(from_layout.clone());
    }
    let bounds = &row["bounds"];
    (bounds_state(bounds) == BoundsState::Rect).then(|| {
        json!({
            "pid": pid,
            "window_id": wid,
            "x": bounds["x"],
            "y": bounds["y"],
            "width": bounds["width"],
            "height": bounds["height"],
        })
    })
}

pub(crate) fn release_terminal(waiting: &Path, close: bool) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        if !fs::symlink_metadata(waiting).is_ok_and(|file| file.file_type().is_fifo()) {
            return;
        }
        let mut options = fs::OpenOptions::new();
        options
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        let mut finished = options.open(waiting);
        if let Ok(finished) = &mut finished {
            let _ = finished.write_all(if close { b"close\n" } else { b"stay\n" });
        }
        let _ = fs::remove_file(waiting);
    }
    #[cfg(not(unix))]
    let _ = (waiting, close);
}

enum Front {
    Raised,
    SecurityPrompt,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    None,
    Background,
    Foreground,
}

struct ClickTarget {
    token: Option<String>,
    point: Option<(f64, f64)>,
}

impl ClickTarget {
    fn point(point: (f64, f64)) -> Self {
        Self {
            token: None,
            point: Some(point),
        }
    }
}

pub(super) fn new_session() -> String {
    format!("handoff-{}", uuid::Uuid::new_v4().simple())
}

pub(super) fn failed(ko: &str, en: &str) -> Reply {
    let body = json!({"error":FAILED, "message":ko, "message_en":en});
    (StatusCode::SERVICE_UNAVAILABLE, Json(body))
}

pub(super) fn still_preparing() -> Reply {
    let body = json!({"error":"screen_in_use",
        "message":"앞에서 누른 화면을 아직 준비하고 있어요. 잠시 뒤 다시 열어 주세요.",
        "message_en":"Another screen is still being prepared. Open this again in a moment."});
    (StatusCode::CONFLICT, Json(body))
}

pub(super) fn needs_agent(body: &Value) -> bool {
    body["error"] == FAILED
}

async fn tail(bin: &Path, args: &str) -> std::io::Result<String> {
    let mut cmd = Command::new(bin);
    cmd.args(args.split_ascii_whitespace()).kill_on_drop(true);
    let output = timeout(Duration::from_secs(4), cmd.output()).await??;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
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

    pub async fn available(&self) -> Result<bool, HandoffError> {
        let mac = self.backend.macos();
        match self.remote().await {
            Err(_) if mac => Ok(false),
            result => Ok(!result?.1.is_empty() || !mac),
        }
    }

    pub fn begin_open(self: &Arc<Self>) -> OpeningGuard {
        self.opening.fetch_add(1, Ordering::AcqRel);
        OpeningGuard(Arc::clone(self))
    }

    pub async fn viewing_active(&self) -> bool {
        if self.opening.load(Ordering::Acquire) > 0 {
            return true;
        }
        if self.arrangement().is_none() {
            return false;
        }
        tail(&self.tailremote, "status")
            .await
            .is_ok_and(|status| !status.contains("Sessions: none"))
    }

    pub async fn check_space(&self, space: &mut Space) -> Result<(), Reply> {
        self.space(space, false).await.map(drop)
    }

    pub async fn check_visible_unobstructed(&self, args: &Value) -> Result<Value, Reply> {
        let rows = self.all_windows(args).await.map_err(screen_error)?;
        let target = rows
            .iter()
            .find(|w| w["pid"] == args["pid"] && w["window_id"] == args["window_id"])
            .ok_or_else(|| screen_error(WindowClosed))?;
        if target["is_on_screen"] == false {
            return Err(failed(
                "선택한 창이 화면에 보이지 않아요. 창을 맨 앞으로 연 뒤 다시 요청해 주세요.",
                "The selected window is not visible on screen. Bring it to the front and try again.",
            ));
        }
        let target_bounds = bounds_state(&target["bounds"]);
        let target_layer = target["layer"].as_i64().unwrap_or(0);
        let same_app_blocker = rows
            .iter()
            .filter(|w| {
                w["pid"] == args["pid"]
                    && w["window_id"] != args["window_id"]
                    && w["is_on_screen"] == true
                    && !is_non_occluding_kind(w)
                    && w["layer"]
                        .as_i64()
                        .is_none_or(|layer| (0..24).contains(&layer))
            })
            .filter(|w| {
                let other_layer = w["layer"].as_i64().unwrap_or(0);
                let other_bounds = bounds_state(&w["bounds"]);
                if other_bounds == BoundsState::Empty {
                    return false;
                }
                if other_layer > target_layer {
                    return true;
                }
                if !is_in_front_of(w, target) {
                    return false;
                }
                match (target_bounds, other_bounds) {
                    (BoundsState::Rect, BoundsState::Rect) => {
                        overlaps(&target["bounds"], &w["bounds"])
                    }
                    _ => true,
                }
            })
            .max_by_key(|w| {
                (
                    w["layer"].as_i64().unwrap_or(0),
                    w["z_index"].as_i64().unwrap_or(i64::MIN),
                )
            });
        if let Some(blocker) = same_app_blocker {
            let id = blocker["window_id"].as_u64().unwrap_or_default();
            let title = blocker["title"].as_str().unwrap_or_default();
            return Err(failed(
                &format!(
                    "같은 앱의 다른 창({id}번 {title:?})이 대상 창을 덮고 있어요. 가린 창을 닫거나 대상 창을 맨 앞으로 가져온 뒤 다시 요청해 주세요."
                ),
                &format!(
                    "Another window of the same app ({id} {title:?}) is covering the target window. Close it or bring the target window to the front and try again."
                ),
            ));
        }
        let other_app_blocked = rows.iter().any(|w| {
            w["pid"] != args["pid"]
                && w["is_on_screen"] == true
                && !is_non_occluding_kind(w)
                && matches!(w["layer"].as_i64(), None | Some(0 | 8))
                && is_in_front_of(w, target)
                && target_bounds == BoundsState::Rect
                && bounds_state(&w["bounds"]) == BoundsState::Rect
                && overlaps(&target["bounds"], &w["bounds"])
        });
        if other_app_blocked {
            return Err(failed(
                "다른 앱의 창이 대상 창을 가리고 있어요. 대상 창을 맨 앞으로 가져온 뒤 다시 요청해 주세요.",
                "A window from another app is covering the target window. Bring the target window to the front and try again.",
            ));
        }
        Ok(target.clone())
    }

    async fn space(&self, space: &mut Space, open: bool) -> Result<Vec<String>, Reply> {
        let unread = || {
            failed(
                "ego lite 작업 공간을 읽지 못했어요.",
                "Could not read the ego lite task space.",
            )
        };
        let beside = self.driver_bin.with_file_name("ego-browser");
        let program = if cfg!(unix) && beside.is_file() {
            beside.into_os_string()
        } else {
            "ego-browser".into()
        };
        let life = PLATE_LIFE.as_millis();
        let want = json!(space);
        let script = format!("const want = {want}, open = {open}, life = {life};\n{SPACE_JS}")
            .replace('\n', " ");
        let mut command = Command::from(runtime_command(program).map_err(|_| unread())?);
        command.args(["nodejs", "-e", &script]).kill_on_drop(true);
        let output = timeout(Duration::from_secs(8), command.output()).await;
        let output = output.ok().and_then(Result::ok).ok_or_else(unread)?;
        let mut result: Value = String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| serde_json::from_str(line.strip_prefix("adk:")?).ok())
            .ok_or_else(unread)?;
        match result["fault"].as_str() {
            None => {
                space.id = result["id"].take();
                serde_json::from_value(result["others"].take()).map_err(|_| unread())
            }
            Some("duplicate") => Err(failed(
                "이름이 같은 작업 공간이 둘 이상이에요.",
                "More than one task space has this name.",
            )),
            Some("tab") => Err(failed(
                "작업하던 탭을 찾지 못했어요.",
                "Could not find the tab to work in.",
            )),
            Some(_) => Err(failed("작업 공간이 닫혔어요.", "The task space is closed.")),
        }
    }

    pub async fn show_space(&self, args: &Value, space: &mut Space) -> Result<Instant, Reply> {
        let others = self.space(space, true).await?;
        let plate_gone = Instant::now() + PLATE_LIFE + SECOND;
        let until = plate_gone - 2 * SECOND;
        if let Err(error) = self.enlarge_space(args, &space.name, &others, until).await {
            sleep_until(plate_gone).await;
            return Err(error);
        }
        Ok(plate_gone)
    }

    async fn click_target(
        &self,
        args: &Value,
        target: &ClickTarget,
        viewport: (u32, u32),
        prior: Attempt,
        attempts: &mut u32,
    ) -> Attempt {
        let token = target.token.as_deref();
        if prior == Attempt::None
            && let Some(click) = click_args(args, token, target.point, viewport, "background")
        {
            *attempts += 1;
            if call(&self.driver_bin, "click", click).await.is_ok() {
                return Attempt::Background;
            }
        }
        let fg_token = target.point.is_none().then_some(token).flatten();
        if let Some(click) = click_args(args, fg_token, target.point, viewport, "foreground") {
            *attempts += 1;
            let _ = call(&self.driver_bin, "click", click).await;
        }
        Attempt::Foreground
    }

    async fn enlarge_space(
        &self,
        args: &Value,
        name: &str,
        others: &[String],
        until: Instant,
    ) -> Result<(), Reply> {
        let query = space_query(name, others);
        let mut tapped = Attempt::None;
        let mut named = Attempt::None;
        let mut list_click = Attempt::None;
        let mut last_click: Option<Instant> = None;
        let mut list_open = false;
        let mut share = 0.0;
        let mut small = false;
        let mut button_found = false;
        let mut name_found = false;
        let mut attempts = 0_u32;
        while Instant::now() < until {
            if let Some((view, seen)) = self.plate_view(args, &query).await {
                list_open = seen.list_open;
                share = seen.share;
                small = seen.center.is_some();
                if seen.share >= 0.25 {
                    return Ok(());
                }
                let found_name = lone_name(&view, name, others);
                name_found = found_name.is_some();
                let button = space_list_button(&view);
                button_found = button.is_some();
                if small {
                    if let Some(point) = seen.center.filter(|_| tapped != Attempt::Foreground) {
                        tapped = self
                            .click_target(
                                args,
                                &ClickTarget::point(point),
                                seen.viewport,
                                tapped,
                                &mut attempts,
                            )
                            .await;
                        last_click = Some(Instant::now());
                    }
                } else if let Some(point) = found_name.filter(|_| named != Attempt::Foreground) {
                    named = self
                        .click_target(
                            args,
                            &ClickTarget::point(point),
                            seen.viewport,
                            named,
                            &mut attempts,
                        )
                        .await;
                    last_click = Some(Instant::now());
                } else if let Some(button) = button
                    .as_ref()
                    .filter(|_| !seen.list_open && list_click == Attempt::Background)
                {
                    list_click = self
                        .click_target(args, button, seen.viewport, list_click, &mut attempts)
                        .await;
                    last_click = Some(Instant::now());
                } else if last_click.is_none_or(|at| at.elapsed() >= 3 * SECOND) {
                    if seen.list_open {
                        let mut scroll = args.clone();
                        scroll["x"] = json!(seen.viewport.0 / 2);
                        scroll["y"] = json!(seen.viewport.1 / 2);
                        scroll["direction"] = json!("down");
                        scroll["by"] = json!("line");
                        scroll["amount"] = json!(6);
                        scroll["delivery_mode"] = json!("background");
                        let mut result = call(&self.driver_bin, "scroll", scroll.clone()).await;
                        if matches!(result, Err(HandoffError::NoEffect)) {
                            scroll["delivery_mode"] = json!("foreground");
                            result = call(&self.driver_bin, "scroll", scroll).await;
                        }
                        if result.is_err() {
                            break;
                        }
                    } else if let Some(button) = button.as_ref() {
                        list_click = self
                            .click_target(args, button, seen.viewport, list_click, &mut attempts)
                            .await;
                        last_click = Some(Instant::now());
                    }
                }
            }
            sleep(SECOND).await;
        }
        tracing::warn!(
            list_open,
            share,
            small,
            button_found,
            name_found,
            attempts,
            "ego space enlarge timed out"
        );
        Err(failed(
            "작업 공간을 크게 열지 못했어요.",
            "Could not open the task space at full size.",
        ))
    }

    async fn plate_view(&self, target: &Value, query: &str) -> Option<(Value, Plate)> {
        let dir = tempfile::tempdir().ok()?;
        let picture = dir.path().join("window.png");
        let mut args = target.clone();
        args["include_accessibility_tree"] = json!(true);
        args["tree_format"] = json!("elements");
        args["query"] = json!(query);
        args["max_image_dimension"] = json!(1200);
        args["screenshot_out_file"] = json!(picture);
        let view = call(&self.driver_bin, "get_window_state", args)
            .await
            .ok()?;
        if ["pid", "window_id"]
            .iter()
            .any(|key| view.get(*key).is_some_and(|id| id != &target[*key]))
        {
            return None;
        }
        let hint = places(&view, |text| text.starts_with(SPACE_HINT));
        let plate = find_plate(&fs::read(picture).ok()?, &hint)?;
        Some((view, plate))
    }

    async fn front(&self, args: &Value) -> Result<Front, Reply> {
        let front = match call(&self.driver_bin, "bring_to_front", args.clone()).await {
            Err(HandoffError::SecurityPrompt) => {
                let window = self.window(args, false).await.map_err(screen_error)?;
                return if window["is_on_screen"] == true {
                    Ok(Front::SecurityPrompt)
                } else {
                    Err(screen_error(WindowClosed))
                };
            }
            result => result.map_err(screen_error)?,
        };
        if front["activated"] == true && front["landed_on_target"] != false {
            return Ok(Front::Raised);
        }
        let mut ko = "선택한 창을 맨 앞으로 가져오지 못했어요.".to_owned();
        let mut en = "Could not bring the window to the front.".to_owned();
        if let Ok(top) = self.window(args, true).await
            && let Some(id) = top["window_id"].as_u64()
            && top["window_id"] != args["window_id"]
        {
            let title = top["title"].as_str().unwrap_or_default();
            ko.push_str(&format!(" 같은 앱의 앞 창은 {id}번 {title:?}입니다."));
            en.push_str(&format!(" Window {id} {title:?} is in front of it."));
        }
        Err(failed(&ko, &en))
    }

    pub fn target(&self, hash: &str) -> Option<Target> {
        let receipt = fs::read_to_string(self.path(CARDS).ok()?.join(hash)).ok()?;
        serde_json::from_str(receipt.split_once('\n')?.1).ok()
    }

    pub async fn open(
        self: &Arc<Self>,
        hash: &str,
        limit: Instant,
        cards: &mut CardOpens,
    ) -> Result<Value, Reply> {
        let mut target = self
            .target(hash)
            .ok_or_else(|| HandoffError::Closed.reply())?;
        let session = new_session();
        let args = json!({"session":session,"pid":target.pid,"window_id":target.window_id});
        let mut plate = None;
        let result = self
            .arrange(hash, &args, &mut target, limit, &mut plate)
            .await;
        if result.is_err() {
            let _ = self.restore(Some(hash)).await;
        }
        if let Some(gone) = plate {
            sleep_until(gone).await;
        }
        close(&self.driver_bin, &session).await;
        let (link, isolated) = result?;
        cards.watcher = isolated.map(|display| self.watch_display(hash, &target, display));
        Ok(link)
    }

    fn watch_display(
        self: &Arc<Self>,
        owner: &str,
        target: &Target,
        mut display: Isolated,
    ) -> String {
        let session = new_session();
        let key = session.clone();
        let args = json!({"session":session,"pid":target.pid,"window_id":target.window_id});
        let owner = owner.to_owned();
        let desktop = Arc::downgrade(self);
        let bin = self.driver_bin.clone();
        let started = Instant::now();
        let grace = started + WATCH_GRACE;
        let max_until = started + WATCH_MAX;
        tokio::spawn(async move {
            loop {
                sleep(WATCH_INTERVAL).await;
                let now = Instant::now();
                if now >= max_until {
                    break;
                }
                let Some(desktop) = desktop.upgrade() else {
                    break;
                };
                if now >= grace && !desktop.viewing_active().await {
                    break;
                }
                let Ok(cards) = tokio::time::timeout_at(max_until, desktop.cards.lock()).await
                else {
                    break;
                };
                if cards.watcher.as_ref() != Some(&session)
                    || display
                        .tick(&desktop, &owner, &args, max_until)
                        .await
                        .is_none()
                {
                    break;
                }
            }
            close(&bin, &session).await;
        });
        key
    }

    async fn arrange(
        &self,
        hash: &str,
        args: &Value,
        target: &mut Target,
        limit: Instant,
        plate: &mut Option<Instant>,
    ) -> Result<(Value, Option<Isolated>), Reply> {
        let no_remote = |_| {
            failed(
                "TailRemote가 준비되지 않았어요.",
                "TailRemote is not ready.",
            )
        };
        let (url, displays) = self.remote().await.map_err(no_remote)?;
        self.release_previous(hash, args).await?;
        self.window(args, false).await.map_err(screen_error)?;
        let front = self.front(args).await?;
        let mut ready = Instant::now() + 8 * SECOND;
        if let Some(space) = target.space.as_mut() {
            let gone = *plate.insert(self.show_space(args, space).await?);
            ready = gone.max(Instant::now() + 8 * SECOND);
        }
        if let Front::SecurityPrompt = front {
            return self.shared_link(args, &url, &displays).await;
        }
        self.check_visible_unobstructed(args).await?;
        if let Some(text) = target.expect_text.as_deref() {
            self.verify_view_for_open(args.clone(), text.trim()).await?;
        }
        if ready > limit {
            return Err(failed(
                "화면을 준비하는 데 너무 오래 걸렸어요.",
                "Preparing the screen took too long.",
            ));
        }
        self.place(hash, args, &url, &displays).await
    }

    async fn place(
        &self,
        hash: &str,
        args: &Value,
        url: &str,
        displays: &[Value],
    ) -> Result<(Value, Option<Isolated>), Reply> {
        let own = if self.backend.macos() {
            match self.isolate(hash, url, displays, args).await {
                Ok(display) => Some(display),
                Err(reason) => {
                    tracing::warn!(reason, "handoff using primary display");
                    let _ = self.restore(Some(hash)).await;
                    self.expand_on_main(hash, args).await;
                    None
                }
            }
        } else {
            self.pin(hash, args)?;
            None
        };
        self.front(args).await?;
        match own {
            Some(display) => Ok((
                display_link(url, Some(display.id.clone()), false)?,
                Some(display),
            )),
            None => self.shared_link(args, url, displays).await,
        }
    }

    async fn shared_link(
        &self,
        args: &Value,
        url: &str,
        displays: &[Value],
    ) -> Result<(Value, Option<Isolated>), Reply> {
        let id = self.shared_display(args, displays).await;
        Ok((display_link(url, id.map_err(screen_error)?, true)?, None))
    }

    async fn expand_on_main(&self, hash: &str, args: &Value) {
        let Some(window) = args["window_id"].as_u64() else {
            return;
        };
        let Ok(layout) = self.backend.layout(None, window) else {
            return;
        };
        let before = &layout[window.to_string()];
        if before["pid"] == args["pid"] && self.arrangement().is_none() {
            let _ = self.record(&json!({"owner":hash,"frame":before,"shared":true}));
        }
        let _ = self.fill_display(&layout["main"], args).await;
    }

    async fn fill_display_checked(&self, bounds: &Value, args: &Value) -> Result<(), HandoffError> {
        let mut area = bounds.as_object().ok_or(Unavailable)?.clone();
        for attr in ["pid", "window_id", "session"] {
            area.insert(attr.into(), args[attr].clone());
        }
        call(&self.driver_bin, "set_window_frame", Value::Object(area))
            .await
            .map(drop)
    }

    async fn fill_display(&self, bounds: &Value, args: &Value) -> Option<()> {
        self.fill_display_checked(bounds, args).await.ok()
    }

    async fn shared_display(
        &self,
        args: &Value,
        displays: &[Value],
    ) -> Result<Option<String>, HandoffError> {
        let primary = displays.iter().find(|d| d["primary"] == true);
        let target = if self.backend.macos() && displays.len() > 1 {
            let bounds = self.window(args, false).await?["bounds"].take();
            self.mac_display(args, &bounds, displays).await
        } else if !self.backend.macos()
            && displays.len() == 2
            && let Some(main) = primary
            && outside(&self.window(args, false).await?["bounds"], main) == Some(true)
        {
            displays.iter().find(|d| d["primary"] == false).or(primary)
        } else {
            primary
        };
        Ok(target
            .and_then(|d| d["id"].as_str())
            .filter(|id| {
                self.backend.macos() || id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .map(str::to_owned))
    }

    async fn mac_display<'a>(
        &self,
        args: &Value,
        bounds: &Value,
        displays: &'a [Value],
    ) -> Option<&'a Value> {
        let window = args["window_id"].as_u64()?;
        let main = self.backend.layout(None, window).ok()?["main"].take();
        let (primary, others): (Vec<_>, Vec<_>) =
            displays.iter().partition(|d| d["primary"] == true);
        let mut best = (0., None);
        for display in primary.into_iter().chain(others) {
            let area = if display["primary"] == true {
                Some(main.clone())
            } else if display["name"] == VIRTUAL_DISPLAY {
                let screen = self.backend.virtual_screen().await;
                screen
                    .and_then(|screen| self.backend.layout(Some(screen), window).ok())
                    .map(|mut layout| layout["display"].take())
            } else {
                display["id"]
                    .as_str()
                    .and_then(|id| self.backend.display_bounds(id))
            };
            let shown = area.and_then(|area| shared_area(bounds, &area));
            if let Some(shown) = shown.filter(|shown| *shown > best.0) {
                best = (shown, Some(display));
            }
        }
        best.1
    }

    async fn release_previous(&self, hash: &str, args: &Value) -> Result<(), Reply> {
        let Some(info) = self.arrangement() else {
            return Ok(());
        };
        let owner = info["owner"].as_str().unwrap_or_default();
        if owner == hash {
            if info["shared"] == true {
                let _ = self.restore(Some(owner)).await;
            }
            return Ok(());
        }
        let mut idle = false;
        for wait in [0, 1, 1] {
            sleep(Duration::from_secs(wait)).await;
            let status = tail(&self.tailremote, "status").await.map_err(|_| {
                failed(
                    "TailRemote 연결 상태를 확인하지 못했어요.",
                    "Could not check the TailRemote sessions.",
                )
            })?;
            idle = status.contains("Sessions: none");
            if idle {
                break;
            }
        }
        if !idle {
            let title = self.target(owner).map(|target| target.title);
            let ko = title.as_deref().unwrap_or("앞 요청");
            let en = title.as_deref().unwrap_or("Previous request");
            let body = json!({"error":"screen_in_use",
                "message":format!("다른 화면을 쓰는 중이에요. ‘{ko}’ 화면을 닫거나 그 카드의 ‘다 했어요’를 누른 뒤 다시 열어 주세요."),
                "message_en":format!("Another screen is in use. Close ‘{en}’ or press ‘다 했어요’ (Done) on its card, then open this again.")});
            return Err((StatusCode::CONFLICT, Json(body)));
        }
        if !self.backend.macos() || info["shared"] == true {
            let _ = self.restore(Some(owner)).await;
        } else {
            if info["frame"]["window_id"] != args["window_id"] {
                let _ = self.put(&info["frame"]).await;
            }
            for frame in info["followed"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.values())
            {
                if frame["window_id"] != args["window_id"] {
                    let _ = self.put(frame).await;
                }
            }
        }
        Ok(())
    }

    fn pin(&self, hash: &str, args: &Value) -> Result<(), Reply> {
        let pinned = || {
            let window = args["window_id"].as_u64()?;
            if self.arrangement().is_none() {
                let before = self.backend.placement(window, args["pid"].as_i64()?)?;
                self.record(&json!({"owner":hash,"pin":before})).ok()?;
            }
            self.backend.pin(window).then_some(())
        };
        pinned().ok_or_else(|| {
            failed(
                "선택한 창을 크게 열지 못했어요.",
                "Could not maximize the window.",
            )
        })
    }

    async fn put(&self, frame: &Value) -> Option<()> {
        call(&self.driver_bin, "set_window_frame", frame.clone())
            .await
            .ok()
            .map(drop)
    }

    async fn all_windows(&self, args: &Value) -> Result<Vec<Value>, HandoffError> {
        let filter = json!({"session": args["session"]});
        let list = call(&self.driver_bin, "list_windows", filter).await?;
        list.get("windows")
            .unwrap_or(&list)
            .as_array()
            .cloned()
            .ok_or(Unavailable)
    }

    async fn app_windows(&self, args: &Value) -> Result<Vec<Value>, HandoffError> {
        let filter = json!({"session": args["session"], "pid": args["pid"]});
        let list = call(&self.driver_bin, "list_windows", filter).await?;
        list.get("windows")
            .unwrap_or(&list)
            .as_array()
            .cloned()
            .ok_or(Unavailable)
    }

    async fn window(&self, args: &Value, front: bool) -> Result<Value, HandoffError> {
        let rows = self.app_windows(args).await?;
        let mut app = rows.iter().filter(|w| w["pid"] == args["pid"]);
        if !front {
            return app
                .find(|w| w["window_id"] == args["window_id"])
                .cloned()
                .ok_or(WindowClosed);
        }
        app.filter(|w| w["is_on_screen"] == true && !is_non_occluding_kind(w))
            .filter(|w| matches!(w["layer"].as_i64(), None | Some(0 | 8)))
            .max_by_key(|w| {
                (
                    w["layer"].as_i64().unwrap_or(0),
                    w["z_index"].as_i64().unwrap_or(i64::MIN),
                )
            })
            .cloned()
            .ok_or(WindowClosed)
    }

    async fn verify_view_reason(&self, mut args: Value, text: &str) -> Result<(), ViewCheckError> {
        args["include_accessibility_tree"] = json!(true);
        args["include_screenshot"] = json!(false);
        args["tree_format"] = json!("elements");
        args["query"] = json!(text);
        let state = match call(&self.driver_bin, "get_window_state", args.clone()).await {
            Ok(v) if v["pid"] == args["pid"] && v["window_id"] == args["window_id"] => v,
            Err(HandoffError::WindowClosed) => {
                return Err(ViewCheckError::Driver(HandoffError::WindowClosed));
            }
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
        Err(ViewCheckError::Message(format!(
            "{reason} 현재 창 제목은 {title:?}입니다."
        )))
    }

    pub async fn verify_view(&self, args: Value, text: &str) -> axum::response::Result<()> {
        match self.verify_view_reason(args, text).await {
            Ok(()) => Ok(()),
            Err(ViewCheckError::Driver(error)) => Err(error.into()),
            Err(ViewCheckError::Message(message)) => Err(remote_error(&message).into()),
        }
    }

    async fn verify_view_for_open(&self, args: Value, text: &str) -> Result<(), Reply> {
        match self.verify_view_reason(args, text).await {
            Ok(()) => Ok(()),
            Err(ViewCheckError::Driver(error)) => Err(screen_error(error)),
            Err(ViewCheckError::Message(message)) => Err(failed(
                &message,
                "The expected text was not found in the active view.",
            )),
        }
    }
}

impl Isolated {
    async fn tick(
        &mut self,
        desktop: &Desktop,
        owner: &str,
        args: &Value,
        until: Instant,
    ) -> Option<()> {
        let mut info = desktop.arrangement()?;
        if info["owner"] != owner || info["id"] != self.id || !info["others"].is_null() {
            return None;
        }
        let window = args["window_id"].as_u64()?;
        let layout = desktop.backend.layout(Some(self.screen), window).ok()?;
        (layout[window.to_string()]["pid"] == args["pid"]).then_some(())?;
        let bounds = &layout["display"];
        let size = display_size(bounds)?;
        let resized = self.size != size;
        if resized {
            (Instant::now() < until).then_some(())?;
            desktop.fill_display(bounds, args).await?;
            self.size = size;
        }
        self.follow_new_windows(desktop, &mut info, args, &layout, resized)
            .await;
        Some(())
    }

    async fn follow_new_windows(
        &mut self,
        desktop: &Desktop,
        info: &mut Value,
        args: &Value,
        layout: &Value,
        resized: bool,
    ) {
        let Some(target_window) = args["window_id"].as_u64().filter(|&wid| wid > 0) else {
            return;
        };
        let Some(target_pid) = args["pid"]
            .as_i64()
            .filter(|&pid| pid > 0 && i32::try_from(pid).is_ok())
        else {
            return;
        };
        let Ok(rows) = desktop.app_windows(args).await else {
            return;
        };
        let display_bounds = &layout["display"];
        let target_row = rows.iter().find(|w| {
            w["pid"].as_i64() == Some(target_pid) && w["window_id"].as_u64() == Some(target_window)
        });
        let live_ids: HashSet<u64> = rows
            .iter()
            .filter(|row| row["pid"].as_i64() == Some(target_pid))
            .filter_map(|row| row["window_id"].as_u64())
            .collect();
        let visible_ids: HashSet<u64> = rows
            .iter()
            .filter(|row| row["pid"].as_i64() == Some(target_pid) && row["is_on_screen"] == true)
            .filter_map(|row| row["window_id"].as_u64())
            .collect();
        let active_gone = self
            .active_follow
            .is_some_and(|wid| !visible_ids.contains(&wid));
        if active_gone {
            self.active_follow = None;
        }
        let mut ledger_changed = false;
        self.followed.retain(|wid| live_ids.contains(wid));
        if let Some(map) = info.get_mut("followed").and_then(Value::as_object_mut) {
            let before_len = map.len();
            map.retain(|k, frame| {
                frame["pid"].as_i64() == Some(target_pid)
                    && k.parse::<u64>().is_ok_and(|wid| live_ids.contains(&wid))
            });
            if map.len() != before_len {
                ledger_changed = true;
            }
        }
        for row in &rows {
            if row["pid"].as_i64() == Some(target_pid)
                && let Some(wid) = row["window_id"].as_u64()
                && wid != target_window
                && !self.baseline.contains(&wid)
                && is_security_prompt_window(row)
            {
                self.ignored.insert(wid);
            }
        }
        let top = target_row.and_then(|target_row| {
            rows.iter()
                .filter(|w| {
                    let Some(wid) = w["window_id"].as_u64() else {
                        return false;
                    };
                    wid != target_window
                        && !self.baseline.contains(&wid)
                        && !self.ignored.contains(&wid)
                        && w["is_on_screen"] == true
                        && !is_non_occluding_kind(w)
                        && !is_security_prompt_window(w)
                        && matches!(w["layer"].as_i64(), None | Some(0 | 8))
                        && is_verified_target_app_window(w, target_pid, target_row, layout)
                })
                .max_by_key(|w| {
                    (
                        w["layer"].as_i64().unwrap_or(0),
                        w["z_index"].as_i64().unwrap_or(i64::MIN),
                    )
                })
        });
        if let (Some(target_row), Some(row)) = (target_row, top) {
            let wid = row["window_id"].as_u64().unwrap_or_default();
            let wid_key = wid.to_string();
            let win_args = json!({
                "session": args["session"],
                "pid": target_pid,
                "window_id": wid,
            });
            let on_virtual = if bounds_state(&row["bounds"]) == BoundsState::Rect {
                center_in(&row["bounds"], display_bounds)
            } else {
                self.followed.contains(&wid)
            };
            if !on_virtual {
                let saved_frame = !info["followed"]
                    .as_object()
                    .is_some_and(|map| map.contains_key(&wid_key));
                if saved_frame && let Some(orig) = window_frame(row, layout) {
                    if !info["followed"].is_object() {
                        info["followed"] = json!({});
                    }
                    info["followed"][&wid_key] = orig;
                    let _ = desktop.record(info);
                } else if ledger_changed {
                    let _ = desktop.record(info);
                }
                match desktop
                    .fill_display_checked(display_bounds, &win_args)
                    .await
                {
                    Ok(()) => {
                        self.followed.insert(wid);
                        match call(&desktop.driver_bin, "bring_to_front", win_args).await {
                            Err(HandoffError::SecurityPrompt | HandoffError::InputRefused) => {
                                self.ignored.insert(wid);
                            }
                            _ => {
                                self.active_follow = Some(wid);
                            }
                        }
                    }
                    Err(error) => {
                        if matches!(
                            error,
                            HandoffError::SecurityPrompt | HandoffError::InputRefused
                        ) {
                            self.ignored.insert(wid);
                        }
                        if saved_frame
                            && let Some(map) =
                                info.get_mut("followed").and_then(Value::as_object_mut)
                            && map.remove(&wid_key).is_some()
                        {
                            let _ = desktop.record(info);
                        }
                    }
                }
                return;
            }
            if resized && self.active_follow == Some(wid) {
                let _ = desktop
                    .fill_display_checked(display_bounds, &win_args)
                    .await;
            }
            self.followed.insert(wid);
            let ahead_of_target = !is_in_front_of(target_row, row);
            if self.active_follow != Some(wid) && (active_gone || ahead_of_target) {
                match call(&desktop.driver_bin, "bring_to_front", win_args).await {
                    Ok(_) => {
                        self.active_follow = Some(wid);
                    }
                    Err(HandoffError::SecurityPrompt | HandoffError::InputRefused) => {
                        self.ignored.insert(wid);
                    }
                    Err(_) => {}
                }
            } else if !ahead_of_target && self.active_follow == Some(wid) {
                self.active_follow = None;
            }
            if ledger_changed {
                let _ = desktop.record(info);
            }
            return;
        }
        if ledger_changed {
            let _ = desktop.record(info);
        }
        if active_gone && target_row.is_some() {
            let _ = call(&desktop.driver_bin, "bring_to_front", args.clone()).await;
        }
    }
}

fn display_size(bounds: &Value) -> Option<(f64, f64)> {
    let size = (bounds["width"].as_f64()?, bounds["height"].as_f64()?);
    (size.0 > 0. && size.1 > 0.).then_some(size)
}

fn virtual_id(displays: &[Value]) -> Option<&Value> {
    displays.iter().find(|d| d["name"] == VIRTUAL_DISPLAY)
}

impl Desktop {
    pub fn path(&self, name: &str) -> Result<PathBuf, HandoffError> {
        let root = self.creation_root.as_ref().ok_or(Unavailable)?;
        Ok(root.join(name))
    }

    fn arrangement(&self) -> Option<Value> {
        serde_json::from_slice(&fs::read(self.path(DISPLAY).ok()?).ok()?).ok()
    }

    fn record(&self, info: &Value) -> Result<(), HandoffError> {
        crate::services::disk_monitor::atomic_write(&self.path(DISPLAY)?, &info.to_string())
            .map_err(|_| Unavailable)
    }

    fn forget_arrangement(&self) -> Option<()> {
        fs::remove_file(self.path(DISPLAY).ok()?).ok()
    }

    async fn settle(&self, screens: &Value, window: u64) -> Option<Value> {
        let mut last = Value::Null;
        for turn in 0..12 {
            if turn % 6 == 0 {
                self.backend.remirror(screens);
            }
            sleep(Duration::from_millis(250)).await;
            let now = self.backend.layout(None, window).unwrap_or_default();
            if now == last && self.backend.screens() == *screens {
                break;
            }
            last = now;
        }
        last.is_object().then_some(last)
    }

    async fn put_back(&self, frames: &Value, now: &Value, except: &str) {
        for (window, frame) in frames.as_object().into_iter().flatten() {
            let listed = !frame["pid"].is_null() && now[window]["pid"] == frame["pid"];
            if window != except && listed && now[window] != *frame {
                let _ = self.put(frame).await;
            }
        }
    }

    async fn isolate(
        &self,
        hash: &str,
        url: &str,
        displays: &[Value],
        args: &Value,
    ) -> Result<Isolated, &'static str> {
        let window = args["window_id"]
            .as_u64()
            .filter(|w| *w > 0)
            .ok_or("invalid window id")?;
        let key = window.to_string();
        let existing = virtual_id(displays);
        let add = existing.is_none();
        let saved = self.arrangement();
        if let Some(display) = existing
            && saved
                .as_ref()
                .is_none_or(|info| !info["id"].is_null() && info["id"] != display["id"])
        {
            return Err("unowned virtual display");
        }
        let before = self
            .backend
            .layout(None, window)
            .map_err(|_| "initial layout unavailable")?;
        if before[&key]["pid"] != args["pid"] {
            return Err("target window not found");
        }
        let current_windows = self
            .all_windows(args)
            .await
            .map_err(|_| "window list unavailable")?;
        let same_owner = saved.as_ref().is_some_and(|info| info["owner"] == hash);
        let mut info =
            saved.unwrap_or_else(|| json!({"frame":before[&key],"screens":self.backend.screens()}));
        info["owner"] = json!(hash);
        if info["frame"]["window_id"] != args["window_id"] {
            info["frame"] = before[&key].clone();
        }
        let mut followed = HashSet::new();
        let mut baseline = HashSet::new();
        if same_owner {
            if let Some(map) = info["followed"].as_object() {
                followed.extend(
                    map.iter()
                        .filter(|(_, frame)| frame["pid"] == args["pid"])
                        .filter_map(|(k, _)| k.parse::<u64>().ok()),
                );
            }
            if let Some(ids) = info["baseline"].as_array() {
                baseline.extend(ids.iter().filter_map(Value::as_u64));
            }
        } else if let Some(obj) = info.as_object_mut() {
            obj.remove("followed");
        }
        for frame in before.as_object().into_iter().flat_map(|map| map.values()) {
            if let Some(wid) = frame["window_id"].as_u64()
                && wid != window
                && !followed.contains(&wid)
            {
                baseline.insert(wid);
            }
        }
        for row in &current_windows {
            if let Some(wid) = row["window_id"].as_u64()
                && wid != window
                && !followed.contains(&wid)
            {
                baseline.insert(wid);
            }
        }
        let mut baseline_list: Vec<u64> = baseline.iter().copied().collect();
        baseline_list.sort_unstable();
        info["baseline"] = json!(baseline_list);
        if add {
            info["id"] = Value::Null;
            info["first"] = before.clone();
            info["others"] = before;
        }
        self.record(&info)
            .map_err(|_| "cannot save display arrangement")?;
        if add
            && let Err(error) = tail(
                &self.tailremote,
                "display add --width 720 --height 960 --hidpi",
            )
            .await
        {
            if error.kind() != std::io::ErrorKind::TimedOut {
                info["adding"] = json!(false);
                let _ = self.record(&info);
            }
            return Err("display add failed");
        }
        let displays = self
            .backend
            .displays(url)
            .await
            .map_err(|_| "display status unavailable")?;
        let display = virtual_id(&displays).ok_or("missing virtual display")?;
        let id = display["id"].as_str().ok_or("missing virtual display id")?;
        if display["primary"] == true || displays.iter().filter(|d| d["id"] == id).count() != 1 {
            return Err("ambiguous or primary display");
        }
        if matches!(id, "" | "." | "..") {
            return Err("missing display path segment");
        }
        info["id"] = json!(id);
        self.record(&info)
            .map_err(|_| "cannot save display arrangement")?;
        if !info["others"].is_null() {
            let now = self
                .settle(&info["screens"], window)
                .await
                .ok_or("window layout unavailable")?;
            self.put_back(&info["others"], &now, &key).await;
            info.as_object_mut()
                .ok_or("invalid arrangement")?
                .remove("others");
            self.record(&info)
                .map_err(|_| "cannot save display arrangement")?;
        }
        let screen = self
            .backend
            .virtual_screen()
            .await
            .ok_or("virtual screen not found")?;
        let current = self
            .backend
            .layout(Some(screen), window)
            .map_err(|_| "virtual display layout unavailable")?;
        for (other, frame) in current.as_object().ok_or("invalid display layout")? {
            if other != &key && !frame["pid"].is_null() && overlaps(frame, &current["display"]) {
                let mut frame = frame.clone();
                frame["x"] = json!(0);
                frame["y"] = json!(40);
                let _ = self.put(&frame).await;
            }
        }
        let size = display_size(&current["display"]).ok_or("virtual display size unavailable")?;
        let _ = self.fill_display(&current["display"], args).await;
        let checked = self
            .backend
            .layout(Some(screen), window)
            .map_err(|_| "virtual display layout unavailable")?;
        if checked["other"] == true {
            return Err("another window on virtual display");
        }
        if checked["present"] != true || checked[&key]["pid"] != args["pid"] {
            return Err("target missing from virtual display");
        }
        Ok(Isolated {
            id: id.to_owned(),
            screen,
            size,
            baseline,
            followed,
            ignored: HashSet::new(),
            active_follow: None,
        })
    }

    pub async fn restore(&self, hash: Option<&str>) -> Option<()> {
        let mut info = self.arrangement()?;
        let owner = info["owner"].as_str()?;
        hex::decode_to_slice(owner, &mut [0; 32]).ok()?;
        if hash.is_some_and(|id| id != owner) {
            return None;
        }
        if hash.is_none() && self.path(CARDS).ok()?.join(owner).exists() {
            if info["shared"] != true {
                self.backend.remirror(&info["screens"]);
            }
            return None;
        }
        if info["shared"] == true {
            let _ = self.put(&info["frame"]).await;
            return self.forget_arrangement();
        }
        if !info["pin"].is_null() {
            self.backend.unpin(&info["pin"]);
            return self.forget_arrangement();
        }
        self.backend.macos().then_some(())?;
        self.backend.remirror(&info["screens"]);
        let (_, list) = self.remote().await.ok()?;
        let id = info["id"].as_str();
        let window = info["frame"]["window_id"].as_u64()?;
        let screen = self.backend.virtual_screen().await;
        let mut frames = self.backend.layout(screen, window).unwrap_or_default();
        if let Some(area) = frames.as_object_mut().and_then(|f| f.remove("display")) {
            frames
                .as_object_mut()?
                .retain(|_, frame| !overlaps(frame, &area));
        }
        for (key, frame) in info["others"].as_object().into_iter().flatten() {
            frames[key] = frame.clone();
        }
        let target = window.to_string();
        for (key, frame) in info["followed"].as_object().into_iter().flatten() {
            if *key != target {
                frames[key] = frame.clone();
            }
        }
        frames[&target] = info["frame"].clone();
        let adding = || {
            let changed = fs::metadata(self.path(DISPLAY).ok()?)
                .ok()?
                .modified()
                .ok()?;
            Some(changed.elapsed().ok()? < 10 * SECOND)
        };
        match virtual_id(&list) {
            Some(d) if id.is_none_or(|id| d["id"] == id) => {
                info["others"] = frames.clone();
                self.record(&info).ok()?;
                tail(&self.tailremote, "display remove").await.ok()?;
            }
            None if list.is_empty()
                || (id.is_none()
                    && info["adding"] != false
                    && hash.is_some()
                    && adding() == Some(true)) =>
            {
                return None;
            }
            _ => {}
        }
        let now = self.settle(&info["screens"], window).await?;
        let first = &info["first"];
        let followed = info["followed"].as_object();
        frames.as_object_mut()?.retain(|key, _| {
            *key == target
                || now[key] != first[key]
                || followed.is_some_and(|map| map.contains_key(key))
        });
        self.put_back(&frames, &now, "").await;
        self.backend.remirror(&info["screens"]).then_some(())?;
        self.forget_arrangement()
    }
}

const SPACE_JS: &str = r#"
const all = await listTaskSpaces();
const rows = all.filter((space) => space.name === want.name);
const others = all.map((space) => space.name).filter((name) => name && name !== want.name);
let fault = null;
if (rows.length !== 1) fault = rows.length ? "duplicate" : "missing";
else if (want.id !== null && want.id !== rows[0].id) fault = "missing";
else {
  const delegated = rows[0].ownership === "agentDelegatedToUser";
  if (open || !delegated) {
    const task = await (delegated ? takeOverTaskSpace : useTaskSpace)(want.name);
    try {
      const labelled = async () => (await task.tabs()).filter((tab) => tab.label === want.tab);
      if ((await labelled()).length !== 1) fault = "tab";
      if (open && !fault) {
        await task.page(want.tab).cdp("Page.bringToFront");
        const active = await labelled();
        if (active.length !== 1 || !active[0].active) fault = "tab";
      }
      if (open && !fault) {
        await task.page(want.tab).evaluate((life) => {
          const plate = document.createElement("div");
          plate.popover = "manual";
          plate.style.cssText = "all:initial;display:block;position:fixed;inset:0;width:100vw;height:100vh;z-index:2147483647;background:#ff00c8;forced-color-adjust:none";
          document.documentElement.append(plate);
          plate.showPopover();
          setTimeout(() => plate.remove(), life);
        }, life);
      }
    } finally {
      if (open && (delegated || !fault)) await task.handOff();
    }
  }
}
console.log("adk:" + JSON.stringify({ id: rows[0]?.id ?? null, fault, others }));
"#;

const SPACE_HINT: &str = "Hold ⌥ and press S";
const SPACE_LIST_BUTTON: &str = "Open Space";

fn places(view: &Value, wanted: impl Fn(&str) -> bool) -> Vec<Value> {
    matching_rects(view, |row| {
        ["label", "title", "value", "description"]
            .iter()
            .any(|key| row[*key].as_str().is_some_and(&wanted))
    })
}

fn matching_rects(view: &Value, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
    ["elements", "observations"]
        .iter()
        .filter_map(|key| view[*key].as_array())
        .flatten()
        .filter(|row| wanted(row))
        .filter_map(|row| picture_rect(view, row))
        .filter(|rect| {
            let tall = view["screenshot_height"].as_f64().unwrap_or(f64::MAX);
            rect["height"]
                .as_f64()
                .is_some_and(|height| height < tall / 4.)
        })
        .collect()
}

fn picture_rect(view: &Value, row: &Value) -> Option<Value> {
    let read = |rect: &Value| {
        let [x, y, w, h] = ["x", "y", "w", "h"].map(|key| rect[key].as_f64());
        Some([x?, y?, w?, h?])
    };
    let [x, y, w, h] = read(&row["screenshot_frame"]).or_else(|| {
        let window = &view["window_bounds"];
        let scale = view["screenshot_width"].as_f64()? / window["width"].as_f64()?;
        let [x, y, w, h] = read(&row["frame"])?;
        let (left, top) = (window["x"].as_f64()?, window["y"].as_f64()?);
        Some([x - left, y - top, w, h].map(|v| v * scale))
    })?;
    (w > 0. && h > 0.).then(|| json!({"x":x,"y":y,"width":w,"height":h}))
}

fn middle(rect: &Value) -> Option<(f64, f64)> {
    let half = |at: &str, size: &str| Some(rect[at].as_f64()? + rect[size].as_f64()? / 2.);
    Some((half("x", "width")?, half("y", "height")?))
}

fn click_args(
    args: &Value,
    token: Option<&str>,
    point: Option<(f64, f64)>,
    (width, height): (u32, u32),
    mode: &str,
) -> Option<Value> {
    if let Some(token) = token {
        return Some(json!({
            "session": args["session"],
            "element_token": token,
            "delivery_mode": mode,
        }));
    }
    let (x, y) = point?;
    let mut click = args.clone();
    click["x"] = json!(x);
    click["y"] = json!(y);
    if width > 0 && height > 0 {
        click["coordinate_space"] = json!({"width": width, "height": height});
    }
    click["delivery_mode"] = json!(mode);
    Some(click)
}

fn space_query(name: &str, others: &[String]) -> String {
    let mut terms = vec![SPACE_LIST_BUTTON.to_owned(), SPACE_HINT.to_owned()];
    let mut push = |text: &str| {
        if !terms.iter().any(|existing| existing == text) {
            terms.push(text.to_owned());
        }
        if text.chars().count() > 4 {
            let prefix: String = text.chars().take(4).collect();
            if !terms.contains(&prefix) {
                terms.push(prefix);
            }
        }
    };
    push(name);
    for other in others {
        push(other);
    }
    terms.join("|")
}

fn row_token(row: &Value) -> Option<String> {
    row["element_token"]
        .as_str()
        .or_else(|| row["token"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn space_list_button(view: &Value) -> Option<ClickTarget> {
    let tall = view["screenshot_height"].as_f64().unwrap_or(f64::MAX);
    ["elements", "observations"]
        .iter()
        .filter_map(|key| view[*key].as_array())
        .flatten()
        .find_map(|row| {
            let mut texts = ["label", "title", "value", "description"]
                .into_iter()
                .filter_map(|key| row[key].as_str())
                .map(str::trim);
            let matched = matches!(row["role"].as_str(), Some("AXButton" | "Button"))
                && !texts
                    .clone()
                    .any(|text| text.starts_with("Open Space in new window"))
                && texts.any(|text| {
                    matches!(
                        text,
                        SPACE_LIST_BUTTON
                            | "Open Space (⌥S)"
                            | "Open Space (Alt+S)"
                            | "Open Space list"
                    )
                });
            if !matched {
                return None;
            }
            let token = row_token(row);
            let point = match picture_rect(view, row) {
                Some(rect)
                    if rect["height"]
                        .as_f64()
                        .is_some_and(|height| height < tall / 4.) =>
                {
                    middle(&rect)
                }
                Some(_) => return None,
                None => None,
            };
            (token.is_some() || point.is_some()).then_some(ClickTarget { token, point })
        })
}

fn ellipsis_prefix(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let prefix = trimmed
        .strip_suffix('…')
        .or_else(|| trimmed.strip_suffix("..."))?
        .trim_end();
    (prefix.chars().count() >= 4).then_some(prefix)
}

fn lone_name(view: &Value, name: &str, others: &[String]) -> Option<(f64, f64)> {
    if view["truncated"] == true || view["observations_truncated"] == true {
        return None;
    }
    let exact = places(view, |text| text == name);
    let found = if !exact.is_empty() {
        exact
    } else {
        places(view, |text| {
            ellipsis_prefix(text).is_some_and(|prefix| {
                name.starts_with(prefix) && !others.iter().any(|other| other.starts_with(prefix))
            })
        })
    };
    let height = |rect: &Value| rect["height"].as_f64().unwrap_or(f64::MAX);
    let spot = found
        .iter()
        .min_by(|a, b| height(a).total_cmp(&height(b)))?;
    let taken = places(view, |text| {
        others.iter().any(|other| other == text)
            || ellipsis_prefix(text).is_some_and(|prefix| {
                !name.starts_with(prefix) && others.iter().any(|other| other.starts_with(prefix))
            })
    });
    let ambiguous = found.iter().any(|same| !overlaps(same, spot))
        || taken.iter().any(|other| overlaps(other, spot));
    if ambiguous { None } else { middle(spot) }
}

struct Plate {
    share: f64,
    center: Option<(f64, f64)>,
    list_open: bool,
    viewport: (u32, u32),
}

fn find_plate(picture: &[u8], hint: &[Value]) -> Option<Plate> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(picture));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    let step = info.color_type.samples();
    let marked = pixels
        .chunks_exact(info.line_size)
        .enumerate()
        .flat_map(|(y, row)| {
            row.chunks_exact(step)
                .enumerate()
                .filter_map(move |(x, pixel)| {
                    matches!(pixel, [200..=255, 0..=90, 150..=230, ..])
                        .then_some((x as f64, y as f64))
                })
        });
    let (count, across, down) = marked.clone().fold((0_u64, 0., 0.), |(n, sx, sy), (x, y)| {
        (n + 1, sx + x, sy + y)
    });
    let total = f64::from(info.width) * f64::from(info.height);
    let share = count as f64 / total;
    let mid = (across / count.max(1) as f64, down / count.max(1) as f64);
    let blocked = hint
        .iter()
        .filter_map(|rect| {
            let (x, y) = middle(rect)?;
            Some((
                x,
                y,
                rect["width"].as_f64()? / 2. + 6.,
                rect["height"].as_f64()? / 2. + 6.,
            ))
        })
        .collect::<Vec<_>>();
    let covered = |(x, y): (f64, f64)| {
        blocked
            .iter()
            .any(|&(cx, cy, w, h)| (cx - x).abs() <= w && (cy - y).abs() <= h)
    };
    let center = if !(0.003..0.25).contains(&share) {
        None
    } else if !covered(mid) {
        Some(mid)
    } else {
        let mut column = vec![None; info.height as usize];
        let mut row = vec![None; info.width as usize];
        for (x, y) in marked.filter(|&point| !covered(point)) {
            if x == mid.0.round() {
                column[y as usize] = Some((x, y));
            }
            if y == mid.1.round() {
                row[x as usize] = Some((x, y));
            }
        }
        column
            .split(Option::is_none)
            .chain(row.split(Option::is_none))
            .max_by_key(|run| run.len())
            .and_then(|run| run.get(run.len() / 2).copied().flatten())
    };
    Some(Plate {
        share,
        center,
        list_open: !hint.is_empty(),
        viewport: (info.width, info.height),
    })
}

fn display_link(url: &str, id: Option<String>, shared: bool) -> Result<Value, Reply> {
    let id = id
        .filter(|id| !matches!(id.as_str(), "" | "." | ".."))
        .ok_or_else(|| {
            failed(
                "창이 있는 모니터를 찾지 못했어요.",
                "Could not find the display showing the window.",
            )
        })?;
    let id = url::form_urlencoded::byte_serialize(id.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    Ok(json!({"url":format!("{url}/display/{id}"), "shared":shared}))
}

fn screen_error(error: HandoffError) -> Reply {
    match error {
        WindowClosed => failed(
            "작업하던 창을 찾지 못했어요. 창이 열려 있는지 확인해 주세요.",
            "Could not find the window. Check that it is still open.",
        ),
        Unavailable => failed(
            "화면 조작 프로그램에 연결하지 못했어요. 실행 중인지 확인해 주세요.",
            "Could not reach the screen control app. Check that it is running.",
        ),
        _ => failed(
            "화면 조작 프로그램이 요청을 거절했어요.",
            "The screen control app refused the request.",
        ),
    }
}

fn shared_area(a: &Value, b: &Value) -> Option<f64> {
    let shared = |at: &str, size: &str| {
        let (a_start, b_start) = (a[at].as_f64()?, b[at].as_f64()?);
        let end = (a_start + a[size].as_f64()?).min(b_start + b[size].as_f64()?);
        Some((end - a_start.max(b_start)).max(0.))
    };
    Some(shared("x", "width")? * shared("y", "height")?)
}

fn overlaps(a: &Value, b: &Value) -> bool {
    let apart = |at: &str, size: &str| {
        let edge = |rect: &Value| Some((rect[at].as_f64()?, rect[size].as_f64()?));
        edge(a)
            .zip(edge(b))
            .is_none_or(|((a, aw), (b, bw))| a + aw <= b || b + bw <= a)
    };
    !apart("x", "width") && !apart("y", "height")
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
        if tool == "get_window_state"
            && args["include_screenshot"] != false
            && args["screenshot_out_file"].is_null()
        {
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
        if let Some(code) =
            code.filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        {
            tracing::warn!(tool, code, "handoff driver error");
        }
        let refused = result["effect"] == "refused"
            || replies
                .iter()
                .any(|v| v["ok"] == false || v["isError"] == true || !v["error"].is_null());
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
            Some("security_prompt_protected") => Err(HandoffError::SecurityPrompt),
            Some("no_focused_text_input") => Err(HandoffError::NoFocusedTextInput),
            _ if result["effect"] == "no_effect" => Err(HandoffError::NoEffect),
            _ if matches!(tool, "list_windows" | "bring_to_front" | "set_window_frame")
                && (refused || code.is_some()) =>
            {
                Err(HandoffError::InputRefused)
            }
            _ if !finished.status.success()
                || refused
                || (tool == "get_window_state" && code.is_some()) =>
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
