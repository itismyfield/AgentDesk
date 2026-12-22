use super::error::HandoffError;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};

const PING_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct Frame {
    pub jpeg: Bytes,
    pub native: (u32, u32),
}

type Latest = Result<Frame, HandoffError>;

#[cfg(any(target_os = "macos", test))]
pub(super) fn publish(sender: &watch::Sender<Latest>, next: Latest) {
    sender.send_if_modified(|slot| {
        if matches!(slot, Err(HandoffError::Closed | HandoffError::WindowClosed)) {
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
    mut frames: watch::Receiver<Latest>,
    displayed: watch::Sender<(u32, u32)>,
    mut replaced: oneshot::Receiver<()>,
) {
    frames.mark_changed();
    let mut pings = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut answered = true;
    loop {
        tokio::select! {
            _ = &mut replaced => break,
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                    answered = true;
                    continue;
                }
                _ => break,
            },
            _ = pings.tick() => {
                if !std::mem::take(&mut answered)
                    || !matches!(
                        timeout(Duration::from_secs(3), socket.send(Message::Ping(Bytes::new()))).await,
                        Ok(Ok(()))
                    )
                {
                    break;
                }
                continue;
            }
            _ = frames.changed() => {}
        }
        let latest = frames.borrow_and_update().clone();
        let (message, size) = match latest {
            Ok(frame) => (Message::Binary(frame.jpeg), Some(frame.native)),
            Err(reason) => {
                let code = if matches!(reason, HandoffError::WindowClosed) {
                    4002
                } else {
                    4001
                };
                (
                    Message::Close(Some(CloseFrame {
                        code,
                        reason: "".into(),
                    })),
                    None,
                )
            }
        };
        tokio::select! {
            biased;
            _ = &mut replaced => break,
            sent = timeout(Duration::from_secs(3), socket.send(message)) => {
                if !matches!(sent, Ok(Ok(()))) {
                    break;
                }
            }
        }
        let Some(size) = size else { break };
        displayed.send_replace(size);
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
        fn adk_capture_stop(handle: *mut c_void);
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
