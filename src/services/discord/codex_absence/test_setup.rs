//! Installs transport instrumentation on the thread that invokes the real driver.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

type Setup = Box<dyn FnOnce(&str) -> Box<dyn Any> + Send>;

struct Entry {
    owner: Arc<()>,
    setup: Setup,
}

static SETUPS: LazyLock<Mutex<HashMap<u64, Entry>>> = LazyLock::new(Default::default);

pub struct ResetGuard {
    channel: u64,
    owner: Arc<()>,
}

impl Drop for ResetGuard {
    fn drop(&mut self) {
        let removed = {
            let mut setups = SETUPS.lock().unwrap_or_else(|error| error.into_inner());
            if setups
                .get(&self.channel)
                .is_some_and(|entry| Arc::ptr_eq(&entry.owner, &self.owner))
            {
                setups.remove(&self.channel)
            } else {
                None
            }
        };
        drop(removed);
    }
}

pub fn install(channel: u64, setup: Setup) -> ResetGuard {
    let owner = Arc::new(());
    let mut setups = SETUPS.lock().unwrap_or_else(|error| error.into_inner());
    assert!(
        !setups.contains_key(&channel),
        "driver setup already installed for {channel}"
    );
    setups.insert(
        channel,
        Entry {
            owner: Arc::clone(&owner),
            setup,
        },
    );
    ResetGuard { channel, owner }
}

pub fn enter(channel: u64, prompt: &str) -> Option<Box<dyn Any>> {
    let setup = SETUPS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&channel)?
        .setup;
    Some(setup(prompt))
}

#[test]
fn setup_constructs_and_drops_a_non_send_guard_on_the_worker_once() {
    struct WorkerOwned {
        owner: std::thread::ThreadId,
        dropped: Arc<Mutex<Vec<std::thread::ThreadId>>>,
        _not_send: std::rc::Rc<()>,
    }
    impl Drop for WorkerOwned {
        fn drop(&mut self) {
            assert_eq!(std::thread::current().id(), self.owner);
            self.dropped.lock().unwrap().push(self.owner);
        }
    }
    let channel = 7_163_208;
    let dropped = Arc::new(Mutex::new(Vec::new()));
    let on_worker = Arc::clone(&dropped);
    let _setup = install(
        channel,
        Box::new(move |prompt| {
            assert_eq!(prompt, "authored message");
            Box::new(WorkerOwned {
                owner: std::thread::current().id(),
                dropped: on_worker,
                _not_send: std::rc::Rc::new(()),
            })
        }),
    );
    let worker = std::thread::spawn(move || {
        assert!(enter(channel + 1, "ignored").is_none());
        let guard = enter(channel, "authored message").expect("matching worker setup");
        assert!(enter(channel, "authored message").is_none());
        assert_eq!(
            guard.downcast_ref::<WorkerOwned>().unwrap().owner,
            std::thread::current().id()
        );
        drop(guard);
        std::thread::current().id()
    })
    .join()
    .unwrap();
    assert_ne!(worker, std::thread::current().id());
    assert_eq!(*dropped.lock().unwrap(), vec![worker]);
}

#[tokio::test]
async fn uninstalled_runtime_ports_refuse_without_authorizing_or_acknowledging() {
    use super::row::load_read_only_with;
    use crate::services::tui_prompt_dedupe::{
        binding_context::BindingContext,
        clear_relaunch::Captured,
        terminal_custody::{TerminalCustody, codex_absent_launch_clear_with, retains_channel_with},
    };

    const CHANNEL: u64 = 7_163_209;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let now = chrono::Utc::now();
    let captured = Captured {
        seq: 1,
        nonce: nonce.clone(),
        committed_at: now,
        context: BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: now,
            execution_nonce: nonce,
            tmux_session: "absent-port-test".into(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: "test".into(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: Some("verified".into()),
            resume_start: None,
        },
    };
    assert_eq!(
        load_read_only_with(CHANNEL, None).err().as_deref(),
        Some("codex inflight reader not installed")
    );
    assert_eq!(
        retains_channel_with(CHANNEL, None),
        Err("terminal delivery custody reader not installed".into())
    );
    assert!(!codex_absent_launch_clear_with(&captured, None));

    let read = |channel| {
        assert_eq!(channel, CHANNEL);
        Ok(None)
    };
    assert!(matches!(load_read_only_with(CHANNEL, Some(read)), Ok(None)));
    assert_eq!(
        load_read_only_with(CHANNEL, Some(|_| Err("row unreadable".into())))
            .err()
            .as_deref(),
        Some("row unreadable")
    );
    let readers = TerminalCustody {
        retains_channel: |channel| Ok(channel == CHANNEL),
        codex_absent_launch_clear: |capture| capture.context.channel_id == Some(CHANNEL),
    };
    assert_eq!(retains_channel_with(CHANNEL, Some(&readers)), Ok(true));
    assert!(codex_absent_launch_clear_with(&captured, Some(&readers)));

    #[cfg(unix)]
    {
        use crate::services::tui_o::{exact_episode, exact_pg::append_exact};
        use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

        let record = exact_episode::tests::fixture().remove(0);
        assert!(record.supported());
        let pool = PgPoolOptions::new()
            .connect_lazy_with(PgConnectOptions::new().socket("/nonexistent/strict-port-test"));
        assert_eq!(
            append_exact(pool.clone(), &record, None).await,
            Err("strict journal append not installed".into())
        );
        assert_eq!(
            append_exact(
                pool.clone(),
                &record,
                Some(|_, _| { Box::pin(async { Err("append refused".into()) }) })
            )
            .await,
            Err("append refused".into())
        );
        let ack = append_exact(
            pool.clone(),
            &record,
            Some(|pool, metadata| {
                Box::pin(async move {
                    assert!(metadata.supported());
                    assert!(!pool.is_closed());
                    pool.close().await;
                    Ok(())
                })
            }),
        )
        .await
        .unwrap();
        assert!(pool.is_closed());
        assert_eq!(pool.size(), 0);
        assert_eq!((ack.record, ack.version), (record.record, record.version));
    }
}
