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

#[cfg(target_os = "macos")]
#[test]
fn native_exception_fails_the_window_list_without_aborting() {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    type Object = *mut c_void;
    type Text = unsafe extern "C-unwind" fn(Object, Object, *const c_char) -> Object;
    type Build = unsafe extern "C-unwind" fn(Object, Object, Object, Object, Object) -> Object;
    #[link(name = "objc")]
    unsafe extern "C-unwind" {
        fn objc_getClass(name: *const c_char) -> Object;
        fn sel_registerName(name: *const c_char) -> Object;
        fn class_getClassMethod(class: Object, name: Object) -> Object;
        fn method_setImplementation(method: Object, code: *const c_void) -> *const c_void;
        fn objc_exception_throw(exception: Object) -> !;
        fn objc_msgSend();
    }
    static RAISED: AtomicBool = AtomicBool::new(false);
    fn class(name: &CStr) -> Object {
        unsafe { objc_getClass(name.as_ptr()) }
    }
    fn selector(name: &CStr) -> Object {
        unsafe { sel_registerName(name.as_ptr()) }
    }
    unsafe extern "C-unwind" fn raise(_: Object, _: Object, _: Object, _: usize, _: Object) {
        RAISED.store(true, Ordering::SeqCst);
        unsafe {
            let text: Text = std::mem::transmute(objc_msgSend as *const ());
            let build: Build = std::mem::transmute(objc_msgSend as *const ());
            let make = |value: &CStr| {
                text(
                    class(c"NSString"),
                    selector(c"stringWithUTF8String:"),
                    value.as_ptr(),
                )
            };
            objc_exception_throw(build(
                class(c"NSException"),
                selector(c"exceptionWithName:reason:userInfo:"),
                make(c"HandoffFixture"),
                make(c"window list fixture"),
                std::ptr::null_mut(),
            ))
        }
    }
    let encoder = unsafe {
        class_getClassMethod(
            class(c"NSJSONSerialization"),
            selector(c"dataWithJSONObject:options:error:"),
        )
    };
    let original = unsafe { method_setImplementation(encoder, raise as *const c_void) };
    let failed = capture::window_list(false, false, None, 0);
    unsafe { method_setImplementation(encoder, original) };
    assert!(RAISED.load(Ordering::SeqCst));
    assert!(failed.is_none());
    assert!(capture::window_list(false, false, None, 0).is_some());
}

