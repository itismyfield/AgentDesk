//! A prepared native frame registry and ticket the upper-crate native input tests start from.

use super::native::{Disposition, Episode, Outcome, Ticket};
use super::*;

pub struct Fixture {
    pub history: Registry,
    pub ticket: Ticket,
    pub input: Value,
}

#[cfg(test)]
impl Registry {
    pub(crate) fn hold_cache_for_test(
        &self,
        duration: std::time::Duration,
    ) -> std::thread::JoinHandle<()> {
        let history = self.clone();
        let (ready, held) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            history
                .inspect_cache(|_| {
                    ready.send(()).unwrap();
                    std::thread::sleep(duration);
                    Ok(())
                })
                .unwrap();
        });
        held.recv_timeout(crate::test_support::wait::WAIT_CAP)
            .unwrap();
        holder
    }
}

impl Fixture {
    pub fn at(path: PathBuf, channel: u64, primary: bool) -> Self {
        Self::at_execution(path, channel, primary, "incarnation-1")
    }
    pub fn at_execution(path: PathBuf, channel: u64, primary: bool, execution: &str) -> Self {
        Self::at_target(
            path,
            channel,
            primary,
            json!({"host":"herdr","owner":"fixture-pane","execution_nonce":execution}),
        )
    }

    pub fn at_target(path: PathBuf, channel: u64, primary: bool, target: Value) -> Self {
        Self::at_message(path, channel, channel + 1, primary, target)
    }

    pub fn at_message(
        path: PathBuf,
        channel: u64,
        message: u64,
        primary: bool,
        target: Value,
    ) -> Self {
        Self::at_namespace(path, channel, message, primary, target, "native-fixture")
    }

    pub fn at_namespace(
        path: PathBuf,
        channel: u64,
        message: u64,
        primary: bool,
        target: Value,
        namespace: &str,
    ) -> Self {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let transcript = path.with_extension("jsonl");
        std::fs::write(&transcript, "native input\n").unwrap();
        let key = json!({"identity":{"primary":message,"sources":[{"message_id":message,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{channel}"),"provider":"claude",
                "target":target,
                "source":{"kind":"existing","session_id":"native","transcript":transcript,
                    "file":file_id(&std::fs::metadata(&transcript).unwrap()),"offset":0}}});
        let input = json!({"identity":key["identity"],"attempt":key["attempt"],
            "original":{"author_id":7},"payload":{"frame":"한국어 원본 입력"}});
        let history = Registry::at(path);
        history.prepare(namespace, &input).unwrap();
        let ticket = Ticket {
            key: key.clone(),
            channel_id: channel,
            source: Some(history.source(namespace, &key).unwrap()),
            extra: Default::default(),
            owning_episode: primary.then(|| Episode {
                user_message_id: message,
                turn_nonce: format!("episode-{channel}"),
                generation: 1,
                extra: Default::default(),
            }),
        };
        history.prepare_native(namespace, &ticket).unwrap();
        Self {
            history,
            ticket,
            input,
        }
    }
    pub fn outcome(disposition: Disposition) -> Outcome {
        Outcome {
            disposition,
            range: Some([0, 1]),
            extra: Default::default(),
        }
    }
}
