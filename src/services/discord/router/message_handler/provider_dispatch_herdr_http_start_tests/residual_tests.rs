use super::*;
use discord::recovery_engine::herdr_row_end::{row_end_hook_tests, row_end_pass};
use std::io::Write;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Case {
    Residual,
    Posted,
    Torn,
    Delayed,
    Replaced,
    Mixed,
}

impl Case {
    pub(super) async fn run(
        self,
        fx: &Fixture,
        intake: &Intake,
        started: &Started,
        app: &Router,
        gate: &OutputGate,
    ) {
        let actor = intake.mailbox.cancel_token().await.unwrap().unwrap();
        let before = fx.rig.sends().len();
        let path = &started.path;
        let answer = |letter: &str| {
            json!({"type":"assistant","uuid":uuid(),"sessionId":started.session,
            "timestamp":chrono::Utc::now().to_rfc3339(),"apiBlockIndex":0,
            "message":{"id":uuid(),"role":"assistant","stop_reason":null,
            "content":[{"type":"text","text":format!("HTTP session answered {letter}")}]}})
        };
        let posts = || intake.posts.to(CHANNEL);
        let notices = || {
            intake
                .mock
                .delivered_texts()
                .iter()
                .filter(|text| text.contains("공급자 프로세스가 종료") || text.contains("재시작"))
                .count()
        };
        let root = crate::config::runtime_root().unwrap();
        let ends =
            || crate::services::tui_o::store::restart_end::read_durable(&root, CHANNEL).unwrap();
        if matches!(self, Self::Posted | Self::Torn | Self::Residual) {
            append(path, &[answer("A")]);
            let through = path.metadata().unwrap().len();
            let delivered = discord::recovery_engine::o_delivery_progress::o_delivered_through;
            tokio::time::timeout(LIMIT, async {
                while delivered(ChannelId::new(CHANNEL), path, through)
                    .await
                    .is_err()
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(posts(), ["HTTP session answered A"]);
        }
        if self == Self::Delayed {
            gate.held.store(true, Ordering::SeqCst);
            append(path, &[answer("B")]);
            tokio::time::timeout(LIMIT, gate.entered.notified())
                .await
                .unwrap();
            let next = call_source(app, "start", "pending-behind-output", "api").await;
            assert_eq!(next.0, StatusCode::OK, "{}", next.1);
        } else if self == Self::Torn {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            let tail = answer("B").to_string();
            file.write_all(&tail.as_bytes()[..tail.len() - 1]).unwrap();
        } else if self != Self::Posted {
            if self == Self::Replaced {
                let old = path.with_extension("previous");
                std::fs::rename(path, &old).unwrap();
                std::fs::copy(old, path).unwrap();
            }
            if self == Self::Mixed {
                let other = json!({"type":"user","uuid":uuid(),"sessionId":started.session,
                    "timestamp":chrono::Utc::now().to_rfc3339(),"message":{"role":"user","content":"different prompt"}});
                append(path, &[other]);
            }
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            write!(file, "{}", answer("B")).unwrap();
        }
        let context = super::super::super::context_of("0123456789abcdef0123456789abcdef");
        fx.rig.show_panes(&[PANE]);
        fx.rig
            .foreground(&[session_host::herdr_socket_rig_tests::SHELL]);
        fx.rig.provider_seen(&context, false);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _hook = row_end_hook_tests::on_while("live_after_end", move || {
            let _ = tx.send(());
            Box::pin(async {})
        });
        let pass = || row_end_pass(&intake.shared, &ProviderKind::Claude);
        tokio::time::timeout(LIMIT, async {
            loop {
                pass().await;
                row_end_hook_tests::settled_tasks().await;
                if rx.try_recv().is_ok() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if matches!(self, Self::Replaced | Self::Mixed | Self::Delayed) {
            assert_eq!(notices(), 0);
            assert!(posts().is_empty());
            assert_eq!(fx.rig.sends().len(), before);
            assert!(!actor.is_completion_cleanup() && !actor.cancelled.load(Ordering::SeqCst));
            assert!(
                intake
                    .mailbox
                    .cancel_token()
                    .await
                    .unwrap()
                    .is_some_and(|token| Arc::ptr_eq(&token, &actor))
            );
            if self != Self::Delayed {
                assert!(ends().is_empty());
                return;
            }
            gate.open();
        }
        tokio::time::timeout(LIMIT, async {
            while !actor.is_completion_cleanup() {
                pass().await;
                row_end_hook_tests::settled_tasks().await;
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        pass().await;
        row_end_hook_tests::settled_tasks().await;
        assert_eq!(
            notices(),
            usize::from(matches!(self, Self::Posted | Self::Torn))
        );
        match self {
            Self::Residual => assert_eq!(
                posts(),
                ["HTTP session answered A", "HTTP session answered B"]
            ),
            Self::Posted | Self::Torn => assert_eq!(posts(), ["HTTP session answered A"]),
            Self::Delayed => assert_eq!(posts(), ["HTTP session answered B"]),
            _ => unreachable!(),
        }
    }
}

#[test]
fn residual_after_posted_prefix_at_json_eof_pg() {
    execution_gone(None, false, Some(Case::Residual));
}

#[test]
fn residual_fully_posted_turn_gets_one_exit_notice_pg() {
    for case in [Case::Posted, Case::Torn] {
        execution_gone(None, false, Some(case));
    }
}

#[test]
fn residual_pending_post_holds_queued_input_pg() {
    execution_gone(None, false, Some(Case::Delayed));
}

#[test]
fn residual_replaced_or_mixed_source_is_held_pg() {
    for case in [Case::Replaced, Case::Mixed] {
        execution_gone(None, false, Some(case));
    }
}