#[cfg(target_os = "macos")]
#[test]
fn windows_without_a_position_are_left_out_of_the_layout() {
    use std::{ffi::c_void, ptr};
    unsafe extern "C" {
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, len: isize) -> *const c_void;
        fn CFPropertyListCreateWithData(
            allocator: *const c_void,
            data: *const c_void,
            options: usize,
            format: *mut isize,
            error: *mut *const c_void,
        ) -> *const c_void;
        fn CFRelease(value: *const c_void);
        fn adk_window_json(
            list: *const c_void,
            terminal: bool,
            titles: bool,
            display: u32,
            target: u64,
        ) -> *mut libc::c_char;
    }
    let row = |id: u32, x: &str, size: u32| {
        format!(
            "<dict><key>kCGWindowLayer</key><integer>0</integer>\
             <key>kCGWindowNumber</key><integer>{id}</integer>\
             <key>kCGWindowOwnerPID</key><integer>9</integer>\
             <key>kCGWindowBounds</key><dict><key>X</key><real>{x}</real>\
             <key>Y</key><real>{x}</real><key>Width</key><real>{size}</real>\
             <key>Height</key><real>{size}</real></dict></dict>"
        )
    };
    let plist = format!(
        "<plist version=\"1.0\"><array>{}{}</array></plist>",
        row(7, "inf", 0),
        row(8, "40", 500)
    );
    let layout: Value = unsafe {
        let data = CFDataCreate(ptr::null(), plist.as_ptr(), plist.len() as isize);
        let list =
            CFPropertyListCreateWithData(ptr::null(), data, 0, ptr::null_mut(), ptr::null_mut());
        assert!(!list.is_null());
        let raw = adk_window_json(list, false, false, 0, 8);
        assert!(!raw.is_null());
        let layout = serde_json::from_slice(std::ffi::CStr::from_ptr(raw).to_bytes()).unwrap();
        libc::free(raw.cast());
        CFRelease(list);
        CFRelease(data);
        layout
    };
    assert!(layout["7"].is_null());
    assert_eq!(
        layout["8"],
        json!({"pid":9,"window_id":8,"x":40,"y":40,"width":500,"height":500})
    );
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
        pub no_picture: bool,
        windows: bool,
        pub name: Option<&'static str>,
        pub status_code: Option<StatusCode>,
        monitor: Option<PathBuf>,
        pub display_reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Fake {
        pub fn mac(root: &FsPath) -> Self {
            Self {
                windows: false,
                monitor: Some(root.join("virtual")),
                ..Self::windows()
            }
        }

        pub fn windows() -> Self {
            Self {
                windows: true,
                name: Some("node-a.tail1234.ts.net"),
                status_code: Some(StatusCode::OK),
                ..Self::default()
            }
        }

        pub fn picture(available: bool) -> Self {
            Self {
                no_picture: !available,
                name: Some("node-a.tail1234.ts.net"),
                ..Self::default()
            }
        }

        pub fn router(&self, state: AppState, driver: PathBuf) -> ApiRouter {
            let root = driver.parent().map(FsPath::to_path_buf);
            let tool = driver.with_file_name("tailremote");
            router_with_capture(state, driver, tool, Arc::new(self.clone()), root, None)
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
        fn macos(&self) -> bool {
            !self.windows
        }
        fn placement(&self, window: u64, pid: i64) -> Option<Value> {
            Some(json!({"window_id":window,"pid":pid}))
        }
        fn pin(&self, _: u64) -> bool {
            self.windows
        }
        async fn virtual_screen(&self) -> Option<u32> {
            let path = self.monitor.as_ref()?;
            path.exists().then(|| {
                std::fs::read_to_string(path.with_file_name("added"))
                    .unwrap_or_default()
                    .lines()
                    .count() as u32
            })
        }
        fn layout(&self, id: Option<u32>, target: u64) -> Result<Value, HandoffError> {
            let path = self.monitor.as_ref().unwrap();
            if path.with_file_name("unlisted").exists() {
                return Err(HandoffError::Unavailable);
            }
            if path.with_file_name("hidden").exists() {
                return Ok(json!({}));
            }
            assert_eq!(target, 93);
            let mut frames =
                json!({"93":{"pid":41,"window_id":93,"x":4,"y":8,"width":500,"height":300}});
            if let Ok(frame) = std::fs::read(path.with_file_name("frame")) {
                frames["93"] = serde_json::from_slice(&frame).unwrap();
            }
            if let Ok(extra) = std::fs::read(path.with_file_name("extra-frames"))
                && let Ok(map) = serde_json::from_slice::<serde_json::Map<String, Value>>(&extra)
            {
                for (wid, frame) in map {
                    frames[wid] = frame;
                }
            }
            if let Ok(height) = std::fs::read_to_string(path.with_file_name("neighbor")) {
                let height: u32 = height.parse().unwrap();
                let shown = if path.exists() {
                    height.min(973)
                } else {
                    height
                };
                frames["94"] =
                    json!({"pid":42,"window_id":94,"x":600,"y":31,"width":540,"height":shown});
            }
            frames["main"] = json!({"x":0,"y":0,"width":1200,"height":800});
            if let Some(id) = id {
                assert_eq!(
                    id as usize,
                    std::fs::read_to_string(path.with_file_name("added"))
                        .unwrap_or_default()
                        .lines()
                        .count()
                );
                assert!(path.exists());
                let [width, height] = std::fs::read(path.with_file_name("resolution"))
                    .map(|bytes| serde_json::from_slice::<[u32; 2]>(&bytes).unwrap())
                    .unwrap_or([720, 960]);
                frames["display"] = json!({"x":1200,"y":0,"width":width,"height":height});
                self.display_reads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                frames["present"] = json!(frames["93"]["x"] == 1200);
                frames["other"] = json!(path.with_file_name("other").exists());
            }
            Ok(frames)
        }
        fn display_bounds(&self, id: &str) -> Option<Value> {
            let x = match id {
                "side" => 1200,
                "far" => 2200,
                _ => return None,
            };
            Some(json!({"x":x,"y":0,"width":1000,"height":800}))
        }
        async fn status(&self, url: &str) -> Option<reqwest::Response> {
            let code = self.status_code?;
            assert_eq!(url, "https://node-a.tail1234.ts.net:7443/api/status");
            let body = if let Some(path) = &self.monitor {
                let mut screens =
                    vec![json!({"id":"00000000-0000-4000-8000-000000000002","primary":true})];
                if path.exists() {
                    let id = std::fs::read_to_string(path.with_file_name("display-id"))
                        .unwrap_or_else(|_| "virtual".into());
                    screens.push(json!({"id":id,"name":"TailRemote Display",
                        "pixelWidth":720,"pixelHeight":960,"virtual":true,"primary":false}));
                }
                if path.with_file_name("second").exists() {
                    for id in ["far", "side"] {
                        screens.push(json!({"id":id,"name":"Monitor","primary":false}));
                    }
                }
                if path.with_file_name("empty").exists() {
                    json!({})
                } else {
                    json!({"displays":screens})
                }
            } else {
                json!({"displays":[
                    {"id":"DISPLAY5","primary":true,"pixelWidth":1200,"pixelHeight":800},
                    {"id":"DISPLAY1","primary":false}
                ]})
            };
            Some(
                axum::http::Response::builder()
                    .status(code)
                    .body(body.to_string())
                    .unwrap()
                    .into(),
            )
        }
        async fn app_name(&self, _: i32) -> Result<String, HandoffError> {
            Ok("ExampleApp".into())
        }

        async fn tailnet_name(&self) -> Option<String> {
            self.name.map(str::to_owned)
        }

        fn thumbnail(&self, frame: Frame) -> Option<Vec<u8>> {
            (!self.no_picture).then(|| frame.jpeg.to_vec())
        }

        async fn check_window(&self, pid: i32, window: u64) -> Result<Capture, HandoffError> {
            assert_eq!((pid, window), (41, 93));
            let capture = Capture::new();
            *self.publisher.lock().unwrap() = Some(capture.frames.clone());
            self.resize(3);
            Ok(capture)
        }
    }
}

