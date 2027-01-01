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
    fn screens(&self) -> Value {
        Value::Null
    }
    fn remirror(&self, _screens: &Value) -> bool {
        true
    }
    fn placement(&self, _window: u64, _pid: i64) -> Option<Value> {
        None
    }
    fn pin(&self, _window: u64) -> bool {
        false
    }
    fn unpin(&self, _before: &Value) {}
    async fn virtual_screen(&self) -> Option<u32> {
        #[cfg(target_os = "macos")]
        {
            let script = r#"ObjC.import("AppKit");
                const matches = $.NSScreen.screens.js.filter(s => s.localizedName.js === "TailRemote Display");
                if (matches.length !== 1) throw Error();
                matches[0].deviceDescription.objectForKey("NSScreenNumber").js"#;
            let mut command = tokio::process::Command::new("/usr/bin/osascript");
            command
                .args(["-l", "JavaScript", "-e", script])
                .kill_on_drop(true);
            let result = tokio::time::timeout(Duration::from_secs(3), command.output())
                .await
                .ok()?
                .ok()?;
            result.status.success().then_some(())?;
            std::str::from_utf8(&result.stdout)
                .ok()?
                .trim()
                .parse()
                .ok()
                .filter(|id| *id != 0)
        }
        #[cfg(not(target_os = "macos"))]
        None
    }
    fn layout(&self, _id: Option<u32>, _window: u64) -> Result<Value, HandoffError> {
        #[cfg(target_os = "macos")]
        return window_list(false, false, _id, _window).ok_or(HandoffError::Unavailable);
        #[cfg(not(target_os = "macos"))]
        Err(HandoffError::Unavailable)
    }
    fn display_bounds(&self, _id: &str) -> Option<Value> {
        None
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
    fn placement(&self, window: u64, pid: i64) -> Option<Value> {
        win::placement(window, pid)
    }

    #[cfg(windows)]
    fn pin(&self, window: u64) -> bool {
        win::pin(window)
    }

    #[cfg(windows)]
    fn unpin(&self, before: &Value) {
        win::unpin(before);
    }
}

#[cfg(windows)]
mod win {
    use serde_json::{Value, json};
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    fn handle(window: u64) -> HWND {
        window as usize as HWND
    }

    fn set_top(window: HWND, top: bool) -> bool {
        let order = if top { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(window, order, 0, 0, 0, 0, keep) != 0 }
    }

    fn read(window: HWND, pid: i64) -> Option<WINDOWPLACEMENT> {
        let mut owner = 0;
        let mut place: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        place.length = size_of::<WINDOWPLACEMENT>() as u32;
        let read = unsafe {
            GetWindowThreadProcessId(window, &mut owner) != 0
                && GetWindowPlacement(window, &mut place) != 0
        };
        (read && i64::from(owner) == pid).then_some(place)
    }

    pub fn placement(window: u64, pid: i64) -> Option<Value> {
        let place = read(handle(window), pid)?;
        let style = unsafe { GetWindowLongPtrW(handle(window), GWL_EXSTYLE) };
        let rect = place.rcNormalPosition;
        Some(json!({"window_id":window,"pid":pid,"show":place.showCmd,
            "rect":[rect.left, rect.top, rect.right, rect.bottom],
            "top":style & WS_EX_TOPMOST as isize != 0}))
    }

    pub fn pin(window: u64) -> bool {
        let window = handle(window);
        unsafe { ShowWindow(window, SW_MAXIMIZE) };
        set_top(window, true) && unsafe { GetForegroundWindow() == window }
    }

