use super::error::HandoffError;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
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
pub(super) type Inspection = Result<(), &'static str>;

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

    pub async fn preview(
        &self,
        backend: &dyn CaptureBackend,
        pid: i32,
        window: u64,
        hide: bool,
    ) -> Result<(String, Option<Vec<u8>>), HandoffError> {
        let mut frames = self.frames.subscribe();
        let mut frame = frames.borrow_and_update().clone()?;
        let mut retries = 2;
        loop {
            let (app, inspection) = backend.inspect(pid, window).await;
            let reason = if hide {
                "no_thumbnail"
            } else if let Err(reason) = inspection {
                reason
            } else if matches!(frames.has_changed(), Ok(false)) {
                if let Some(bytes) = backend.thumbnail(frame) {
                    return Ok((app, Some(bytes)));
                }
                "encoding_failed"
            } else if retries == 0 {
                "frame_changed"
            } else if let Ok(next) = frames.borrow_and_update().clone() {
                frame = next;
                retries -= 1;
                continue;
            } else {
                "frame_unavailable"
            };
            tracing::info!(reason, "handoff thumbnail omitted");
            return Ok((app, None));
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
    async fn inspect(&self, _pid: i32, _window: u64) -> (String, Inspection) {
        ("앱".into(), Err("inspection_unavailable"))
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
        fn adk_capture_start(pid: i32, window: u32, sender: *mut c_void) -> *mut c_void;
        fn adk_capture_tap(handle: *mut c_void);
        fn adk_capture_stop(handle: *mut c_void);
        fn adk_window_info(pid: i32, window: u32, name: *mut u8, cap: usize) -> i32;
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
        async fn inspect(&self, pid: i32, window: u64) -> (String, Inspection) {
            tokio::task::spawn_blocking(move || {
                let mut name = [0u8; 256];
                let result =
                    unsafe { adk_window_info(pid, window as u32, name.as_mut_ptr(), name.len()) };
                let app = std::ffi::CStr::from_bytes_until_nul(&name)
                    .ok()
                    .and_then(|n| n.to_str().ok())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("앱");
                let inspection = match result {
                    0 => Ok(()),
                    1 => Err("password_field"),
                    -1 => Err("accessibility_denied"),
                    -2 => Err("window_api_unavailable"),
                    -3 => Err("application_unavailable"),
                    -4 => Err("window_list_failed"),
                    -5 => Err("window_id_failed"),
                    -6 => Err("window_not_found"),
                    -7 => Err("deadline_exceeded"),
                    -8 => Err("application_unresponsive"),
                    -9 => Err("depth_limit"),
                    -10 => Err("role_unreadable"),
                    -11 => Err("subrole_unreadable"),
                    -12 => Err("children_unreadable"),
                    -13 => Err("empty_web_area"),
                    -14 => Err("empty_window"),
                    _ => Err("inspection_failed"),
                };
                (app.to_owned(), inspection)
            })
            .await
            .unwrap_or_else(|_| ("앱".into(), Err("inspection_task_failed")))
        }

        fn thumbnail(&self, frame: Frame) -> Option<Vec<u8>> {
            let mut bytes = vec![0; 256 * 1024];
            let len = unsafe {
                adk_thumbnail(
                    frame.jpeg.as_ptr(),
                    frame.jpeg.len(),
                    bytes.as_mut_ptr(),
                    bytes.len(),
                )
            };
            bytes.truncate(len);
            (len != 0).then_some(bytes)
        }

        async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError> {
            let window = u32::try_from(window).map_err(|_| HandoffError::BadRequest)?;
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