#[cfg(unix)]
mod ego_spaces {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const DRIVER: &str = r#"#!/usr/bin/env python3
import json, struct, sys, zlib
from pathlib import Path
root = Path(__file__).parent
mode = (root / "mode").read_text()
tool, args = sys.argv[2], json.load(sys.stdin)
state = root / "state"
page = state.read_text() if state.exists() else "other"
result = {}
if tool == "list_windows":
    result = {"windows":[{"pid":41,"window_id":93,"is_on_screen":True}]}
elif tool == "bring_to_front":
    result = {"code":"security_prompt_protected"} if mode == "blocked" else {"activated":True}
elif tool == "click":
    if mode == "fg_escalate":
        if page == "other":
            if args.get("element_token") == "s00000001:5" and args.get("delivery_mode") == "background":
                assert "window_id" not in args
                (root / "ax_tried").touch()
                result = {"ok": True, "effect": "unverifiable"}
            elif (
                (root / "ax_tried").exists()
                and args.get("delivery_mode") == "foreground"
                and args.get("coordinate_space") == {"width": 100, "height": 100}
                and (args.get("x"), args.get("y")) == (15, 15)
            ):
                state.write_text("list")
                result = {"ok": True, "effect": "unverifiable"}
        elif page == "list":
            assert args.get("coordinate_space") == {"width": 100, "height": 100}
            x, y = args["x"], args["y"]
            if abs(x - 70) < 1 and abs(y - 28) < 1:
                if args.get("delivery_mode") == "background":
                    (root / "bg_tried").touch()
                elif (root / "bg_tried").exists() and args.get("delivery_mode") == "foreground":
                    state.write_text("open")
                result = {"ok": True, "effect": "unverifiable"}
    elif mode == "ellipsis":
        assert args.get("coordinate_space") == {"width": 100, "height": 100}
        x, y = args["x"], args["y"]
        if page == "other" and (x, y) == (15, 15):
            state.write_text("list")
        elif page == "list" and abs(x - 50) < 1 and abs(y - 43) < 1:
            state.write_text("open")
    else:
        x, y = args["x"], args["y"]
        if page == "other":
            initial = "below" if mode == "scroll" else "list"
            state.write_text(initial if (x,y) == (15,15) else "wrong")
        elif page == "list" and mode == "buttons" and abs(x - 70) < 1 and abs(y - 28) < 1:
            state.write_text("open")
        elif page == "list" and mode in ("hint","scroll") and 30 <= x < 70 and 50 <= y < 90 and not 58 <= y < 82:
            state.write_text("open")
elif tool == "scroll":
    assert set(args) <= {"session","pid","window_id","x","y","direction","by","amount","delivery_mode"}
    assert args["direction"] == "down" and args["by"] in ("line","page") and 1 <= args["amount"] <= 50
    assert args["window_id"] == 93 and args["pid"] == 41
    if args["delivery_mode"] == "background":
        result = {"code":"background_unavailable","effect":"refused"}
    elif args["delivery_mode"] == "foreground" and page == "below":
        state.write_text("list")
elif tool == "get_window_state":
    assert args["window_id"] == 93 and args["pid"] == 41
    rows = []
    if page == "other":
        if mode == "buttons":
            rows.append({"role":"AXButton","label":"Open Space in new window","description":"Open Space","screenshot_frame":{"x":80,"y":10,"w":10,"h":10}})
        button = {"role":"Button","label":"Spaces","description":"Open Space (Alt+S)"} if mode == "scroll" else {"role":"AXButton","label":"Open Space (⌥S)"}
        if mode == "fg_escalate":
            button["element_token"] = "s00000001:5"
        rows.append({**button,"screenshot_frame":{"x":10,"y":10,"w":10,"h":10}})
    if page in ("list","below"):
        rows.extend({"role":"AXStaticText","value":name,"screenshot_frame":{"x":20*i,"y":30,"w":18,"h":5}}
                    for i,name in enumerate(["0","1","hand-test-b","dots"]))
        if mode == "ellipsis":
            rows.append({"role":"AXStaticText","value":"duet 3 app…","screenshot_frame":{"x":40,"y":40,"w":20,"h":6}})
        if mode not in ("buttons", "fg_escalate"):
            rows.append({"role":"AXStaticText","value":"Hold ⌥ and press S repeatedly to quick-switch Spaces.","screenshot_frame":{"x":25,"y":66,"w":50,"h":8}})
    if mode == "ellipsis" and args.get("query"):
        terms = args["query"].casefold().split("|")
        rows = [r for r in rows if any(t in (r.get("value") or r.get("label") or "").casefold() for t in terms)]
    def marked(x,y):
        if page == "open":
            return y < 25
        if page != "list" or mode in ("blocked", "ellipsis"):
            return False
        if mode in ("buttons", "fg_escalate"):
            return 60 <= x < 80 and 20 <= y < 37
        return 30 <= x < 70 and 50 <= y < 90 and not 66 <= y < 74
    data = b"".join(b"\0" + b"".join(b"\xff\0\xc8" if marked(x,y) else b"\xff\xff\xff" for x in range(100)) for y in range(100))
    def chunk(kind, body):
        return struct.pack(">I",len(body)) + kind + body + struct.pack(">I",zlib.crc32(kind + body))
    Path(args["screenshot_out_file"]).write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR",struct.pack(">IIBBBBB",100,100,8,2,0,0,0)) + chunk(b"IDAT",zlib.compress(data)) + chunk(b"IEND",b""))
    result = {"pid":41,"window_id":93,"elements":rows,"screenshot_width":100,"screenshot_height":100}
print(json.dumps(result))
"#;

