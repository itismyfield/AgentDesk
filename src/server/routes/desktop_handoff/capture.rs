use super::error::HandoffError;
use crate::server::web_surface::host_allowlist::parse_tailscale_self;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};

const PING_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq)]
pub(super) struct Frame {
    pub jpeg: Bytes,
    pub native: (u32, u32),
}

type Latest = Result<Frame, HandoffError>;

#[cfg(any(target_os = "macos", test))]
pub(super) fn publish(sender: &watch::Sender<Latest>, next: Latest) {
    sender.send_if_modified(|slot| {
        if matches!(slot, Err(HandoffError::Closed | HandoffError::WindowClosed))
            || matches!((&*slot, &next), (Ok(old), Ok(new)) if old == new)
        {
            return false;
        }
        *slot = next;
        true
    });
}

pub(super) struct Capture {
    pub frames: watch::Sender<Latest>,
    pub displayed: watch::Sender<(u32, u32)>,
    #[cfg(target_os = "macos")]
    owner: Option<mac::Handle>,
}

impl Capture {
    #[cfg(any(target_os = "macos", test))]
    pub fn new() -> Self {
        Self {
            frames: watch::Sender::new(Err(HandoffError::Unavailable)),
            displayed: watch::Sender::new((0, 0)),
            #[cfg(target_os = "macos")]
            owner: None,
        }
    }

    pub fn stop(&mut self, reason: HandoffError) {
        let _ = self.frames.send_replace(Err(reason));
        #[cfg(target_os = "macos")]
        self.owner.take();
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop(HandoffError::Closed);
    }
}

#[async_trait::async_trait]
pub(super) trait CaptureBackend: Send + Sync {
    async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError>;
    fn macos(&self) -> bool {
        cfg!(target_os = "macos")
    }
    fn mirrored(&self) -> bool {
        false
    }
    async fn display_thumbnail(&self, _id: &str) -> Option<Vec<u8>> {
        None
    }
    fn layout(&self, _id: Option<&str>, _window: u64) -> Result<Value, HandoffError> {
        #[cfg(target_os = "macos")]
        return window_list(false, false, _id, _window).ok_or(HandoffError::Unavailable);
        #[cfg(not(target_os = "macos"))]
        Err(HandoffError::Unavailable)
    }
    async fn status(&self, url: &str) -> Option<reqwest::Response> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
            .ok()?;
        http.get(url).send().await.ok()
    }
    async fn displays(&self, url: &str) -> Result<Vec<Value>, HandoffError> {
        #[derive(serde::Deserialize)]
        struct Status {
            #[serde(default)]
            displays: Vec<Value>,
        }
        let response =
            self.status(&format!("{url}/api/status"))
                .await
                .ok_or(HandoffError::Remote(
                    "TailRemote 설치와 실행 상태를 확인해 주세요.",
                ))?;
        let unavailable = HandoffError::Remote("TailRemote가 아직 Ready 상태가 아니에요.");
        if response.status() != reqwest::StatusCode::OK {
            return Err(unavailable);
        }
        Ok(response
            .json::<Status>()
            .await
            .map_err(|_| unavailable)?
            .displays)
    }
    async fn app_name(&self, _pid: i32) -> Result<String, HandoffError> {
        Err(HandoffError::Unavailable)
    }
    async fn tailnet_name(&self) -> Option<String> {
        let status = crate::services::platform::binary_resolver::tailscale_status().await?;
        (status["CurrentTailnet"]["MagicDNSEnabled"] == true)
            .then(|| parse_tailscale_self(&status).0.pop())
            .flatten()
    }
    fn thumbnail(&self, frame: Frame) -> Option<Vec<u8>> {
        Some(frame.jpeg.to_vec())
    }
}

pub(super) struct ScreenCaptureKit;

#[cfg(not(target_os = "macos"))]
#[async_trait::async_trait]
impl CaptureBackend for ScreenCaptureKit {
    async fn check_window(&self, _: i32, _: u64) -> Result<Capture, HandoffError> {
        Err(HandoffError::Unavailable)
    }

    #[cfg(windows)]
    async fn display_thumbnail(&self, id: &str) -> Option<Vec<u8>> {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot")?);
        let mut cmd = tokio::process::Command::new(
            system.join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        );
        cmd.creation_flags(0x08000000)
            .kill_on_drop(true)
            .env("ADK_HANDOFF_DISPLAY", format!(r"\\.\{id}"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("../../../../native/windows/display_thumbnail.ps1"),
            ]);
        let output = timeout(Duration::from_secs(3), cmd.output())
            .await
            .ok()?
            .ok()?;
        (output.status.success()
            && output.stdout.starts_with(&[0xff, 0xd8])
            && output.stdout.ends_with(&[0xff, 0xd9]))
        .then_some(output.stdout)
    }
}

pub(super) async fn stream(
    mut socket: WebSocket,
    frames: watch::Receiver<Latest>,
    displayed: watch::Sender<(u32, u32)>,
    replaced: oneshot::Receiver<()>,
) {
    let Some(code) = (tokio::select! {
        biased;
        result = replaced => Some(if result.is_ok() { 4003 } else { 4001 }),
        result = send_frames(&mut socket, frames, displayed) => result,
    }) else {
        return;
    };
    let close = Message::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }));
    let _ = send(&mut socket, close).await;
}

async fn send(socket: &mut WebSocket, message: Message) -> Option<()> {
    timeout(Duration::from_secs(3), socket.send(message))
        .await
        .ok()?
        .ok()
}

