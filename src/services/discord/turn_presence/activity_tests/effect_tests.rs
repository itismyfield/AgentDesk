use super::*;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::supervisor::tests::LiveSupervisor;
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use poise::serenity_prelude::{MessageId, UserId};

pub(crate) fn queued(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(1),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: Vec::new(),
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("eligible {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}
async fn gate(shared: &Arc<SharedData>, provider: &ProviderKind, channel: u64, idle: bool) {
    let channel = ChannelId::new(channel);
    let first = channel.get() + 1_000_000;
    let context = crate::services::discord::queue_persistence_context(shared, provider, channel);
    let mailbox = shared.mailbox(channel);
    for id in [first, first + 1] {
        admit_v2_fixture(&mailbox, channel, queued(id), &context)
            .await
            .unwrap();
    }
    let supervisor = LiveSupervisor::new(shared.clone(), provider.clone(), channel.get());
    supervisor.tick().await;
    assert_eq!(supervisor.woken_head(), idle.then_some(first));
    let ids: Vec<u64> = mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(ids, [first, first + 1]);
}
fn codex_event(kind: &str, id: Option<&str>) -> serde_json::Value {
    let mut row = json!({"type":"event_msg","payload":{"type":kind}});
    if let Some(id) = id {
        row["payload"]["turn_id"] = id.into();
    }
    row
}

#[tokio::test(flavor = "current_thread")]
async fn s1_tail_effects_require_current_complete_closed_evidence() {
    for (index, rows, idle) in [
        (0, vec![prompt("A"), end()], true),
        (1, vec![prompt("A")], false),
        (2, vec![end(), prompt("B")], false),
        (
            3,
            vec![json!({"type":"summary","summary":"metadata"})],
            false,
        ),
        (4, vec![], false),
    ] {
        let channel = 69_183_000 + index;
        let rig = Rig::hosted_for(channel, &ProviderKind::Claude)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let _limits =
            tail::overrides::Guard::new(channel, 0, if rows.is_empty() { 0 } else { 4096 }, 37, 59);
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        std::fs::write(&path, "").unwrap();
        if rows.is_empty() {
            write(
                &path,
                &[json!({"type":"summary","summary":"outside the empty window"})],
            );
        }
        write(&path, &rows);
        let _turn = rig.bind_transcript(&ProviderKind::Claude, &path).await;
        let _ = settled_reason(&shared, &ProviderKind::Claude, channel).await;
        let read = activity_now(&shared, &ProviderKind::Claude, ChannelId::new(channel)).await;
        gate(&shared, &ProviderKind::Claude, channel, idle).await;
        assert_eq!(read.activity == Activity::Idle, idle, "{rows:?}: {read:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_codex_boundary_proof_crosses_actual_worker_install_and_resume() {
    let blocked = json!({"type":"response_item","payload":{"type":"unknown_item"}});
    for (index, middle, end_kind) in [
        (0, vec![], "task_complete"),
        (1, vec![blocked.clone(), blocked.clone()], "task_complete"),
        (
            2,
            vec![codex_event("turn_aborted", Some("B"))],
            "task_complete",
        ),
    ] {
        let channel = 69_183_100 + index;
        let rig = Rig::hosted_for(channel, &ProviderKind::Codex)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let _limits = tail::overrides::Guard::new(channel, 1, 4096, 4096, 19);
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        write(
            &path,
            &[
                json!({"type":"session_meta","payload":{"id":"parent","cwd":rig.root.path()}}),
                codex_event("task_started", Some("A")),
            ],
        );
        write(&path, &middle);
        let _turn = rig.bind_transcript(&ProviderKind::Codex, &path).await;
        let reason = settled_reason(&shared, &ProviderKind::Codex, channel).await;
        assert_ne!(reason, "closed");
        write(&path, &[blocked.clone(), codex_event(end_kind, Some("A"))]);
        for _ in 0..8 {
            let _ = settled_reason(&shared, &ProviderKind::Codex, channel).await;
            if activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
                .await
                .activity
                == Activity::Idle
            {
                break;
            }
        }
        assert_eq!(
            activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
                .await
                .activity,
            Activity::Idle
        );
        gate(&shared, &ProviderKind::Codex, channel, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_anonymous_or_foreign_boundary_cannot_reuse_closed_a_at_effect() {
    for (index, row) in [
        codex_event("task_started", None),
        codex_event("task_complete", None),
        codex_event("task_complete", Some("B")),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 69_183_200 + index as u64;
        let rig = Rig::hosted_for(channel, &ProviderKind::Codex)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let _limits = tail::overrides::Guard::new(channel, 1, 4096, 4096, 35);
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        write(
            &path,
            &[
                json!({"type":"session_meta","payload":{"id":"parent","cwd":rig.root.path()}}),
                codex_event("task_started", Some("A")),
                codex_event("task_complete", Some("A")),
            ],
        );
        let _turn = rig.bind_transcript(&ProviderKind::Codex, &path).await;
        assert_eq!(
            settled_reason(&shared, &ProviderKind::Codex, channel).await,
            "closed"
        );
        write(&path, &[row, codex_event("task_complete", Some("A"))]);
        gate(&shared, &ProviderKind::Codex, channel, false).await;
        assert_eq!(
            activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
                .await
                .activity,
            Activity::Unknown
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_partial_eof_and_append_after_snapshot_hold_effects() {
    let channel = 69_183_300;
    let rig = Rig::hosted_for(channel, &ProviderKind::Claude)
        .await
        .with_owner_wake_probe();
    let shared = rig.shared.clone();
    let _limits = tail::overrides::Guard::new(channel, 1, 4096, 7, 31);
    let path = rig.root.path().join("partial.jsonl");
    write(&path, &[prompt("A"), end()]);
    let _turn = rig.bind_transcript(&ProviderKind::Claude, &path).await;
    assert_eq!(
        settled_reason(&shared, &ProviderKind::Claude, channel).await,
        "closed"
    );
    let bytes = prompt("B").to_string();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(&bytes.as_bytes()[..10]).unwrap();
    gate(&shared, &ProviderKind::Claude, channel, false).await;
    assert_eq!(
        activity_now(&shared, &ProviderKind::Claude, ChannelId::new(channel))
            .await
            .activity,
        Activity::Unknown
    );
    file.write_all(&bytes.as_bytes()[10..]).unwrap();
    file.write_all(b"\n").unwrap();
    let reason = settled_reason(&shared, &ProviderKind::Claude, channel).await;
    assert_ne!(reason, "closed");
    write(&path, &[end()]);
    assert_eq!(
        settled_reason(&shared, &ProviderKind::Claude, channel).await,
        "closed"
    );
}
#[tokio::test(flavor = "current_thread")]
async fn s1_snapshot_shrink_and_resume_tamper_hold_actual_effects() {
    for (index, tamper, shrink) in [(0, false, false), (1, true, false), (2, false, true)] {
        let channel = 69_183_400 + index;
        let rig = Rig::hosted_for(channel, &ProviderKind::Codex)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let _limits = tail::overrides::Guard::new(channel, 1, 4096, 4096, 4096);
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        let blocked = json!({"type":"response_item","payload":{"type":"unknown_item"}});
        write(
            &path,
            &[
                json!({"type":"session_meta","payload":{"id":"parent","cwd":rig.root.path()}}),
                codex_event("task_started", Some("A")),
                blocked,
                codex_event("task_complete", Some("A")),
            ],
        );
        let cut = std::fs::metadata(&path).unwrap().len();
        if shrink {
            write(&path, &[codex_event("task_started", Some("B"))]);
        }
        let _turn = rig.bind_transcript(&ProviderKind::Codex, &path).await;
        let mutate = path.clone();
        let _hook = tail::handoff::HandoffHook::new(
            channel,
            shrink.then(|| {
                Box::new(move || {
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(mutate)
                        .unwrap()
                        .set_len(cut)
                        .unwrap();
                }) as Job
            }),
            tamper.then(|| {
                let mutate = path.clone();
                Box::new(move || {
                    let mut bytes = std::fs::read(&mutate).unwrap();
                    let at = bytes.windows(3).position(|w| w == b"\"A\"").unwrap();
                    bytes[at + 1] = b'B';
                    std::fs::write(mutate, bytes).unwrap();
                }) as Job
            }),
        );
        let _ = settled_reason(&shared, &ProviderKind::Codex, channel).await;
        let expected = if tamper || shrink {
            Activity::Unknown
        } else {
            Activity::Idle
        };

        assert!(
            _hook.calls() > 0 || (!tamper && !shrink),
            "race hook never ran"
        );
        gate(
            &shared,
            &ProviderKind::Codex,
            channel,
            expected == Activity::Idle,
        )
        .await;
        assert_eq!(
            activity_now(&shared, &ProviderKind::Codex, ChannelId::new(channel))
                .await
                .activity,
            expected
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_append_after_bootstrap_snapshot_cannot_release_old_closed_fact() {
    for (index, append) in [false, true].into_iter().enumerate() {
        let channel = 69_183_910 + index as u64;
        let rig = Rig::hosted_for(channel, &ProviderKind::Claude)
            .await
            .with_owner_wake_probe();
        let shared = rig.shared.clone();
        let path = rig.root.path().join(format!("{channel}.jsonl"));
        write(&path, &[prompt("A"), end()]);
        let snapshot = std::fs::metadata(&path).unwrap().len();
        let _limits = tail::overrides::Guard::new(channel, 1, 4096, 7, 4096);
        let trace = super::ReadTrace::new(channel);
        let _turn = rig.bind_transcript(&ProviderKind::Claude, &path).await;
        let changed = path.clone();
        let _hook = tail::handoff::HandoffHook::new(
            channel,
            append.then(|| Box::new(move || write(&changed, &[prompt("B")])) as Job),
            None,
        );
        let _ = activity_now(&shared, &ProviderKind::Claude, ChannelId::new(channel)).await;
        let watch = lock(&WATCHES).get(&channel).unwrap().clone();
        super::installed(&watch).await;
        let stages = trace.take();
        let initial: Vec<_> = stages
            .iter()
            .filter(|(stage, _)| *stage == "initial")
            .flat_map(|(_, reads)| reads)
            .collect();
        assert!(initial.iter().any(|(a, b, _)| b > a));
        assert!(
            initial.iter().all(|(_, b, _)| *b <= snapshot),
            "bootstrap chased bytes after L"
        );
        let answer = activity_now(&shared, &ProviderKind::Claude, ChannelId::new(channel)).await;
        gate(&shared, &ProviderKind::Claude, channel, !append).await;
        assert_eq!(
            answer.activity,
            if append {
                Activity::Unknown
            } else {
                Activity::Idle
            },
            "{answer:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn s1_new_binding_source_cannot_reuse_previous_codex_opener() {
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, binding_events as p5, register_tmux_runtime_binding,
    };
    let channel = 69_183_920;
    let rig = Rig::hosted_for(channel, &ProviderKind::Codex)
        .await
        .with_owner_wake_probe();
    let shared = rig.shared.clone();
    let _limits = tail::overrides::Guard::new(channel, 1, 4096, 4096, 31);
    let old = rig.root.path().join("old.jsonl");
    let header = json!({"type":"session_meta","payload":{"id":"parent","cwd":rig.root.path()}});
    write(
        &old,
        &[
            header.clone(),
            codex_event("task_started", Some("A")),
            codex_event("task_complete", Some("A")),
        ],
    );
    let session = ProviderKind::Codex.build_tmux_session_name(&format!("s1e-{channel}"));
    let _turn = rig.bind_transcript(&ProviderKind::Codex, &old).await;
    assert_eq!(
        settled_reason(&shared, &ProviderKind::Codex, channel).await,
        "closed"
    );
    let next = rig.root.path().join("new.jsonl");
    let mut header = header;
    header["payload"]["id"] = "replacement".into();
    write(&next, &[header, codex_event("task_complete", Some("A"))]);
    let proposal = p5::Proposal {
        channel_id: channel,
        provider: "codex",
        tmux_session: &session,
        session_id: Some("replacement"),
        path: next.to_str().unwrap(),
        replaced: Some((old.to_str().unwrap(), Some("parent"))),
        cause: p5::CauseSource::Hook(p5::BindingCause::Startup),
        hook: None,
    };
    let source = source_id_for("replacement", &next).unwrap();
    assert_eq!(
        p5::record_verified(&proposal, &source).unwrap(),
        p5::Committed::Appended
    );
    assert_eq!(*p5::subscribe_binding_events(channel).unwrap().borrow(), 2);
    register_tmux_runtime_binding(
        &session,
        TuiRuntimeBinding::codex(&next, Some("replacement".into()), 0, (None, None)),
    );
    let reason = settled_reason(&shared, &ProviderKind::Codex, channel).await;
    gate(&shared, &ProviderKind::Codex, channel, false).await;
    assert_eq!(reason, "no_turn_boundary");
    write(
        &next,
        &[
            codex_event("task_started", Some("B")),
            codex_event("task_complete", Some("B")),
        ],
    );
    assert_eq!(
        settled_reason(&shared, &ProviderKind::Codex, channel).await,
        "closed"
    );
}