    async fn open_space(
        mode: &str,
        name: &str,
        others: &[&str],
    ) -> Result<Value, super::super::error::Reply> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let reply = json!({"id": 5, "fault": null, "others": others});
        let ego = format!("#!/bin/sh\necho 'adk:{reply}'\n");
        for (file, script) in [("driver", DRIVER), ("ego-browser", ego.as_str())] {
            let path = root.join(file);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(root.join("mode"), mode).unwrap();
        let cards = root.join(driver::CARDS);
        std::fs::create_dir_all(&cards).unwrap();
        let hash = "31".repeat(32);
        let target = json!({"pid":41,"window_id":93,"title":"ego lite","space":{"id":5,"name":name,"tab":"p1"}});
        std::fs::write(cards.join(&hash), format!("card\n{target}")).unwrap();
        let desktop = Arc::new(driver::Desktop {
            driver_bin: Arc::new(root.join("driver")),
            tailremote: root.join("tailremote"),
            creation_root: Some(root.to_owned()),
            backend: Arc::new(fixture::Fake::windows()),
            cards: Default::default(),
            opening: Default::default(),
        });
        desktop
            .open(
                &hash,
                tokio::time::Instant::now() + std::time::Duration::from_secs(27),
                &mut driver::CardOpens::default(),
            )
            .await
    }

    async fn open(mode: &str) -> Result<Value, super::super::error::Reply> {
        open_space(mode, "fifth", &["0", "1", "hand-test-b", "dots"]).await
    }

    #[tokio::test]
    async fn space_list_wins_over_new_window() {
        assert!(open("buttons").await.unwrap()["url"].is_string());
    }

    #[tokio::test]
    async fn unconfirmed_fifth_space_refuses_link() {
        let (_, Json(body)) = open("blocked").await.unwrap_err();
        assert_eq!(body["error"], "screen_failed");
        assert!(body.get("url").is_none());
    }

    #[tokio::test]
    async fn offscreen_space_opens_after_background_scroll_refusal() {
        assert!(open("scroll").await.unwrap()["url"].is_string());
    }

    #[tokio::test]
    async fn fifth_space_opens_around_hint() {
        assert!(open("hint").await.unwrap()["url"].is_string());
    }

    #[tokio::test]
    async fn background_no_op_escalates_to_foreground_with_coordinate_space() {
        assert!(open("fg_escalate").await.unwrap()["url"].is_string());
    }

    #[tokio::test]
    async fn truncated_space_name_opens_only_when_prefix_is_unambiguous() {
        let (unique, ambiguous) = tokio::join!(
            open_space(
                "ellipsis",
                "duet 3 approve",
                &["0", "1", "hand-test-b", "dots"]
            ),
            open_space("ellipsis", "duet 3 approve", &["duet 3 apply", "dots"]),
        );
        assert!(unique.unwrap()["url"].is_string());
        let (_, Json(body)) = ambiguous.unwrap_err();
        assert_eq!(body["error"], "screen_failed");
        assert!(body.get("url").is_none());
    }
}

#[cfg(unix)]
mod window_follow {
    use super::*;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use std::os::unix::fs::PermissionsExt;

    const FOLLOW_DRIVER: &str = r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

root = Path(__file__).parent
tool, args = sys.argv[2], json.load(sys.stdin)
with (root / "driver.log").open("a") as log:
    log.write(json.dumps([tool, args]) + "\n")

def atomic_write(path, data):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data))
    os.replace(tmp, path)

windows_file = root / "windows.json"
windows = json.loads(windows_file.read_text()) if windows_file.exists() else []
extra_file = root / "extra-frames"
extra = json.loads(extra_file.read_text()) if extra_file.exists() else {}
frame_file = root / "frame"
main_frame = json.loads(frame_file.read_text()) if frame_file.exists() else None