async fn send_frames(
    socket: &mut WebSocket,
    mut frames: watch::Receiver<Latest>,
    displayed: watch::Sender<(u32, u32)>,
) -> Option<u16> {
    frames.mark_changed();
    let mut pings = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut answered = true;
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                    answered = true;
                    continue;
                }
                _ => return None,
            },
            _ = pings.tick() => {
                if !std::mem::take(&mut answered) {
                    return None;
                }
                send(socket, Message::Ping(Bytes::new())).await?;
                continue;
            }
            _ = frames.changed() => {}
        }
        let frame = match frames.borrow_and_update().clone() {
            Ok(frame) => frame,
            Err(HandoffError::WindowClosed) => return Some(4002),
            Err(_) => return Some(4001),
        };
        send(socket, Message::Binary(frame.jpeg)).await?;
        displayed.send_replace(frame.native);
    }
}

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(target_os = "macos", unsafe(no_mangle))]
pub(super) extern "C" fn adk_capture_pixels(points: f64, factor: f64, scale: f64) -> u32 {
    if ![points, factor, scale]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
    {
        return 0;
    }
    (points * factor / scale).round() as u32
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::ffi::c_void;

    type Sender = watch::Sender<Latest>;
    unsafe extern "C" {
        fn adk_display_mirrored() -> bool;
        fn adk_capture_start(
            pid: i32,
            window: u32,
            display: *const libc::c_char,
            sender: *mut c_void,
        ) -> *mut c_void;
        fn adk_capture_tap(handle: *mut c_void);
        fn adk_capture_stop(handle: *mut c_void);
        fn adk_app_name(pid: i32, name: *mut u8, cap: usize);
        fn adk_thumbnail(src: *const u8, len: usize, dst: *mut u8, cap: usize) -> usize;
    }

    impl Capture {
        pub fn tap(&self) {
            if let Some(handle) = &self.owner {
                unsafe { adk_capture_tap(handle.0 as *mut c_void) };
            }
        }
    }

    pub(super) struct Handle(usize);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { adk_capture_stop(self.0 as *mut c_void) };
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn adk_capture_release(sender: *mut Sender) {
        drop(unsafe { Box::from_raw(sender) });
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn adk_capture_frame(
        sender: *const Sender,
        bytes: *const u8,
        len: usize,
        target_w: u32,
        target_h: u32,
    ) {
        let native = (target_w, target_h);
        let jpeg = Bytes::copy_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
        publish(unsafe { &*sender }, Ok(Frame { jpeg, native }));
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn adk_capture_failed(sender: *const Sender, window_closed: bool) {
        let reason = if window_closed {
            HandoffError::WindowClosed
        } else {
            HandoffError::Unavailable
        };
        publish(unsafe { &*sender }, Err(reason));
    }

    #[async_trait::async_trait]
    impl CaptureBackend for ScreenCaptureKit {
        async fn app_name(&self, pid: i32) -> Result<String, HandoffError> {
            let name = tokio::task::spawn_blocking(move || {
                let mut name = [0u8; 256];
                unsafe { adk_app_name(pid, name.as_mut_ptr(), name.len()) };
                std::ffi::CStr::from_bytes_until_nul(&name)
                    .ok()
                    .and_then(|n| n.to_str().ok())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .await;
            Ok(name.ok().flatten().unwrap_or_else(|| "앱".into()))
        }

        fn mirrored(&self) -> bool {
            unsafe { adk_display_mirrored() }
        }

        async fn display_thumbnail(&self, id: &str) -> Option<Vec<u8>> {
            uuid::Uuid::parse_str(id).ok()?;
            let display = std::ffi::CString::new(id).ok()?;
            let capture = Capture::start(0, 0, Some(&display)).await.ok()?;
            let frame = capture.frames.borrow().clone().ok()?;
            self.thumbnail(frame)
        }

        fn thumbnail(&self, frame: Frame) -> Option<Vec<u8>> {
            let mut bytes = vec![0; 256 * 1024];
            let jpeg = frame.jpeg;
            let len = unsafe {
                adk_thumbnail(jpeg.as_ptr(), jpeg.len(), bytes.as_mut_ptr(), bytes.len())
            };
            bytes.truncate(len);
            (len != 0).then_some(bytes)
        }

        async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError> {
            let window = u32::try_from(window).map_err(|_| HandoffError::BadRequest)?;
            Capture::start(pid, window, None).await
        }
    }

    impl Capture {
        async fn start(
            pid: i32,
            window: u32,
            display: Option<&std::ffi::CStr>,
        ) -> Result<Self, HandoffError> {
            let mut capture = Capture::new();
            let mut ready = capture.frames.subscribe();
            let sender = Box::into_raw(Box::new(capture.frames.clone()));
            let handle = unsafe {
                adk_capture_start(
                    pid,
                    window,
                    display.map_or(std::ptr::null(), |id| id.as_ptr()),
                    sender.cast(),
                )
            } as usize;
            if handle == 0 {
                return Err(HandoffError::Unavailable);
            }
            capture.owner = Some(Handle(handle));
            timeout(Duration::from_secs(3), ready.changed())
                .await
                .map_err(|_| HandoffError::Unavailable)?
                .map_err(|_| HandoffError::Unavailable)?;
            ready.borrow().as_ref().map_err(|err| *err)?;
            Ok(capture)
        }
    }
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
