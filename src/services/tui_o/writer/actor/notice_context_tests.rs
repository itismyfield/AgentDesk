use super::*;
use history::notice_owner::{Batch, Decision, context_observation_tests as io};

struct Fixture {
    actor: Host,
    resumed: PreparedIncarnation,
    paths: Vec<PathBuf>,
    frame: String,
    origin: Box<crate::services::tui_o::writer::input_notices::NoticeOrigin>,
    case: Case,
}

impl Fixture {
    async fn new(rows: usize) -> Self {
        Self::with_paths(rows, 1).await
    }

    async fn with_paths(rows: usize, paths: usize) -> Self {
        let case = Case::new("context-observations");
        launch(&case, false, "native");
        let mut actor = case.open();
        case.run(&mut actor).await;
        let resumed = launch(&case, true, "native");
        let mut launches = vec![resumed.context.clone()];
        for _ in 1..paths {
            launches.push(
                PreparedIncarnation::prepare_at(
                    "claude",
                    &case.logical,
                    Some(CHANNEL),
                    Some("native"),
                    true,
                    None,
                )
                .unwrap()
                .context,
            );
        }
        let paths = launches
            .iter()
            .map(|context| {
                crate::services::tui_prompt_dedupe::binding_context::context_path(
                    "claude",
                    &context.execution_nonce,
                )
                .unwrap()
            })
            .collect();
        let frame = case.frame();
        register_current(&case, &frame);
        let path = crate::config::runtime_root()
            .unwrap()
            .join("runtime/injected_frames.json");
        let mut history: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let seed = history["live"][0].clone();
        let mut registrations = vec![seed.clone()];
        for n in 1..rows {
            let mut row = seed.clone();
            let hash = format!("{n:064x}");
            row["id"] = format!("context-{n}").into();
            for key in ["hash", "body_hash", "class_hash"] {
                row[key] = hash.clone().into();
                row["registration"]["frame"][key] = hash.clone().into();
            }
            let key = &mut row["registration"]["key"];
            key["attempt"]["nonce"] = format!("context-{n}").into();
            key["identity"]["primary"] = (10_000 + n).into();
            key["identity"]["sources"][0]["message_id"] = (10_000 + n).into();
            let launch = &launches[n % launches.len()];
            row["registration"]["key"]["attempt"]["target"]["execution_nonce"] =
                launch.execution_nonce.clone().into();
            row["registration"]["source"]["target"] =
                row["registration"]["key"]["attempt"]["target"].clone();
            registrations.push(row);
        }
        history["live"] = registrations.into();
        std::fs::write(&path, serde_json::to_vec(&history).unwrap()).unwrap();
        filetime::set_file_mtime(
            &path,
            filetime::FileTime::from_system_time(
                std::time::SystemTime::now() - std::time::Duration::from_secs(60),
            ),
        )
        .unwrap();
        case.input("context-owned", &frame);
        actor
            .refresh_for_test(ShadowProvider::Claude)
            .await
            .unwrap();
        actor.read_sources_for_test();
        let origin = actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .input_notices()
            .evidence
            .values()
            .find(|e| e.unit_key.as_ref() == Some(&input_key("context-owned")))
            .unwrap()
            .origin
            .clone()
            .unwrap();
        Self {
            case,
            actor,
            resumed,
            paths,
            frame,
            origin,
        }
    }

    fn decision(&self, batch: &Batch) -> Decision {
        batch.decision_for_test(&self.origin, "context-owned", &self.frame)
    }
}

#[tokio::test(start_paused = true)]
async fn notice_owner_changed_context_only_withholds_its_own_registered_frames() {
    let mut fixture = Fixture::with_paths(64, 2).await;
    let other = fixture.paths[1].clone();
    let hook = io::mutate_once(io::Stage::BeforeValidate, move |_| {
        std::fs::remove_file(other).unwrap();
    });
    let batch = Batch::prepare(fixture.actor.writer_mut_for_test().store());
    assert!(hook.fired());
    assert_eq!(fixture.decision(&batch), Decision::Owned);
}
