use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use super::*;

type Rule = Arc<dyn Fn(u64, usize, Duration) -> u16 + Send + Sync>;

type Sends = Arc<Mutex<Vec<(u64, Instant)>>>;

struct Relay {
    endpoint: String,
    sends: Sends,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    _root: (tempfile::TempDir, crate::config::TestEnvVarGuard),
}

impl Relay {
    fn new(rule: Rule) -> Self {
        let root = tempfile::tempdir().unwrap();
        let guard = crate::config::set_agentdesk_root_for_test(root.path());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (sends, stop) = (Sends::default(), Arc::new(AtomicBool::new(false)));
        let receiver = {
            let (sends, stop) = (sends.clone(), stop.clone());
            std::thread::spawn(move || serve(listener, rule, sends, stop))
        };
        Self {
            endpoint,
            sends,
            stop,
            threads: vec![receiver],
            _root: (root, guard),
        }
    }

    fn enqueue(&self, session: &str, ordinal: u64) -> PathBuf {
        self.enqueue_payload(session, json!({ "ordinal": ordinal }))
    }

    fn enqueue_payload(&self, session: &str, payload: Value) -> PathBuf {
        let enqueued = enqueue_ordered_hook_relay_request(
            &self.endpoint,
            "claude",
            "PostToolUse",
            session,
            payload,
            None,
        );
        enqueued.unwrap().0
    }

    fn work(&mut self, queue: PathBuf) {
        let stop = self.stop.clone();
        self.threads.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let request = OrderedHookRelayWorkerRequest {
                    queue_dir: queue.clone(),
                };
                let _ = run_ordered_hook_relay_worker(request);
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
    }

    fn sends_of(&self, ordinal: u64, count: usize) -> Vec<Instant> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let sends = self.sends.lock().unwrap().clone();
            let of: Vec<_> = sends
                .iter()
                .filter(|(o, _)| *o == ordinal)
                .map(|(_, at)| *at)
                .collect();
            if of.len() >= count || Instant::now() > deadline {
                assert!(
                    of.len() >= count,
                    "{ordinal}: {} of {count} sends",
                    of.len()
                );
                return of;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn serve(listener: std::net::TcpListener, rule: Rule, sends: Sends, stop: Arc<AtomicBool>) {
    let mut first: std::collections::HashMap<u64, (Instant, usize)> = Default::default();
    while !stop.load(Ordering::Acquire) {
        let mut socket = match listener.accept() {
            Ok((socket, _)) => socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            Err(error) => panic!("accept: {error}"),
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut encoded = Vec::new();
        let mut buffer = [0u8; 4096];
        let complete = loop {
            let Ok(read) = socket.read(&mut buffer) else {
                break false;
            };
            encoded.extend_from_slice(&buffer[..read]);
            match http_body_bounds(&encoded) {
                Some((start, len)) if encoded.len() >= start + len => break true,
                _ if read == 0 || not_a_relay(&encoded) => break false,
                _ => {}
            }
        };
        if !complete {
            continue;
        }
        let arrived = Instant::now();
        let ordinal = request_body(&encoded)["ordinal"].as_u64().unwrap();
        let (since, attempt) = first.entry(ordinal).or_insert((arrived, 0));
        *attempt += 1;
        let status = rule(ordinal, *attempt, arrived - *since);
        sends.lock().unwrap().push((ordinal, arrived));
        let response = format!(
            "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        let _ = socket.write_all(response.as_bytes());
    }
}

fn gaps(sends: &[Instant]) -> Vec<Duration> {
    sends.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

#[test]
fn a_head_answered_425_is_resent_on_a_doubling_delay_until_it_is_accepted() {
    let rule: Rule = Arc::new(|_, attempt, _| if attempt <= 6 { 425 } else { 202 });
    let mut relay = Relay::new(rule);
    let queue = relay.enqueue("too-early-backoff", 1);
    relay.work(queue.clone());
    let sends = relay.sends_of(1, 7);
    let floors = [25, 50, 100, 200, 400, 800].map(|ms| Duration::from_millis(ms * 4 / 5));
    for (gap, floor) in gaps(&sends).iter().zip(floors) {
        assert!(
            *gap >= floor,
            "gap {gap:?} under {floor:?}: {:?}",
            gaps(&sends)
        );
    }
    wait_until(
        || queue_request_paths(&queue).is_ok_and(|paths| paths.is_empty()),
        "the accepted request completes",
    );
}

#[test]
fn endpoint_error_text_neither_retries_nor_quarantines_the_head() {
    let event = "SessionStart";
    for status in [409, 425, 503] {
        let root = crate::config::TestRuntimeRootGuard::new();
        let endpoint = format!("HTTP {status}");
        let session = format!("invalid-endpoint-{status}");
        let (queue, _) = enqueue_ordered_hook_relay_request(
            &endpoint,
            "claude",
            event,
            &session,
            Value::Null,
            None,
        )
        .unwrap();
        let paths = queue_ingress_paths(&queue).unwrap();
        assert!(matches!(
            process_ordered_hook_relay_request(&paths[0]).unwrap(),
            OrderedHookRelayProcessOutcome::Completed
        ));
        let markers =
            crate::services::claude_tui::hook_relay::tests::failure_markers("claude", &session);
        assert_eq!(markers.len(), 1);
        assert!(
            markers[0]
                .error
                .starts_with(&format!("parse hook endpoint {endpoint}:"))
        );
        drop(root);
    }
}

#[test]
fn a_refused_stop_cannot_block_session_start_of_a_resumed_execution() {
    use crate::services::claude_tui::hook_relay::STOP_RELAY_TIMEOUT;
    use crate::services::tui_prompt_dedupe::binding_context::{CONTEXT_ENV, PreparedIncarnation};

    let release = Arc::new(AtomicBool::new(false));
    let released = release.clone();
    let (sent, received) = mpsc::channel();
    let mut relay = Relay::new(Arc::new(move |ordinal, _, _| {
        if ordinal == 1 && !released.load(Ordering::Acquire) {
            return 425;
        }
        if ordinal == 2 {
            sent.send(()).unwrap();
        }
        202
    }));
    let endpoint = relay.endpoint.clone();
    let session = uuid::Uuid::new_v4().to_string();
    let enqueue = |event: &str, ordinal: u64| {
        let resume = event == "SessionStart";
        let launch = PreparedIncarnation::prepare_at(
            "claude",
            "scheduled",
            Some(42),
            Some(&session),
            resume,
            None,
        )
        .unwrap();
        let binding = HookBindingEnvelope::capture_from_env("claude", |name| {
            (name == CONTEXT_ENV).then(|| launch.path.clone().into_os_string())
        });
        let mut payload = json!({"ordinal": ordinal, "session_id": session});
        if resume {
            payload["source"] = json!("resume");
        }
        enqueue_ordered_hook_relay_request_with_binding(
            &endpoint,
            "claude",
            event,
            &session,
            payload,
            (!resume).then(|| Instant::now() + STOP_RELAY_TIMEOUT),
            Some(binding),
        )
        .unwrap()
        .0
    };
    let old = enqueue("Stop", 1);
    relay.work(old.clone());
    relay.sends_of(1, 2);
    relay.work(enqueue("SessionStart", 2));
    let start = received.recv_timeout(LIVENESS);
    release.store(true, Ordering::Release);
    wait_until(
        || queue_request_paths(&old).unwrap().is_empty(),
        "old Stop drains after release",
    );
    start.expect("resumed SessionStart must reach the receiver while the previous Stop retries");
}
