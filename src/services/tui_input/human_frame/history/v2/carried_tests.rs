use super::*;
use crate::config::TestRuntimeRootGuard;
use std::io::Write;

struct Fixture {
    _guard: TestRuntimeRootGuard,
    _root: tempfile::TempDir,
    transcript: PathBuf,
    registry: Registry,
    frame: String,
}

impl Fixture {
    fn new() -> Self {
        let guard = TestRuntimeRootGuard::new();
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("native.jsonl");
        std::fs::write(&transcript, "").unwrap();
        Self {
            _guard: guard,
            _root: root,
            transcript,
            registry: Registry::runtime().unwrap(),
            frame: crate::services::tui_input::human_frame::idle("ann", "7", "same body"),
        }
    }

    fn register(&self, primary: u64) -> Value {
        let key = json!({"identity":{"primary":primary,"queued_generation":1,
            "sources":[{"message_id":primary,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{primary}"),"provider":"claude",
                "target":{"host":"tmux","owner":"carried-pane","root":"/tmp","execution_nonce":"execution"},
                "source":{"kind":"existing","session_id":"native","transcript":self.transcript,
                    "file":file_id(&std::fs::metadata(&self.transcript).unwrap()),"offset":self.len()}}});
        self.registry
            .prepare(
                "channel",
                &json!({"identity":key["identity"],
            "attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":self.frame}}),
            )
            .unwrap();
        key
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.transcript).unwrap().len()
    }

    fn user(&self, uuid: &str) -> Value {
        json!({"type":"user","uuid":uuid,"sessionId":"native",
            "message":{"role":"user","content":self.frame}})
    }

    fn append(&self, record: &Value) -> (u64, u64) {
        let start = self.len();
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&self.transcript)
                .unwrap(),
            "{record}"
        )
        .unwrap();
        (start, self.len())
    }

    /// Written by the production encoder: readers outside a scope know V2 by its leading bytes.
    fn edit(&self, apply: impl FnOnce(&mut Value)) {
        let mut value = self.registry.json().unwrap();
        apply(&mut value);
        let snapshot: Snapshot = serde_json::from_value(value).unwrap();
        std::fs::write(path().unwrap(), serde_json::to_string(&snapshot).unwrap()).unwrap();
    }

    /// The first live registration as stored before the volume got another device number.
    fn renumber(&self) {
        self.edit(|s| {
            let entry = &mut s["live"][0];
            let dev = entry["file"][0].as_u64().unwrap() ^ 1;
            entry["file"][0] = json!(dev);
            entry["registration"]["source"]["file"][0] = json!(dev);
            entry["registration"]["key"]["attempt"]["source"]["file"][0] = json!(dev);
        });
    }

    fn lookup(&self, primary: u64) -> Option<Consumed> {
        lookup(
            primary,
            "channel",
            "carried-pane",
            "native",
            &self.transcript,
            self.len(),
        )
    }

    fn assert_user(&self, primary: u64, uuid: &str, range: (u64, u64)) {
        let Some(Consumed::User { row }) = self.lookup(primary) else {
            panic!("registered actual user must be consumed");
        };
        assert_eq!(row.namespace, "channel");
        assert_eq!(row.key["identity"]["primary"], primary);
        assert_eq!(row.source.transcript, self.transcript);
        assert_eq!(row.source.target["execution_nonce"], "execution");
        assert_eq!(row.uuid, uuid);
        assert_eq!(row.range, range);
        assert_eq!(
            row.file,
            file_id(&std::fs::metadata(&self.transcript).unwrap())
        );
        let raw = std::fs::read(&self.transcript).unwrap();
        assert_eq!(
            row.row_digest,
            blake3::hash(&raw[range.0 as usize..range.1 as usize])
                .to_hex()
                .as_str()
        );
        assert_eq!(
            row.frame_digest,
            blake3::hash(self.frame.as_bytes()).to_hex().as_str()
        );
    }
}