    pub fn unpin(before: &Value) {
        let restore = || {
            let window = handle(before["window_id"].as_u64()?);
            let mut place = read(window, before["pid"].as_i64()?)?;
            let edge = |at: usize| i32::try_from(before["rect"][at].as_i64()?).ok();
            place.rcNormalPosition = RECT {
                left: edge(0)?,
                top: edge(1)?,
                right: edge(2)?,
                bottom: edge(3)?,
            };
            place.showCmd = u32::try_from(before["show"].as_u64()?).ok()?;
            set_top(window, before["top"] == true);
            (unsafe { SetWindowPlacement(window, &place) } != 0).then_some(())
        };
        if restore().is_none() {
            tracing::warn!("could not restore the handoff window placement");
        }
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
    use std::ffi::{CStr, c_char, c_void};

    type Sender = watch::Sender<Latest>;
    unsafe extern "C" {
        fn adk_capture_start(pid: i32, window: u32, sender: *mut c_void) -> *mut c_void;
        fn adk_capture_tap(handle: *mut c_void);
        fn adk_capture_stop(handle: *mut c_void);
        fn adk_display_bounds(display: *const c_char, bounds: *mut f64) -> bool;
        fn adk_app_name(pid: i32, name: *mut u8, cap: usize);
        fn adk_thumbnail(src: *const u8, len: usize, dst: *mut u8, cap: usize) -> usize;
        fn adk_guarded(
            place: *const c_char,
            body: unsafe extern "C-unwind" fn(*mut c_void),
            context: *mut c_void,
        ) -> bool;
    }

    fn guarded<T>(place: &CStr, body: impl FnOnce() -> T) -> Option<T> {
        unsafe extern "C-unwind" fn run<T, F: FnOnce() -> T>(context: *mut c_void) {
            // SAFETY: `guarded` passes its live, exclusively borrowed (body, result) pair.
            let (body, result) = unsafe { &mut *context.cast::<(Option<F>, Option<T>)>() };
            *result = body.take().map(|body| body());
        }
        fn runner<T, F: FnOnce() -> T>(
            _: &(Option<F>, Option<T>),
        ) -> unsafe extern "C-unwind" fn(*mut c_void) {
            run::<T, F>
        }
        let mut call = (Some(body), None);
        let run = runner(&call);
        // SAFETY: `call` outlives this synchronous call and `run` matches its type.
        unsafe { adk_guarded(place.as_ptr(), run, (&raw mut call).cast()) };
        call.1
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn adk_native_fault(
        place: *const c_char,
        name: *const c_char,
        reason: *const c_char,
    ) {
        let text = |raw: *const c_char| {
            // SAFETY: the native guard passes null or a NUL-terminated string.
            (!raw.is_null()).then(|| unsafe { CStr::from_ptr(raw) }.to_string_lossy())
        };
        tracing::error!(
            place = text(place).as_deref().unwrap_or_default(),
            name = text(name).as_deref().unwrap_or("unknown"),
            reason = text(reason).as_deref().unwrap_or_default(),
            "macOS screen call raised an exception"
        );
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C-unwind" {
        fn CGGetOnlineDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsWide(id: u32) -> usize;
        fn CGDisplayPixelsHigh(id: u32) -> usize;
        fn CGDisplayMirrorsDisplay(id: u32) -> u32;
        fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
        fn CGConfigureDisplayMirrorOfDisplay(config: *mut c_void, id: u32, main: u32) -> i32;
        fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    }
    const CONFIGURE_FOR_SESSION: u32 = 1;

    fn online() -> Vec<u32> {
        let (mut ids, mut count) = ([0; 32], 0);
        let failed = unsafe { CGGetOnlineDisplayList(32, ids.as_mut_ptr(), &mut count) } != 0;
        ids[..if failed { 0 } else { count as usize }].to_vec()
    }

    fn screens() -> Value {
        let mirrors: Vec<_> = online()
            .into_iter()
            .map(|id| (id, unsafe { CGDisplayMirrorsDisplay(id) }))
            .filter(|(_, main)| *main != 0)
            .collect();
        let main = unsafe { CGMainDisplayID() };
        let size = unsafe { (CGDisplayPixelsWide(main), CGDisplayPixelsHigh(main)) };
        serde_json::json!({"main":main,"size":size,"mirrors":mirrors})
    }

    fn remirror(saved: &Value) -> bool {
        let pairs: Vec<(u32, u32)> =
            serde_json::from_value(saved["mirrors"].clone()).unwrap_or_default();
        let online = online();
        let broken: Vec<_> = pairs
            .into_iter()
            .filter(|(id, main)| online.contains(id) && online.contains(main))
            .filter(|(id, main)| unsafe { CGDisplayMirrorsDisplay(*id) } != *main)
            .collect();
        if broken.is_empty() {
            return true;
        }
        let mut config = std::ptr::null_mut();
        unsafe {
            if CGBeginDisplayConfiguration(&mut config) != 0 {
                return false;
            }
            if broken
                .iter()
                .any(|(id, main)| CGConfigureDisplayMirrorOfDisplay(config, *id, *main) != 0)
            {
                CGCancelDisplayConfiguration(config);
                return false;
            }
            CGCompleteDisplayConfiguration(config, CONFIGURE_FOR_SESSION) == 0
        }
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

        fn display_bounds(&self, id: &str) -> Option<Value> {
            let id = std::ffi::CString::new(id).ok()?;
            let mut bounds = [0.0; 4];
            // SAFETY: `id` is NUL-terminated and `bounds` holds the four values written.
            let found = unsafe { adk_display_bounds(id.as_ptr(), bounds.as_mut_ptr()) };
            let [x, y, width, height] = bounds;
            found.then(|| serde_json::json!({"x":x,"y":y,"width":width,"height":height}))
        }

        fn screens(&self) -> Value {
            guarded(c"screens", screens).unwrap_or_default()
        }

        fn remirror(&self, saved: &Value) -> bool {
            guarded(c"remirror", || remirror(saved)).unwrap_or(false)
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
            Capture::start(pid, window).await
        }
    }

    impl Capture {
        async fn start(pid: i32, window: u32) -> Result<Self, HandoffError> {
            let mut capture = Capture::new();
            let mut ready = capture.frames.subscribe();
            let sender = Box::into_raw(Box::new(capture.frames.clone()));
            let handle = unsafe { adk_capture_start(pid, window, sender.cast()) } as usize;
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
    display: Option<u32>,
    target: u64,
) -> Option<Value> {
    unsafe extern "C" {
        fn adk_window_list(
            terminal: bool,
            titles: bool,
            display: u32,
            target: u64,
        ) -> *mut libc::c_char;
    }
    let raw = unsafe { adk_window_list(terminal, titles, display.unwrap_or_default(), target) };
    if raw.is_null() {
        return None;
    }
    let result = serde_json::from_slice(unsafe { std::ffi::CStr::from_ptr(raw) }.to_bytes());
    unsafe { libc::free(raw.cast()) };
    result.ok()
}
