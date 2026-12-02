use super::injected_steer::INJECTED_STEER_TTL;
use super::*;

fn frame(nonce: &str) -> String {
    frame_with(nonce, "same words every time")
}

fn frame_with(nonce: &str, body: &str) -> String {
    let frame = crate::services::tui_input::human_frame::plain_inject;
    frame("discord:1:2", "200", "ann", nonce, body)
}

/// Observes `prompt` as a Codex record of `turn` and returns what was published for it.
fn observe(tmux: &str, prompt: &str, entry: Option<&str>, turn: Option<&str>) -> Observed {
    let mut rx = subscribe_observed_prompts();
    let observation = observe_codex_prompt_in_turn_at(tmux, prompt, entry, turn, Utc::now());
    let published = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|event| event.tmux_session_name == tmux)
        .count();
    Observed {
        observation,
        published,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    observation: PromptObservation,
    published: usize,
}

fn quiet(observation: PromptObservation) -> Observed {
    Observed {
        observation,
        published: 0,
    }
}

fn register(tmux: &str, nonce: &str, turn: &str) -> bool {
    register_injected_steer("codex", tmux, nonce, turn, Some(7))
}

/// An input that landed in another turn joins that turn when it already has an owner; otherwise
/// it takes the ordinary direct-input path exactly once, however many observers see it.
#[test]
fn an_input_in_another_turn_joins_its_owner_or_takes_the_direct_path_once() {
    let _guard = TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let tmux = "AgentDesk-codex-injected-moved";
    assert_eq!(
        observe(tmux, "typed by a person", None, Some("t2")).published,
        1
    );
    assert!(register(tmux, "bbbb0001", "t1"));
    let joined = observe(tmux, &frame("bbbb0001"), None, Some("t2"));
    assert_eq!(joined, quiet(PromptObservation::InjectedSteer));
    assert!(register(tmux, "bbbb0002", "t1"));
    let handed = observe(tmux, &frame("bbbb0002"), None, Some("t3"));
    let direct = Observed {
        observation: PromptObservation::PublishedSshDirect,
        published: 1,
    };
    assert_eq!(handed, direct);
    let again = observe(tmux, &frame("bbbb0002"), Some("e9"), Some("t3"));
    assert_eq!(again, quiet(PromptObservation::SuppressedRecentDuplicate));
}
