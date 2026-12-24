use super::*;
use capture::{Capture, Frame, adk_capture_pixels};

fn drag(ms: u64) -> Input {
    Input::Drag {
        start_x: 0.2,
        start_y: 0.5,
        end_x: 0.8,
        end_y: 0.5,
        duration_ms: ms,
    }
}

#[test]
fn native_retina_drag_and_resize() {
    for (factor, scale, width, height) in [
        (2., 0.64, 2000, 1000),
        (1., 0.64, 1000, 500),
        (2., 1., 1280, 640),
        (1., 1., 640, 320),
    ] {
        let size = (
            adk_capture_pixels(640., factor, scale),
            adk_capture_pixels(320., factor, scale),
        );
        assert_eq!(size, (width, height));
        let (name, args) = drag(175).command(size).unwrap();
        assert_eq!(name, "drag");
        assert_eq!(
            args,
            json!({"from_x": width / 5, "from_y": height / 2,
            "to_x": width * 4 / 5, "to_y": height / 2, "duration_ms": 175, "steps": 20})
        );
    }
    assert_eq!(adk_capture_pixels(640., 2., 0.), 0);
    let resized = (
        adk_capture_pixels(800., 1., 1.),
        adk_capture_pixels(600., 1., 1.),
    );
    assert_eq!(drag(0).command(resized).unwrap().1["duration_ms"], 50);
    let long = drag(60_000).command(resized).unwrap().1;
    assert_eq!(
        (&long["duration_ms"], &long["steps"]),
        (&json!(10_000), &json!(200))
    );
    assert_eq!(drag(100).command(resized).unwrap().1["to_x"], 640);
    assert!(Input::Click { u: -0.01, v: 0. }.command(resized).is_err());
}

#[test]
fn tap_skips_post_action_wait_without_accepting_a_target_override() {
    let body = json!({"u": 0.5, "v": 1.0});
    let input: Input = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(
        input.command((800, 1344)).unwrap(),
        (
            "click",
            json!({"x": 400, "y": 1343, "post_action_wait": "none"})
        )
    );
    for (field, value) in [
        ("pid", json!(42)),
        ("window_id", json!(94)),
        ("session", json!("other")),
        ("delivery_mode", json!("foreground")),
    ] {
        let mut redirected = body.clone();
        redirected[field] = value;
        assert!(serde_json::from_value::<Input>(redirected).is_err());
    }
}

#[test]
fn slow_reader_keeps_only_latest_of_thirty_frames() {
    let capture = Capture::new();
    let mut slow = capture.frames.subscribe();
    for i in 1..=30 {
        let _ = capture.frames.send_replace(Ok(Frame {
            jpeg: vec![i].into(),
            native: (u32::from(i), 1),
        }));
    }
    let latest = slow.borrow_and_update().clone().unwrap();
    assert_eq!(latest.jpeg.as_ref(), &[30]);
    assert_eq!(latest.native, (30, 1));
    assert!(!slow.has_changed().unwrap());
    drop(capture);
    assert!(matches!(*slow.borrow(), Err(HandoffError::Closed)));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn first_window_capture_in_a_windowless_process_does_not_abort() {
    let script = r#"ObjC.import("CoreGraphics");
        ObjC.bindFunction("CFMakeCollectable", ["id", ["void *"]]);
        ObjC.deepUnwrap($.CFMakeCollectable($.CGWindowListCopyWindowInfo(17, 0)))
            .filter(w => w.kCGWindowLayer == 0)
            .map(w => w.kCGWindowOwnerPID + " " + w.kCGWindowNumber).join("\n")"#;
    let listed = std::process::Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", script])
        .output()
        .unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    let Some((pid, window)) = listed.lines().next().and_then(|row| row.split_once(' ')) else {
        eprintln!("SKIP: no window to capture");
        return;
    };
    let result = capture::CaptureBackend::check_window(
        &capture::ScreenCaptureKit,
        pid.parse().unwrap(),
        window.trim().parse().unwrap(),
    )
    .await;
    eprintln!("capture result: {:?}", result.as_ref().map(|_| ()).err());
    assert!(matches!(
        result,
        Ok(_) | Err(HandoffError::Unavailable | HandoffError::WindowClosed)
    ));
}

#[cfg(unix)]
pub(in crate::server::routes) mod fixture {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::watch;

    type Publisher = watch::Sender<Result<Frame, HandoffError>>;

    #[derive(Default, Clone)]
    pub struct Fake(Arc<Mutex<Option<Publisher>>>);

    impl Fake {
        pub fn router(&self, state: AppState, driver: PathBuf) -> ApiRouter {
            router_with_capture(state, driver, Arc::new(self.clone()))
        }

        pub fn resize(&self, width: u32) {
            self.paint(width, width as u8);
        }

        pub fn paint(&self, width: u32, pixel: u8) {
            capture::publish(
                self.0.lock().unwrap().as_ref().unwrap(),
                Ok(Frame {
                    jpeg: vec![0xff, 0xd8, pixel, 0xff, 0xd9].into(),
                    native: (width, width / 2),
                }),
            );
        }
    }

    #[async_trait::async_trait]
    impl capture::CaptureBackend for Fake {
        async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError> {
            assert_eq!((pid, window), (41, 93));
            let capture = Capture::new();
            *self.0.lock().unwrap() = Some(capture.frames.clone());
            self.resize(3);
            Ok(capture)
        }
    }
}
