//! A start whose pane's native Claude turn runs or cannot be read waits unclaimed, or unsent once
//! claimed, with a watch of that pane; when the pane reads idle it runs once as its own turn.
use super::*;

#[path = "owner_input_codex_native_tests.rs"]
pub(super) mod codex;

const START_WAITS: &str = "NotSent(\"synthetic_waits_idle\")";

/// The shim counts native source and liveness reads separately; only a third source lookup fails.
/// A selected liveness read can wait for an explicit release.
struct Shim {
    dir: std::path::PathBuf,
}

impl Shim {
    fn install(rig: &IntakeRig) -> Self {
        let root = rig._tmux.root.path();
        let dir = root.join("native-read");
        fs::create_dir_all(&dir).unwrap();
        let (shim, inner) = (root.join("tmux"), root.join("tmux-inner"));
        fs::rename(&shim, &inner).unwrap();
        let script = format!(
            "#!/bin/sh\nd='{dir}'\n\
             case \"$*\" in *capture-pane*) [ -f \"$d/screen\" ] && {{ cat \"$d/screen\"; exit 0; }} ;; esac\n\
             case \"$*\" in *pane_current_path*)\n\
               c=$(cat \"$d/cwds\" 2>/dev/null || echo 0); echo $((c+1)) > \"$d/cwds\"\n\
               if [ -f \"$d/source-limit\" ] && [ ! -f \"$d/failed\" ] && \
                  [ \"$c\" -ge \"$(cat \"$d/source-limit\")\" ]; then\n\
                 : > \"$d/failed\"; echo 'native source requery refused' >&2; exit 1\n\
               fi\n\
               if [ -f \"$d/busy-armed\" ] && [ -f \"$(cat \"$d/row-path\")\" ]; then\n\
                 rm -f \"$d/busy-armed\"; cat \"$d/busy-rows\" >> \"$(cat \"$d/transcript\")\"\n\
               fi ;;\n\
             esac\n\
             case \"$*\" in *list-panes*pane_dead*)\n\
               n=$(cat \"$d/reads\" 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > \"$d/reads\"\n\
               if [ \"$(cat \"$d/park-at\" 2>/dev/null)\" = \"$n\" ]; then\n\
                 : > \"$d/parked\"; while [ ! -f \"$d/release\" ]; do sleep 0.02; done\n\
               fi ;;\n\
             esac\n\
             exec '{inner}' \"$@\"\n",
            dir = dir.display(),
            inner = inner.display()
        );
        fs::write(&shim, script).unwrap();
        fs::set_permissions(&shim, fs::metadata(&inner).unwrap().permissions()).unwrap();
        Self { dir }
    }

    async fn parked(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !self.dir.join("parked").exists() {
            assert!(std::time::Instant::now() < deadline, "no read parked");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn release(&self) {
        fs::write(self.dir.join("release"), "").unwrap();
    }
}

/// How the start's pane reads when it meets it, and how that read clears.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Read {
    /// Unknown before the claim: session markers with a composer that would not take a send.
    Early,
    /// A native turn opens between the early and the late read.
    LateBusy,
    /// Busy at the early read; its turn ends while the pane reads unknown.
    Armed,
    /// Idle at both reads; a later read of the pane's liveness fails once.
    CachedSource,
    /// A native turn opens after each claim, three times; the pane then reads idle.
    LateAgain,
    /// As `Early`, for a start naming no pane: its session has no name, and Discord names it.
    Nameless,
    /// As `Nameless`, with only the channel's registered name to go by.
    Registered,
    /// As `Nameless` on an idle pane, while Discord's lookup of the channel fails.
    Unlooked,
    UnsettledBootInput,
    RestartedRow,
    MarkedRow,
    EarlierBound,
    CancelledBootFront,
}

use crate::services::session_host::herdr_socket_rig_tests as herdr;

use crate::services::discord::{inflight, turn_finalizer::native_prepare};
use crate::services::tui_input::human_frame::history::v2::native_support::Fixture as NativeFixture;

const MARKED_ORIGIN: &str = "previous-marked-input";

enum RecoveryHold {
    Boot(Box<NativeFixture>),
    Row,
}

impl RecoveryHold {
    async fn install(rig: &IntakeRig, case: Read) -> Self {
        let channel = rig.channel.get();
        if case == Read::UnsettledBootInput {
            let root = discord::runtime_store::runtime_root().unwrap();
            let input = NativeFixture::at(root.join("injected_frames.json"), channel, false);
            input
                .history
                .note_native_any_key("native-fixture", &input.ticket)
                .unwrap();
            native_prepare::BootInputs::prepare_off_worker(root, 2)
                .await
                .unwrap()
                .restore(&rig.shared)
                .await
                .unwrap();
            assert!(!native_prepare::boot_ready(&rig.shared, rig.channel).await);
            return Self::Boot(Box::new(input));
        }
        let mut row = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            channel + 1,
            0,
            "earlier turn".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some("earlier-turn".into());
        row.hosted_execution_nonce = Some("earlier-execution".into());
        row.born_generation = 1;
        if case == Read::MarkedRow {
            row.input_origin_ids.push(MARKED_ORIGIN.to_string());
        }
        row.terminal_receipt =
            (case == Read::MarkedRow).then_some(inflight::TerminalReceiptStamp {
                outcome: crate::db::turns::TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            });
        inflight::save_inflight_state_create_new(&row).unwrap();
        assert!(discord::recovery_engine::herdr_row_end::owner::holds_rest(
            &ProviderKind::Claude,
            channel
        ));
        Self::Row
    }

}

