use super::super::*;
use super::*;

const CLAUDE: &str = "claude";
const RECENT_PLUS: Duration = Duration::from_secs(31);

/// Holds the dedupe lock and a receiver subscribed before the first observation, so
/// every published event is counted and then announced as a successful relay would.
struct Pane {
    tmux: String,
    session: String,
    rx: broadcast::Receiver<ObservedTuiPrompt>,
    events: Vec<(Option<String>, String)>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Pane {
    fn new(tag: &str) -> Self {
        let guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmux = format!("AgentDesk-claude-prompt-id-{tag}");
        let session = format!("session-{tag}");
        runtime_binding::reset_state_for_tests();
        register_provider_session(CLAUDE, &session, &tmux);
        Self {
            rx: subscribe_observed_prompts(),
            events: Vec::new(),
            tmux,
            session,
            _guard: guard,
        }
    }

    fn hook(&mut self, prompt_id: Option<&str>, prompt: &str) -> PromptObservation {
        let observation = self.hook_before_its_post(prompt_id, prompt);
        self.announce_published();
        observation
    }

    /// Observes a hook whose announcement POST has no result until `settle`.
    fn hook_before_its_post(&self, prompt_id: Option<&str>, prompt: &str) -> PromptObservation {
        unit_fixtures::observe_prompt_by_provider_session_with_prompt_id_at(
            CLAUDE,
            &self.session,
            prompt,
            prompt_id,
            Utc::now(),
        )
    }

    fn scan(&mut self, uuid: &str, prompt_id: Option<&str>, prompt: &str) -> PromptObservation {
        let observation = self.scan_before_any_post(uuid, prompt_id, prompt);
        self.announce_published();
        observation
    }

    fn scan_before_any_post(
        &self,
        uuid: &str,
        prompt_id: Option<&str>,
        prompt: &str,
    ) -> PromptObservation {
        observe_prompt_by_tmux_with_row_ids_at(
            CLAUDE,
            &self.tmux,
            prompt,
            Some(uuid),
            prompt_id,
            Utc::now(),
        )
    }

    fn age(&self, by: Duration) {
        age_observed_prompt_records_for_tests(CLAUDE, &self.tmux, by);
    }

    fn announce_published(&mut self) {
        self.settle(true);
    }

    /// Answers every pending POST: sent (or may have been), or never sent.
    fn settle(&mut self, announced: bool) {
        loop {
            match self.rx.try_recv() {
                Ok(event) if event.tmux_session_name == self.tmux => {
                    if announced {
                        record_announced_prompt_id(&event);
                    } else {
                        withdraw_unannounced_prompt_id(&event);
                    }
                    self.events.push((event.source_event_id, event.prompt));
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    panic!("observed-prompt receiver lagged; the count would be unsound")
                }
                Err(_) => return,
            }
        }
    }

    /// Published events for this pane since the last call, oldest first.
    fn published(&mut self) -> Vec<(Option<String>, String)> {
        self.announce_published();
        std::mem::take(&mut self.events)
    }
}

fn hook_event(prompt: &str) -> (Option<String>, String) {
    (None, prompt.to_string())
}

fn row_event(uuid: &str, prompt: &str) -> (Option<String>, String) {
    (Some(uuid.to_string()), prompt.to_string())
}

#[test]
fn hook_prompt_id_suppresses_a_scanner_replay_after_the_recent_window() {
    let mut pane = Pane::new("hook-then-scan");
    assert_eq!(
        pane.hook(Some("P"), "fix the build"),
        PromptObservation::PublishedSshDirect
    );
    pane.age(RECENT_PLUS);
    assert_eq!(
        pane.scan("U", Some("P"), "fix the build"),
        PromptObservation::SuppressedReplayedEntry
    );
    assert_eq!(pane.published(), vec![hook_event("fix the build")]);
}

#[derive(Clone, Copy, Debug)]
enum ForkCase {
    InheritedRowNeverRelayed,
    InheritedRowRelayedBefore,
    InheritedRowRelayExpired,
    HookBeforeInheritedRow,
}

/// A fork rewrites an inherited row to the fork's prompt id; with identical text
/// the new input must still be announced exactly once.
#[test]
fn fork_rewritten_prompt_ids_never_hide_the_new_input() {
    use ForkCase::*;
    for case in [
        InheritedRowNeverRelayed,
        InheritedRowRelayedBefore,
        InheritedRowRelayExpired,
        HookBeforeInheritedRow,
    ] {
        let mut pane = Pane::new(&format!("fork-{case:?}"));
        let text = "continue";
        if matches!(case, InheritedRowRelayedBefore | InheritedRowRelayExpired) {
            assert_eq!(
                pane.scan("U_old", Some("P_old"), text),
                PromptObservation::PublishedSshDirect
            );
            pane.age(match case {
                InheritedRowRelayExpired => PROMPT_ANCHOR_TTL + Duration::from_secs(1),
                _ => RECENT_PLUS,
            });
            pane.published();
        }
        if matches!(case, HookBeforeInheritedRow) {
            pane.hook(Some("Pf"), text);
            pane.age(RECENT_PLUS);
        }
        let inherited = pane.scan("U_old", Some("Pf"), text);
        pane.age(RECENT_PLUS);
        if !matches!(case, HookBeforeInheritedRow) {
            assert_eq!(
                pane.hook(Some("Pf"), text),
                PromptObservation::PublishedSshDirect,
                "{case:?}: the fork's submitted prompt must be announced"
            );
            pane.age(RECENT_PLUS);
        }
        assert_eq!(
            pane.scan("U_new", Some("Pf"), text),
            PromptObservation::SuppressedReplayedEntry,
            "{case:?}"
        );
        let expected = match case {
            InheritedRowNeverRelayed | InheritedRowRelayExpired => {
                assert_eq!(inherited, PromptObservation::PublishedSshDirect, "{case:?}");
                vec![row_event("U_old", text), hook_event(text)]
            }
            InheritedRowRelayedBefore | HookBeforeInheritedRow => {
                assert_eq!(
                    inherited,
                    PromptObservation::SuppressedReplayedEntry,
                    "{case:?}"
                );
                vec![hook_event(text)]
            }
        };
        assert_eq!(pane.published(), expected, "{case:?}");
    }
}

/// A queued hook's POST result settles only its own submission, including when
/// either POST is refused or the queued POST settles before the opening POST.
#[test]
fn a_queued_hook_settles_only_its_own_submission() {
    for (opening_sent, queued_sent) in [(true, true), (true, false), (false, true)] {
        let mut pane = Pane::new(&format!("queued-settle-{opening_sent}-{queued_sent}"));
        pane.hook_before_its_post(Some("P"), "opening");
        pane.hook_before_its_post(Some("P"), "queued");
        let mut events = Vec::new();
        while let Ok(event) = pane.rx.try_recv() {
            if event.tmux_session_name == pane.tmux {
                events.push(event);
            }
        }
        let [opening, queued] = events.as_slice() else {
            panic!("both hooks publish: {events:?}");
        };
        if queued_sent {
            record_announced_prompt_id(queued);
        } else {
            withdraw_unannounced_prompt_id(queued);
        }
        pane.age(RECENT_PLUS);
        if opening_sent {
            record_announced_prompt_id(opening);
        } else {
            withdraw_unannounced_prompt_id(opening);
        }
        let expected = if opening_sent {
            PromptObservation::SuppressedReplayedEntry
        } else {
            PromptObservation::PublishedSshDirect
        };
        assert_eq!(pane.scan("U", Some("P"), "opening"), expected);
        let rows = if opening_sent {
            vec![]
        } else {
            vec![row_event("U", "opening")]
        };
        assert_eq!(pane.published(), rows);
    }
}

/// A Claude input quoting a Codex `!cmd` record is a person's input: its transcript row yields
/// the prompt and its hook publishes it.
#[test]
fn claude_input_quoting_a_codex_shell_record_is_observed() {
    const QUOTED: &str = "<user_shell_command>\n<command>\nls\n</command>\n<result>\nok\n</result>\n</user_shell_command>";
    let row = serde_json::json!({"type": "user", "uuid": "U", "message": {
        "role": "user", "content": [{"type": "text", "text": QUOTED}]}});
    assert_eq!(
        crate::services::tui_prompt_dedupe::extract_claude_transcript_user_prompt_with_entry_id(
            &row
        ),
        Some((QUOTED.to_string(), Some("U".to_string())))
    );
    let mut pane = Pane::new("quoted-shell");
    assert_eq!(
        pane.hook(None, QUOTED),
        PromptObservation::PublishedSshDirect
    );
    assert_eq!(pane.published(), vec![hook_event(QUOTED)]);
}