if tool == "list_windows":
    for w in windows:
        wid = w.get("window_id")
        if wid == 93 and main_frame:
            w["bounds"] = {k: main_frame[k] for k in ("x", "y", "width", "height")}
        elif str(wid) in extra:
            f = extra[str(wid)]
            w["bounds"] = {k: f[k] for k in ("x", "y", "width", "height")}
    print(json.dumps({"windows": windows}))
elif tool == "set_window_frame":
    wid = args["window_id"]
    if wid == 206:
        print(json.dumps({"code": "security_prompt_protected", "effect": "refused"}))
        sys.exit(1)
    frame = {k: v for k, v in args.items() if k != "session"}
    if wid == 93:
        atomic_write(frame_file, frame)
    else:
        extra[str(wid)] = frame
        atomic_write(extra_file, extra)
    print(json.dumps({"ok": True, "effect": "confirmed"}))
elif tool == "bring_to_front":
    wid = args["window_id"]
    if wid == 206:
        print(json.dumps({"code": "security_prompt_protected", "effect": "refused"}))
        sys.exit(1)
    (root / "foreground").write_text(str(wid))
    print(json.dumps({"activated": True, "landed_on_target": True}))
else:
    print(json.dumps({"ok": True, "effect": "confirmed"}))
"#;

    const FOLLOW_TAILREMOTE: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$1 $2" in
