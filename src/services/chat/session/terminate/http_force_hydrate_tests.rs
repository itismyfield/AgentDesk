use super::super::super::Node;
use super::*;
use crate::services::turn_orchestrator::QueuePersistenceContext;

const FOREIGN_TOKEN: &str = "foreign-registry";

fn own_file(token: &str) -> std::path::PathBuf {
    crate::services::turn_orchestrator::pending_queue_file_path(
        &ProviderKind::Claude,
        token,
        channel(),
    )
    .unwrap()
}

async fn filed_elsewhere(token: &str) {
    let handle = ChannelMailboxRegistry::default().handle(channel());
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
    let (path, namespace) = v2_queue(&persistence, channel()).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    handle
        .v2_admit_ticket(pending(61, test_queue::ORIGINAL), "elsewhere".into())
        .await
        .unwrap();
}

#[test]
fn e07_force_absorbs_unhydrated_own_queue_pg() {
    let name = "e07_force_absorbs_unhydrated_own_queue_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        for row in [
            "ownerless-own",
            "ownerless-own-idle",
            "ownerless-no-file",
            "ownerless-no-file-idle",
            "foreign",
            "corrupt",
            "unsupported",
            "adopted",
        ] {
            let mut node = Node::bind(&rig, hosted::HostedState::Bound, None).await;
            let own = node.shared.token_hash.clone();
            let mailbox = node.shared.mailbox(channel());
            let token = if row == "foreign" {
                let key = node.key.replacen(&own, FOREIGN_TOKEN, 1);
                node.sql(
                    "UPDATE sessions SET session_key=$2 WHERE session_key=$1",
                    Some(&key),
                )
                .await;
                node.key = key;
                filed_elsewhere(FOREIGN_TOKEN).await;
                FOREIGN_TOKEN.to_string()
            } else if matches!(row, "corrupt" | "unsupported") {
                let path = own_file(&own);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(
                    path,
                    if row == "corrupt" {
                        &b"{"[..]
                    } else {
                        &b"[]"[..]
                    },
                )
                .unwrap();
                own
            } else {
                if !row.starts_with("ownerless-no-file") {
                    filed_elsewhere(&own).await;
                }
                if row == "adopted" {
                    let p = QueuePersistenceContext::new(&ProviderKind::Claude, &own, None);
                    let (path, namespace) = v2_queue(&p, channel()).unwrap();
                    mailbox.v2_adopt(path, namespace).await.unwrap();
                }
                own
            };
            if !row.ends_with("-idle") {
                node.start(51, "turn-a").await;
            }
            let ownerless = mailbox.v2_request(|slot| Ok(slot.is_none())).await;
            assert_eq!(ownerless.unwrap(), row != "adopted", "{row}");
            let path = own_file(&token);
            let before = std::fs::read(&path).ok();
            let (status, reply) = node.cancel().await;
            let recorded = node.effects(&rig).await.dead_lettered;
            if row == "adopted" || row.starts_with("ownerless-") {
                let queued: &[u64] = if before.is_some() { &[61] } else { &[] };
                assert_eq!(status, StatusCode::OK, "{row}: {reply}");
                assert_purged(&reply, queued, row);
                assert_eq!(recorded, dead(queued), "{row}: the removal is recorded");
                assert_eq!(actor(&mailbox).await, (vec![], None), "{row}");
                assert!(restarted(&token).await.is_empty(), "{row}");
            } else {
                assert_eq!(
                    termination(status, &reply),
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        result("retired", "retired")
                    ),
                    "{row}: {reply}"
                );
                assert!(recorded.is_empty(), "{row}: {recorded:?}");
                assert_eq!(std::fs::read(&path).ok(), before, "{row}: bytes kept");
                assert!(actor(&mailbox).await.0.is_empty());
            }
            node.finish().await;
        }
    });
}