#[test]
fn carried_wrapped_user_verifies_exact_frame_bytes() {
    let f = Fixture::new();
    f.register(100);
    let mut record = f.user("actual-a");
    record["message"]["content"] = json!(format!(
        "\n\n<pasted_content id=\"cafe\">\n{}\n</pasted_content id=\"cafe\">\n",
        f.frame
    ));
    let range = f.append(&record);
    f.assert_user(100, "actual-a", range);
}

#[test]
fn same_frame_rows_keep_their_owners_across_a_device_renumber() {
    use super::super::super::{RowOwner, discord_owner_attempt, row_owner};
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    f.renumber();
    f.register(200);
    f.append(&f.user("actual-b"));
    for (row, nonce) in [("actual-a", "attempt-100"), ("actual-b", "attempt-200")] {
        let owner = row_owner(
            "claude",
            "carried-pane",
            std::slice::from_ref(&f.frame),
            row,
        );
        assert_eq!(owner, RowOwner::User(nonce.into()));
        let ours = discord_owner_attempt("carried-pane", "native", &f.transcript, nonce);
        assert_eq!(ours, Ok(true), "{nonce}");
    }
}

#[test]
fn carried_human_command_has_separate_evidence() {
    let f = Fixture::new();
    f.register(100);
    let range = f.append(
        &json!({"type":"attachment","uuid":"command-a","sessionId":"native",
        "attachment":{"type":"queued_command","commandMode":"prompt","prompt":f.frame}}),
    );
    let Some(Consumed::Command { row }) = f.lookup(100) else {
        panic!("human queued command must have command evidence");
    };
    assert_eq!(row.range, range);
    assert_eq!(row.uuid, "command-a");
}

#[test]
fn carried_duplicate_primary_is_preserved_before_owner_filtering() {
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    f.edit(|s| {
        let mut duplicate = s["live"][0]["registration"].clone();
        duplicate["namespace"] = json!("foreign-channel");
        duplicate["key"]["attempt"]["nonce"] = json!("foreign-attempt");
        s["planned"].as_array_mut().unwrap().push(duplicate);
    });
    assert!(
        f.lookup(100).is_none(),
        "duplicate primary cannot be hidden by filtering"
    );
}

#[test]
fn carried_competitor_sidechain_cannot_give_actual_b_to_a() {
    let f = Fixture::new();
    f.register(200);
    f.append(&json!({"type":"progress"}));
    f.register(100);
    let mut sidechain = f.user("sidechain-b");
    sidechain["isSidechain"] = json!(true);
    f.append(&sidechain);
    f.append(&f.user("actual-b"));
    assert!(
        f.lookup(100).is_none(),
        "actual B cannot become A after a sidechain row"
    );
}

#[test]
fn carried_pairing_keeps_consumption_before_a_offset() {
    let f = Fixture::new();
    f.register(200);
    f.append(&f.user("actual-b"));
    f.register(100);
    let range = f.append(&f.user("actual-a"));
    f.assert_user(100, "actual-a", range);
}

#[test]
fn carried_cap_truncated_scan_discards_early_match() {
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    let filler = json!({"type":"progress","padding":"x".repeat(CAP as usize)});
    f.append(&filler);
    assert!(
        f.lookup(100).is_none(),
        "early match cannot bypass the full scan cap"
    );
}

#[test]
fn carried_invalid_source_owner_path_inode_and_frame_are_preserved() {
    for field in [
        "owner",
        "path",
        "inode",
        "hash",
        "execution",
        "provider",
        "offset",
    ] {
        let f = Fixture::new();
        f.register(100);
        f.append(&f.user("actual-a"));
        f.edit(|s| {
            let e = &mut s["live"][0];
            match field {
                "owner" => e["registration"]["source"]["target"]["owner"] = json!("other"),
                "path" => e["path"] = json!(f.transcript.with_extension("foreign")),
                "inode" => e["file"][1] = json!(0),
                "hash" => e["hash"] = json!("wrong"),
                "execution" => e["registration"]["source"]["target"]["execution_nonce"] = json!(""),
                "provider" => e["registration"]["key"]["attempt"]["provider"] = json!("codex"),
                "offset" => e["offset"] = json!(1),
                _ => unreachable!(),
            }
        });
        assert!(f.lookup(100).is_none(), "invalid {field}");
    }
}
