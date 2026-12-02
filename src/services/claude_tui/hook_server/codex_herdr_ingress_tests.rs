use super::*;

struct ListedExecution {
    logical: String,
    nonce: String,
}

impl ListedExecution {
    fn new(h: &Harness, nonce: &str) -> Self {
        dedupe::install_herdr_execution(&h.context.tmux_session, nonce);
        Self {
            logical: h.context.tmux_session.clone(),
            nonce: nonce.to_owned(),
        }
    }
}

impl Drop for ListedExecution {
    fn drop(&mut self) {
        dedupe::release_herdr_execution(&self.logical, &self.nonce);
    }
}

fn native_start() -> Harness {
    let mut h = Harness::new();
    h.command = h.payload["session_id"].as_str().unwrap().to_owned();
    h.payload["source"] = json!("startup");
    write(&h.path, &h.header);
    h
}

#[test]
fn registered_herdr_native_start_records_startup_for_its_logical_key() {
    let h = native_start();
    let _listed = ListedExecution::new(&h, &h.context.execution_nonce);
    let before = h.events().len();
    let (status, body) = h.hook();
    assert_eq!(status, 202);
    assert_eq!(body["binding_observation"], "Durable(Adopted)");
    let events = h.events();
    assert_eq!(events.len(), before + 1);
    let event = events.last().unwrap();
    assert_eq!(event.tmux_session, h.context.tmux_session);
    assert_eq!(
        event.execution_nonce.as_deref(),
        Some(h.context.execution_nonce.as_str())
    );
    assert_eq!(event.cause, binding_events::BindingCause::Startup);
    assert_eq!(source(event).session_id, h.command);
    assert_eq!(
        h.binding().output_path,
        source(event).path.display().to_string()
    );
}

