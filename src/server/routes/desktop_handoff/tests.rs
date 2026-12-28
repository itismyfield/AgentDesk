use super::*;
use capture::{Capture, Frame, adk_capture_pixels};

#[test]
fn handoff_done_requires_exact_acknowledgement_and_marks_unknown_delivery() {
    let channel = json!("1016005");
    let classify = |status, reply: &Value, channel: &Value| {
        resume_status((status, Json(reply.clone())), channel)
    };
    let ok = json!({"ok":true,"delivery":"queued","channel_id":channel});
    assert_eq!(classify(StatusCode::OK, &ok, &channel).0, "delivered");
    for (status, body) in [
        (
            StatusCode::OK,
            json!({"ok":true,"delivery":"unconfirmed","channel_id":channel}),
        ),
        (
            StatusCode::OK,
            json!({"ok":true,"delivery":"started","channel_id":"1016006"}),
        ),
        (StatusCode::ACCEPTED, json!({"error":"admission_pending"})),
        (
            StatusCode::BAD_GATEWAY,
            json!({"code":"session_forward_failed","may_have_delivered":true}),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"admission_settlement_failed"}),
        ),
    ] {
        assert_eq!(classify(status, &body, &channel).0, "unconfirmed");
    }
    let refused = json!({"code":"session_forward_failed","may_have_delivered":false});
    assert_eq!(
        classify(StatusCode::BAD_GATEWAY, &refused, &channel).0,
        "failed"
    );
}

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
    use capture::CaptureBackend;
    use std::sync::Mutex;
    use tokio::sync::watch;

    type Publisher = watch::Sender<Result<Frame, HandoffError>>;

    #[derive(Default, Clone)]
    pub struct Fake {
        publisher: Arc<Mutex<Option<Publisher>>>,
        browser: bool,
        after: Option<(PathBuf, Value)>,
        repaint: bool,
    }

    impl Fake {
        pub fn window(browser: bool, path: PathBuf, after: Value, repaint: bool) -> Self {
            Self {
                browser,
                after: Some((path, after)),
                repaint,
                ..Self::default()
            }
        }

        pub fn router(&self, state: AppState, driver: PathBuf) -> ApiRouter {
            let root = driver.parent().map(FsPath::to_path_buf);
            router_with_capture(state, driver, Arc::new(self.clone()), root, None)
        }

        pub fn resize(&self, width: u32) {
            capture::publish(
                self.publisher.lock().unwrap().as_ref().unwrap(),
                Ok(Frame {
                    jpeg: vec![0xff, 0xd8, width as u8, 0xff, 0xd9].into(),
                    native: (width, width / 2),
                }),
            );
        }
    }

    #[async_trait::async_trait]
    impl CaptureBackend for Fake {
        async fn window_info(&self, _: i32) -> Result<(String, bool), HandoffError> {
            Ok(("ExampleApp".into(), self.browser))
        }

        fn thumbnail(&self, frame: Frame) -> Option<Vec<u8>> {
            if let Some((path, after)) = &self.after {
                std::fs::write(path, after.to_string()).unwrap();
            }
            if self.repaint {
                self.resize(4);
            }
            Some(frame.jpeg.to_vec())
        }

        async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError> {
            assert_eq!((pid, window), (41, 93));
            if let Some((path, _)) = &self.after {
                std::fs::write(path.with_extension("sharing"), []).unwrap();
            }
            let capture = Capture::new();
            *self.publisher.lock().unwrap() = Some(capture.frames.clone());
            self.resize(3);
            Ok(capture)
        }
    }
}