"status ") echo 'Sessions: 1';;
"display add") echo add >> added; touch virtual;;
"display remove") rm -f virtual;;
*) exit 1;;
esac
"#;

    fn write_json_atomic(path: &FsPath, tmp_name: &str, value: &Value) {
        let tmp = path.with_file_name(tmp_name);
        std::fs::write(&tmp, value.to_string()).unwrap();
        std::fs::rename(tmp, path).unwrap();
    }

    fn setup_follow_desktop(root: &FsPath, hash: &str) -> Arc<driver::Desktop> {
        for (name, script) in [("driver", FOLLOW_DRIVER), ("tailremote", FOLLOW_TAILREMOTE)] {
            let path = root.join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let cards_dir = root.join(driver::CARDS);
        std::fs::create_dir_all(&cards_dir).unwrap();
        let target_doc = json!({"pid": 41, "window_id": 93, "title": "Checkout"});
        std::fs::write(cards_dir.join(hash), format!("card\n{target_doc}")).unwrap();
        Arc::new(driver::Desktop {
            driver_bin: Arc::new(root.join("driver")),
            tailremote: root.join("tailremote"),
            creation_root: Some(root.to_owned()),
            backend: Arc::new(fixture::Fake::mac(root)),
            cards: Default::default(),
            opening: Default::default(),
        })
    }

    fn read_driver_calls(root: &FsPath) -> Vec<Value> {
        std::fs::read_to_string(root.join("driver.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn virtual_display_follows_new_windows_without_exposing_baseline_or_clicking_security_prompts()
     {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hash = "42".repeat(32);
        let desktop = setup_follow_desktop(root, &hash);

        let target_row = || {
            json!({
                "pid": 41, "window_id": 93, "title": "Checkout",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 4, "y": 8, "width": 500, "height": 300},
                "is_on_screen": true, "layer": 0, "z_index": 10
            })
        };
        let baseline_same_app = |z: i64| {
            json!({
                "pid": 41, "window_id": 199, "title": "Existing Personal Tab",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 40, "y": 60, "width": 480, "height": 340},
                "is_on_screen": true, "layer": 0, "z_index": z
            })
        };
        let baseline_row = |z: i64| {
            json!({
                "pid": 55, "window_id": 200, "title": "Private Mail",
                "bounds": {"x": 600, "y": 40, "width": 500, "height": 400},
                "is_on_screen": true, "layer": 0, "z_index": z
            })
        };
        let auth_prompt_row = || {
            json!({
                "pid": 99, "window_id": 205, "title": "Touch ID",
                "process_name": "CoreAuthA",
                "bundle_id": "com.apple.LocalAuthentication.UICore",
                "bounds": {"x": 300, "y": 200, "width": 320, "height": 180},
                "is_on_screen": true, "layer": 8, "z_index": 120
            })
        };
        let protected_row = || {
            json!({
                "pid": 41, "window_id": 206, "title": "Permission",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 280, "y": 180, "width": 340, "height": 200},
                "is_on_screen": true, "layer": 0, "z_index": 110
            })
        };
        let same_app_security_prompt = || {
            json!({
                "pid": 41, "window_id": 211, "title": "System Alert",
                "kind": "security_prompt",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 260, "y": 160, "width": 320, "height": 180},
                "is_on_screen": true, "layer": 8, "z_index": 115
            })
        };
        let set_windows = |rows: Value| {
            write_json_atomic(&root.join("windows.json"), "windows.json.tmp", &rows);
        };
        let extra_frames = || -> Value {
            std::fs::read(root.join("extra-frames"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| json!({}))
        };
        let ledger = || -> Value {
            serde_json::from_slice(&std::fs::read(root.join("handoff-display")).unwrap()).unwrap()
        };
        let foreground = || std::fs::read_to_string(root.join("foreground")).unwrap_or_default();

        std::fs::write(
            root.join("extra-frames"),
            json!({
                "199": {"pid": 41, "window_id": 199, "x": 40, "y": 60, "width": 480, "height": 340},
                "200": {"pid": 55, "window_id": 200, "x": 600, "y": 40, "width": 500, "height": 400}
            })
            .to_string(),
        )
        .unwrap();
        set_windows(json!([target_row(), baseline_same_app(4), baseline_row(5)]));

        let opened = {
            let mut cards = desktop.cards.lock().await;
            desktop
                .open(
                    &hash,
                    tokio::time::Instant::now() + std::time::Duration::from_secs(27),
                    &mut cards,
                )
                .await
                .unwrap()
        };
        assert_eq!(opened["shared"], false);
        let baseline = ledger()["baseline"].as_array().unwrap().clone();
        assert!(baseline.contains(&json!(199)));
        assert!(baseline.contains(&json!(200)));

        let popup_201 = json!({
            "pid": 41, "window_id": 201, "title": "OAuth Login",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 100, "y": 80, "width": 420, "height": 360},
            "is_on_screen": true, "layer": 0, "z_index": 80
        });
        set_windows(json!([
            target_row(),
            baseline_same_app(98),
            baseline_row(99),
            auth_prompt_row(),
            same_app_security_prompt(),
            protected_row(),
            popup_201
        ]));
        poll_within(
            async || {
                (extra_frames()["201"]["x"] == 1200 && foreground() == "201")
                    .then_some(())
                    .ok_or_else(|| "waiting for same-app popup 201".into())
            },
            WAIT_CAP,
            "follow same-app popup 201",
        )
        .await
        .unwrap();
        assert_eq!(
            ledger()["followed"]["201"],
            json!({"pid": 41, "window_id": 201, "x": 100, "y": 80, "width": 420, "height": 360})
        );
        assert!(ledger()["followed"]["206"].is_null());
        assert!(ledger()["followed"]["211"].is_null());

        set_windows(json!([
            target_row(),
            baseline_same_app(98),
            baseline_row(99),
            auth_prompt_row(),
            same_app_security_prompt(),
            protected_row()
        ]));
        poll_within(
            async || {
                (foreground() == "93")
                    .then_some(())
                    .ok_or_else(|| "waiting for target 93 restore".into())
            },
            WAIT_CAP,
            "return focus to original target 93",
        )
        .await
        .unwrap();
        assert!(ledger()["followed"]["201"].is_null());

        let popup_203 = json!({
            "pid": 41, "window_id": 203, "title": "Payment Confirm",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 140, "y": 100, "width": 400, "height": 300},
            "is_on_screen": true, "layer": 0, "z_index": 95
        });
        set_windows(json!([
            target_row(),
            baseline_same_app(98),
            baseline_row(99),
            auth_prompt_row(),
            same_app_security_prompt(),
            protected_row(),
            popup_203
        ]));
        poll_within(
            async || {
                (extra_frames()["203"]["x"] == 1200 && foreground() == "203")
                    .then_some(())
                    .ok_or_else(|| "waiting for same-app window 203".into())
            },
            WAIT_CAP,
            "follow same-app window 203 before restore",
        )
        .await
        .unwrap();

        {
            let _guard = desktop.cards.lock().await;
            desktop.restore(Some(&hash)).await.unwrap();
        }
        poll_within(
            async || {
                let count = std::fs::read_to_string(root.join("driver.log"))
                    .unwrap_or_default()
                    .matches("\"end_session\"")
                    .count();
                (count >= 2)
                    .then_some(())
                    .ok_or_else(|| format!("end_session count={count}"))
            },
            WAIT_CAP,
            "watcher exits cleanly after restore",
        )
        .await
        .unwrap();

        let restored_target: Value =
            serde_json::from_slice(&std::fs::read(root.join("frame")).unwrap()).unwrap();
        assert_eq!(
            restored_target,
            json!({"pid": 41, "window_id": 93, "x": 4, "y": 8, "width": 500, "height": 300})
        );
        assert_eq!(
            extra_frames()["203"],
            json!({"pid": 41, "window_id": 203, "x": 140, "y": 100, "width": 400, "height": 300})
        );
        assert_eq!(
            extra_frames()["199"],
            json!({"pid": 41, "window_id": 199, "x": 40, "y": 60, "width": 480, "height": 340})
        );
        assert_eq!(
            extra_frames()["200"],
            json!({"pid": 55, "window_id": 200, "x": 600, "y": 40, "width": 500, "height": 400})
        );

        let calls: Vec<Value> = std::fs::read_to_string(root.join("driver.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for call in &calls {
            let tool = call[0].as_str().unwrap();
            assert!(
                !matches!(
                    tool,
                    "click" | "drag" | "type_text" | "press_key" | "get_window_state"
                ),
                "unexpected interactive/inspection call: {call}"
            );
            if matches!(tool, "set_window_frame" | "bring_to_front") {
                assert_eq!(call[1]["pid"].as_i64(), Some(41), "foreign pid: {call}");
                let wid = call[1]["window_id"].as_u64();
                assert_ne!(wid, Some(199), "same-app baseline must never move: {call}");
                assert_ne!(wid, Some(200), "baseline window must never move: {call}");
                assert_ne!(wid, Some(205), "CoreAuthA window must never move: {call}");
                assert_ne!(wid, Some(211), "security prompt must never move: {call}");
            }
        }
        let protected_moves = calls
            .iter()
            .filter(|call| call[0] == "set_window_frame" && call[1]["window_id"] == 206)
            .count();
        assert_eq!(protected_moves, 1);
        assert!(
            !calls
                .iter()
                .any(|call| call[0] == "bring_to_front" && call[1]["window_id"] == 206)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn virtual_display_never_shares_other_app_or_unverified_new_windows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hash = "43".repeat(32);
        let desktop = setup_follow_desktop(root, &hash);

        let target_row = || {
            json!({
                "pid": 41, "window_id": 93, "title": "Checkout",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 4, "y": 8, "width": 500, "height": 300},
                "is_on_screen": true, "layer": 0, "z_index": 10
            })
        };
        let baseline_same_app = |z: i64| {
            json!({
                "pid": 41, "window_id": 199, "title": "Personal Tab",
                "bundle_id": "com.apple.Safari", "app": "Safari",
                "bounds": {"x": 40, "y": 60, "width": 480, "height": 340},
                "is_on_screen": true, "layer": 0, "z_index": z
            })
        };
        let other_app_202 = json!({
            "pid": 77, "window_id": 202, "title": "Authenticator",
            "app": "1Password", "bundle_id": "com.agilebits.onepassword7",
            "bounds": {"x": 120, "y": 90, "width": 380, "height": 320},
            "is_on_screen": true, "layer": 0, "z_index": 90
        });
        let other_app_203 = json!({
            "pid": 77, "window_id": 203, "title": "Bank App", "app": "Bank",
            "bounds": {"x": 140, "y": 100, "width": 400, "height": 300},
            "is_on_screen": true, "layer": 0, "z_index": 95
        });
        let other_pid_same_bundle_204 = json!({
            "pid": 88, "window_id": 204, "title": "Private Safari Profile",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 160, "y": 110, "width": 440, "height": 320},
            "is_on_screen": true, "layer": 0, "z_index": 98
        });
        let missing_pid_207 = json!({
            "window_id": 207, "title": "Unowned Window",
            "bounds": {"x": 180, "y": 115, "width": 360, "height": 260},
            "is_on_screen": true, "layer": 0, "z_index": 99
        });
        let mismatched_bundle_208 = json!({
            "pid": 41, "window_id": 208, "title": "Mismatched Bundle",
            "bundle_id": "com.other.Private", "app": "Private",
            "bounds": {"x": 190, "y": 118, "width": 360, "height": 260},
            "is_on_screen": true, "layer": 0, "z_index": 100
        });
        let layout_mismatch_209 = json!({
            "pid": 41, "window_id": 209, "title": "Layout PID Mismatch",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 200, "y": 120, "width": 360, "height": 240},
            "is_on_screen": true, "layer": 0, "z_index": 105
        });
        let other_app_floating_212 = json!({
            "pid": 66, "window_id": 212, "title": "Incoming Call", "app": "FaceTime",
            "bounds": {"x": 220, "y": 130, "width": 320, "height": 220},
            "is_on_screen": true, "layer": 8, "z_index": 110
        });
        let unverified_windows = |extra_row: Option<Value>| {
            let mut rows = vec![
                target_row(),
                baseline_same_app(96),
                other_app_202.clone(),
                other_app_203.clone(),
                other_pid_same_bundle_204.clone(),
                missing_pid_207.clone(),
                mismatched_bundle_208.clone(),
                layout_mismatch_209.clone(),
                other_app_floating_212.clone(),
            ];
            if let Some(row) = extra_row {
                rows.push(row);
            }
            Value::Array(rows)
        };
        let set_windows = |rows: Value| {
            write_json_atomic(&root.join("windows.json"), "windows.json.tmp", &rows);
        };
        let extra_frames = || -> Value {
            std::fs::read(root.join("extra-frames"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| json!({}))
        };
        let ledger = || -> Value {
            serde_json::from_slice(&std::fs::read(root.join("handoff-display")).unwrap()).unwrap()
        };
        let foreground = || std::fs::read_to_string(root.join("foreground")).unwrap_or_default();
        let list_windows_calls = || {
            read_driver_calls(root)
                .into_iter()
                .filter(|call| call[0] == "list_windows")
                .count()
        };

        write_json_atomic(
            &root.join("extra-frames"),
            "extra-frames.test-tmp",
            &json!({
                "199": {"pid": 41, "window_id": 199, "x": 40, "y": 60, "width": 480, "height": 340}
            }),
        );
        set_windows(json!([target_row(), baseline_same_app(5)]));

        let opened = {
            let mut cards = desktop.cards.lock().await;
            desktop
                .open(
                    &hash,
                    tokio::time::Instant::now() + std::time::Duration::from_secs(27),
                    &mut cards,
                )
                .await
                .unwrap()
        };
        assert_eq!(opened["shared"], false);

        write_json_atomic(
            &root.join("extra-frames"),
            "extra-frames.test-tmp",
            &json!({
                "199": {"pid": 41, "window_id": 199, "x": 40, "y": 60, "width": 480, "height": 340},
                "209": {"pid": 77, "window_id": 209, "x": 200, "y": 120, "width": 360, "height": 240}
            }),
        );
        set_windows(unverified_windows(None));
        let before_lists = list_windows_calls();
        poll_within(
            async || {
                (list_windows_calls() >= before_lists + 3)
                    .then_some(())
                    .ok_or_else(|| "waiting for watcher ticks with unverified windows".into())
            },
            WAIT_CAP,
            "watcher ignores unverified and other-app windows",
        )
        .await
        .unwrap();
        assert_eq!(foreground(), "93");
        assert!(
            ledger()["followed"]
                .as_object()
                .is_none_or(|map| map.is_empty())
        );
        for wid in ["202", "203", "204", "207", "208", "212"] {
            assert!(extra_frames()[wid].is_null(), "window {wid} moved");
        }
        assert_eq!(extra_frames()["209"]["x"], 200);
        assert_eq!(extra_frames()["199"]["x"], 40);

        let verified_popup_210 = json!({
            "pid": 41, "window_id": 210, "title": "Verified Checkout Popup",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 110, "y": 90, "width": 420, "height": 340},
            "is_on_screen": true, "layer": 0, "z_index": 50
        });
        set_windows(unverified_windows(Some(verified_popup_210)));
        poll_within(
            async || {
                (extra_frames()["210"]["x"] == 1200 && foreground() == "210")
                    .then_some(())
                    .ok_or_else(|| "waiting for verified same-app popup 210".into())
            },
            WAIT_CAP,
            "follow verified same-app popup 210 over higher-z other-app windows",
        )
        .await
        .unwrap();
        assert_eq!(
            ledger()["followed"],
            json!({
                "210": {"pid": 41, "window_id": 210, "x": 110, "y": 90, "width": 420, "height": 340}
            })
        );

        set_windows(unverified_windows(None));
        poll_within(
            async || {
                (foreground() == "93")
                    .then_some(())
                    .ok_or_else(|| "waiting for target 93 focus restore".into())
            },
            WAIT_CAP,
            "return focus to target 93 while other-app windows remain open",
        )
        .await
        .unwrap();
        assert!(
            ledger()["followed"]
                .as_object()
                .is_none_or(|map| map.is_empty())
        );

        let orphan_same_pid_213 = json!({
            "pid": 41, "window_id": 213, "title": "Orphan Without Target Row",
            "bundle_id": "com.apple.Safari", "app": "Safari",
            "bounds": {"x": 150, "y": 120, "width": 400, "height": 300},
            "is_on_screen": true, "layer": 0, "z_index": 80
        });
        set_windows(json!([other_app_202.clone(), orphan_same_pid_213]));
        let before_orphan_lists = list_windows_calls();
        poll_within(
            async || {
                (list_windows_calls() >= before_orphan_lists + 3)
                    .then_some(())
                    .ok_or_else(|| "waiting for watcher ticks without target row".into())
            },
            WAIT_CAP,
            "watcher fails closed when target row is absent",
        )
        .await
        .unwrap();
        assert!(extra_frames()["213"].is_null());
        assert!(
            ledger()["followed"]
                .as_object()
                .is_none_or(|map| map.is_empty())
        );

        {
            let _guard = desktop.cards.lock().await;
            desktop.restore(Some(&hash)).await.unwrap();
        }
        poll_within(
            async || {
                let count = std::fs::read_to_string(root.join("driver.log"))
                    .unwrap_or_default()
                    .matches("\"end_session\"")
                    .count();
                (count >= 2)
                    .then_some(())
                    .ok_or_else(|| format!("end_session count={count}"))
            },
            WAIT_CAP,
            "watcher exits cleanly after restore",
        )
        .await
        .unwrap();

        let calls: Vec<Value> = std::fs::read_to_string(root.join("driver.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        for call in &calls {
            let tool = call[0].as_str().unwrap();
            if matches!(tool, "set_window_frame" | "bring_to_front") {
                assert_eq!(call[1]["pid"].as_i64(), Some(41), "foreign pid: {call}");
                let wid = call[1]["window_id"].as_u64();
                assert!(
                    matches!(wid, Some(93 | 210)),
                    "unverified window must never be moved or raised: {call}"
                );
            }
        }
    }
}
