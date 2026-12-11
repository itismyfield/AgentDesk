//! Executed resume companions use durable exact-sequence terminals and recovery.

use super::*;
use std::os::unix::fs::MetadataExt;

fn rows(h: &Fixture) -> Vec<Value> {
    fs::read_to_string(log_path(h))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

pub(super) fn assert_terminal_contract(
    h: &Fixture,
    pending: &[binding_events::codex::ClaimRecord],
) {
    let fold = h.fold();
    assert!(fold.pending.is_empty() && !fold.conflicted);
    let proof = fold.verified.unwrap();
    let path = h.path(ID).canonicalize().unwrap();
    let metadata = fs::metadata(&path).unwrap();
    assert_eq!(
        (
            proof.source.session_id.as_str(),
            &proof.source.path,
            proof.source.dev,
            proof.source.ino
        ),
        (ID, &path, metadata.dev(), metadata.ino())
    );
    assert!(matches!(proof.ownership.claim.evidence,
        binding_events::codex::ClaimEvidence::ExplicitResume { ref executed_session_id } if executed_session_id == ID));
    let rows = rows(h);
    for p in pending {
        let terminal: Vec<_> = rows
            .iter()
            .filter(|row| row["codex_ownership"]["pending_seq"] == json!(p.seq))
            .collect();
        assert_eq!(
            terminal.len(),
            1,
            "exactly one durable terminal for {}",
            p.seq
        );
        let terminal = terminal[0];
        match &p.claim.evidence {
            binding_events::codex::ClaimEvidence::NativeHook { event, .. }
                if event == "user_prompt_submit" =>
            {
                assert!(terminal["new"]["rejected"].is_object());
                assert_eq!(
                    terminal["codex_ownership"]["claim"],
                    serde_json::to_value(&p.claim).unwrap()
                );
                assert_eq!(
                    terminal["new"]["rejected"]["reason"],
                    "superseded_by_executed_resume"
                );
                assert!(
                    terminal["seq"].as_u64().unwrap() < proof.seq,
                    "companions close before proof"
                );
            }
            _ => {
                assert_eq!(terminal["new"]["resolved"]["pending_seq"], p.seq);
                assert_eq!(terminal["seq"], proof.seq);
            }
        }
    }
    let binding = h.consumer().expect("published runtime binding");
    assert_eq!(binding.session_id.as_deref(), Some(ID));
    assert_eq!(Path::new(&binding.output_path), path);
    let marker: Value = serde_json::from_slice(&fs::read(h.marker()).unwrap()).unwrap();
    assert_eq!(marker["rollout_path"], path.to_string_lossy().as_ref());
    assert_eq!(marker["codex_ownership"]["proof_seq"], proof.seq);
}

fn pending_pair(h: &Fixture) -> Vec<binding_events::codex::ClaimRecord> {
    assert_eq!(
        hook(h, "session-start", ID, "resume", Some(&h.path(ID))),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    assert_eq!(
        hook_with_source(h, "user-prompt-submit", ID, None, Some(&h.path(ID))),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    let fold = h.fold();
    assert!(fold.verified.is_none());
    assert_eq!(fold.pending.len(), 2);
    fold.pending
}

#[test]
fn executed_resume_companion_partial_rejection_recovers_after_restart() {
    for phase in ["write", "sync"] {
        for multiple in [false, true] {
            let h = resume();
            h.header(ID, false);
            let mut pending = pending_pair(&h);
            if multiple {
                hook_with_source(&h, "user-prompt-submit", ID, None, None);
                pending = h.fold().pending;
                assert_eq!(pending.len(), 3);
            }
            binding_events::codex::after_companion_for_tests(move || {
                binding_events::APPEND_FAULT.with(|slot| slot.set(Some(phase)));
            });
            let result = record(&h, ID, &h.path(ID));
            binding_events::APPEND_FAULT.with(|slot| slot.set(None));
            assert!(result.is_err(), "{phase}/{multiple}: {result:?}");
            let fold = h.fold();
            assert!(fold.verified.is_none());
            assert_eq!(fold.pending.len(), pending.len() - 1);
            assert_eq!(
                rows(&h)
                    .iter()
                    .filter(|row| row["new"]["rejected"].is_object())
                    .count(),
                1
            );
            assert!(!fold.pending.iter().any(|p| p.seq == pending[1].seq));
            h.absent();
            dedupe::reset_state_for_tests();
            binding_events::forget_channel_for_tests(584_504);
            assert!(codex_verified::recover_discovered_codex_binding(
                &h.context.tmux_session,
                584_504
            ));
            assert_terminal_contract(&h, &pending);
        }
    }
}
