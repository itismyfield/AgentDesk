use super::*;
use crate::services::tui_o::store::ledger::{
    LocalRetryMark, PieceDisposition, prepared_payloads_for_test,
};
use crate::services::tui_o::store::tool_card_switch::Level;

fn tool(id: &str, name: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "cwd": "/work", "message": {"id": id, "content": [{
            "type": "tool_use", "id": format!("tool-{id}"), "name": name,
            "input": {"command": "cargo check", "file_path": "/work/src/lib.rs"}
        }]}
    }))
}

fn result(id: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "user", "uuid": format!("result-{id}"), "message": {"content": [{
            "type": "tool_result", "tool_use_id": format!("tool-{id}"),
            "is_error": false, "content": "private tool output"
        }]}
    }))
}

fn body(id: &str) -> CapturedRecord {
    captured(serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "message": {"id": id, "content": [{"type": "text", "text": "answer"}]}
    }))
}

fn tool_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0"),
        kind: UnitKind::Tool,
        ..unit("")
    }
}

fn card_key(id: &str) -> UnitKey {
    UnitKey {
        native_key: format!("{id}:0#card"),
        ..tool_key(id)
    }
}

fn deriver(writer: &mut Writer, enabled: Arc<AtomicBool>) -> UnitDeriver {
    let ledger = writer.store().ledger();
    UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
        .with_tool_cards(pieces::ToolCardInputs {
            known: ledger.non_card_tool_keys(),
            recorded_cards: Default::default(),
            switch: Arc::new(move || enabled.load(Ordering::SeqCst).into()),
        })
        .restore_tool_cards(ledger)
}

fn card(items: &[Derived]) -> PieceWork {
    let cards: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) if piece.unit_key.native_key.ends_with("#card") => {
                Some(piece.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "{items:?}");
    cards.into_iter().next().unwrap()
}

async fn recorded_card_survives_off_restart() {
    let harness = Harness::new();
    harness.gate.acquired();
    let channel = Arc::new(AtomicBool::new(true));
    let mut writer = harness.writer();
    let mut before = deriver(&mut writer, channel.clone());
    let excluded = before.derive(&tool("m1", "Bash"));
    deliver_all(&mut writer, &excluded).await;
    assert_eq!(
        writer.store().ledger().excluded(&tool_key("m1")),
        Some(pieces::TOOL_CALL_CARD)
    );
    channel.store(false, Ordering::SeqCst);
    drop((writer, before));
    let mut writer = harness.writer();
    let mut replay = deriver(&mut writer, channel);
    for record in [tool("m1", "Bash"), result("m1")] {
        deliver_all(&mut writer, &replay.derive(&record)).await;
    }
    let closing = replay.derive(&body("m2"));
    assert_eq!(card(&closing).unit_key, card_key("m1"));
    deliver_all(&mut writer, &closing).await;
    let next = replay.derive(&tool("m3", "Read"));
    assert!(
        matches!(next.as_slice(), [Derived::Excluded { unit_key, reason }]
        if *unit_key == tool_key("m3") && reason == pieces::TOOL_CALL_PANEL)
    );
    deliver_all(&mut writer, &next).await;
    assert_eq!(harness.port.posts().len(), 2);
    assert_eq!(harness.port.posts()[1], "answer");
    let ledger = writer.store().ledger();
    assert_eq!(
        ledger.latest_piece(&card_key("m1"), 0).unwrap().1.outcome,
        Some(PieceOutcome::Posted(1000))
    );
    drop(writer);
    let mut writer = harness.writer();
    let mut replay = deriver(&mut writer, Arc::new(AtomicBool::new(false)));
    for record in [
        tool("m1", "Bash"),
        result("m1"),
        body("m2"),
        tool("m3", "Read"),
    ] {
        deliver_all(&mut writer, &replay.derive(&record)).await;
    }
    assert_eq!(
        harness.port.posts().len(),
        2,
        "second restart must not duplicate the card"
    );

    let pending = tool("pending", "Read");
    let mut active = repl_stream(&mut writer, Level::Detail);
    deliver_all(&mut writer, &active.derive(&pending)).await;
    let expected = card(&active.derive(&body("after-pending")));
    for entry in std::mem::take(&mut active.cards.as_mut().unwrap().entries) {
        writer.record(entry.into()).unwrap();
    }
    drop((active, writer));

    let mut writer = harness.writer();
    let mut restored = repl_stream(&mut writer, Level::Off);
    assert!(restored.derive(&tool("m1", "Bash")).is_empty());
    let resumed = restored.derive(&pending);
    assert_eq!(card(&resumed), expected);
    deliver_all(&mut writer, &resumed).await;
    assert!(restored.derive(&pending).is_empty());
    assert_eq!(harness.port.posts().len(), 3);

    let later = tool("later", "Bash");
    let mut active = repl_stream(&mut writer, Level::Detail);
    deliver_all(&mut writer, &active.derive(&later)).await;
    let mut refreshed = repl_stream(&mut writer, Level::Off);
    assert!(refreshed.derive(&pending).is_empty());
    for (stream, reason) in [
        (&mut restored, pieces::TOOL_CALL_PANEL),
        (&mut refreshed, pieces::TOOL_CALL_CARD),
    ] {
        assert_eq!(
            stream.derive(&later),
            [Derived::Excluded {
                unit_key: tool_key("later"),
                reason: reason.into()
            }]
        );
    }
}

fn card_plan(writer: &mut Writer, records: &[CapturedRecord], enabled: bool) -> Vec<Derived> {
    let mut replay = deriver(writer, Arc::new(AtomicBool::new(enabled)));
    records
        .iter()
        .flat_map(|record| replay.derive(record))
        .collect()
}

async fn check_card_replay(groups: Vec<Vec<&str>>, repeats: Vec<bool>, cut: usize) {
    let mut records = Vec::new();
    let mut expected = Vec::new();
    let mut repeats = repeats.into_iter();
    for (group, calls) in groups.iter().enumerate() {
        if records.len() < cut {
            expected.push(card_key(&format!("call-{group}-{}", calls.len() - 1)));
        }
        let answer = format!("answer-{group}");
        expected.push(unit(&format!("{answer}:0")));
        let events = calls.iter().enumerate().flat_map(|(index, name)| {
            let id = format!("call-{group}-{index}");
            [tool(&id, name), result(&id)]
        });
        for record in events.chain([body(&answer)]) {
            if repeats.next().unwrap() {
                records.push(record.clone());
            }
            records.push(record);
        }
    }

    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let prefix = card_plan(&mut writer, &records[..cut], true);
    deliver_all(&mut writer, &prefix).await;
    drop(writer);

    let mut writer = harness.writer();
    let plan = card_plan(&mut writer, &records, false);
    assert_eq!(plan, card_plan(&mut writer, &records, false));
    let mut unique = records.clone();
    unique.dedup();
    assert_eq!(plan, card_plan(&mut writer, &unique, false));
    let pieces: Vec<_> = plan
        .iter()
        .filter_map(|item| match item {
            Derived::Piece(piece) => Some(piece),
            _ => None,
        })
        .collect();
    assert_eq!(
        pieces
            .iter()
            .map(|piece| piece.unit_key.clone())
            .collect::<Vec<_>>(),
        expected
    );
    deliver_all(&mut writer, &plan).await;
    let posts = harness.port.posts();
    assert_eq!(
        posts,
        pieces
            .iter()
            .map(|piece| piece.payload.as_str())
            .collect::<Vec<_>>()
    );
    for (index, key) in expected.iter().enumerate() {
        assert_eq!(
            writer
                .store()
                .ledger()
                .latest_piece(key, 0)
                .unwrap()
                .1
                .outcome,
            Some(PieceOutcome::Posted(1000 + index as u64))
        );
    }
    drop(writer);

    let mut writer = harness.writer();
    let settled = card_plan(&mut writer, &records, false);
    deliver_all(&mut writer, &settled).await;
    assert_eq!(harness.port.posts(), posts);
    assert_eq!(writer.store().ledger().violation(), None);
}

#[test]
fn a_durable_card_disposition_survives_channel_off_before_restart() {
    use proptest::prelude::*;
    use proptest::test_runner::{RngSeed, TestRunner};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    runtime.block_on(recorded_card_survives_off_restart());
    let calls = prop::collection::vec(prop::sample::select(vec!["Bash", "Read"]), 1..=3);
    let cases = prop::collection::vec(calls, 1..=3)
        .prop_flat_map(|groups| {
            let len = groups
                .iter()
                .map(|calls| calls.len() * 2 + 1)
                .sum::<usize>();
            (Just(groups), prop::collection::vec(any::<bool>(), len))
        })
        .prop_flat_map(|(groups, repeats)| {
            let len = repeats.len() + repeats.iter().filter(|&&repeat| repeat).count();
            (Just(groups), Just(repeats), 0..=len)
        });
    TestRunner::new(ProptestConfig {
        cases: 24,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        ..Default::default()
    })
    .run(&cases, |(groups, repeats, cut)| {
        runtime.block_on(check_card_replay(groups, repeats, cut));
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}

#[tokio::test(start_paused = true)]
async fn replayed_exclusions_share_reason_storage_and_preserve_card_disposition() {
    use crate::services::tui_o::repost::{admission::posted_receipts, identity::piece_of};
    use crate::services::tui_o::store::ledger::LedgerState;

    let harness = Harness::new();
    harness.gate.acquired();
    let records = [
        tool("first", "Bash"),
        result("first"),
        tool("second", "Read"),
        result("second"),
        body("answer"),
    ];
    let mut writer = harness.writer();
    let mut before = deriver(&mut writer, Arc::new(AtomicBool::new(true)));
    for record in &records {
        deliver_all(&mut writer, &before.derive(record)).await;
    }
    let legacy = tool_key("legacy");
    let legacy_reason = "manual policy: 보류\nkeep full detail";
    for reason in [pieces::TOOL_CALL_CARD, legacy_reason] {
        writer
            .store()
            .append_ledger(LedgerEntry::Excluded {
                unit_key: legacy.clone(),
                reason: reason.into(),
                settled_coord: None,
            })
            .unwrap();
    }
    let receipts = |ledger: &LedgerState| {
        let body = ledger.piece(1).unwrap();
        posted_receipts([body], &[piece_of(body).unwrap()].into())
    };
    let before_receipts = receipts(writer.store().ledger());
    assert_eq!(before_receipts.len(), 1);
    let before_posts = harness.port.posts();
    assert_eq!(before_posts.len(), 2);
    drop((writer, before));

    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    let (first, second) = (tool_key("first"), tool_key("second"));
    assert_eq!(ledger.excluded_count_for_test(), 5);
    assert_eq!(
        ledger.card_tool_keys(),
        [first.clone(), second.clone()].into()
    );
    assert_eq!(ledger.non_card_tool_keys(), [legacy.clone()].into());
    assert_eq!(ledger.excluded(&legacy), Some(legacy_reason));
    assert_eq!(receipts(ledger), before_receipts);
    let (left, right) = (
        ledger.excluded(&first).unwrap(),
        ledger.excluded(&second).unwrap(),
    );
    assert_eq!(left, pieces::TOOL_CALL_CARD);
    let shared = std::ptr::eq(left, right);

    let mut replay = deriver(&mut writer, Arc::new(AtomicBool::new(false)));
    for record in &records {
        deliver_all(&mut writer, &replay.derive(record)).await;
    }
    assert_eq!(harness.port.posts(), before_posts, "duplicate replay posts");
    assert!(
        shared,
        "replayed card reasons must share their backing string"
    );
}

#[tokio::test(start_paused = true)]
async fn claude_repl_card_hides_only_empty_successful_poll() {
    let harness = Harness::new();
    harness.gate.acquired();
    let enabled = Arc::new(AtomicBool::new(true));
    let code_tool = |id, name, input| {
        let record = tool(id, name);
        let mut value: serde_json::Value = serde_json::from_slice(&record.line).unwrap();
        value["replMode"] = true.into();
        value["message"]["content"][0]["input"] = input;
        captured(value)
    };
    let poll = |id| code_tool(id, "Poll", serde_json::json!({}));
    let mut failed: serde_json::Value = serde_json::from_slice(&result("failed").line).unwrap();
    failed["message"]["content"][0]["is_error"] = true.into();
    let records = [
        code_tool(
            "repl",
            "REPL",
            serde_json::json!({"description": "Inspect writer output", "code": "private code"}),
        ),
        result("repl"),
        code_tool(
            "secret",
            "REPL",
            serde_json::json!({"description": "api_key=REPL_CREDENTIAL_SENTINEL"}),
        ),
        result("secret"),
        poll("failed"),
        captured(failed),
        poll("pending"),
        poll("hidden"),
        result("hidden"),
        body("code-body"),
        poll("empty"),
        result("empty"),
        captured(serde_json::json!({
            "type": "user", "uuid": "prompt", "message": {"content": "continue"}
        })),
        tool("bash", "Bash"),
        result("bash"),
        tool("read", "Read"),
        result("read"),
        body("normal-body"),
    ];
    let mut writer = harness.writer();
    let mut before = deriver(&mut writer, enabled.clone());
    for record in &records {
        deliver_all(&mut writer, &before.derive(record)).await;
    }
    let expected = [
        "-# ▸ REPL  Inspect writer output  ✓\n-# ▸ REPL  ✓\n-# ▸ Poll  ✗\n-# ▸ Poll  ?",
        "answer",
        "-# ▸ Bash  cargo check  ✓\n-# ▸ Read  src/lib.rs  ✓",
        "answer",
    ];
    assert_eq!(harness.port.posts(), expected, "Discord card projection");
    let ledger = writer.store().ledger();
    assert!(matches!(
        ledger.disposition(&card_key("hidden"), 0),
        PieceDisposition::Settled
    ));
    assert!(ledger.latest_piece(&card_key("empty"), 0).is_none());
    for id in ["hidden", "empty"] {
        assert_eq!(ledger.excluded(&tool_key(id)), Some(pieces::TOOL_CALL_CARD));
    }

    let legacy = [poll("legacy"), result("legacy")];
    for record in &legacy {
        deliver_all(&mut writer, &before.derive(record)).await;
    }
    let ledger = writer.store().ledger();
    let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
    let saved = "-# ▸ Poll  ✓";
    writer
        .store()
        .append_ledger(LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            summary: None,
            notice_origin: None,
            nonce: None,
            local_retry: Some(LocalRetryMark::Budget),
            serial,
            unit_key: card_key("legacy"),
            piece_index: 0,
            payload: saved.into(),
            anchor_id,
            epoch: 1,
        })
        .unwrap();
    harness.port.say(BOT, saved);
    drop((writer, before));

    for _ in 0..2 {
        let mut writer = harness.writer();
        let mut replay = deriver(&mut writer, enabled.clone());
        for record in records.iter().chain(&legacy).chain([&body("legacy-body")]) {
            deliver_all(&mut writer, &replay.derive(record)).await;
        }
        let ledger = writer.store().ledger();
        let prepared = ledger.piece(serial).unwrap();
        let payloads = prepared_payloads_for_test(&ledger_path(&harness));
        assert_eq!(payloads[&serial].as_bytes(), saved.as_bytes());
        assert!(
            matches!(&prepared.outcome, Some(PieceOutcome::Unresolved(reason)) if reason.as_str() == "tool line missed at restart without message ID")
        );
        assert!(ledger.tool_card_message(&card_key("legacy")).is_none());
        assert_eq!(ledger.violation(), None);
    }
    assert_eq!(
        harness.port.posts(),
        [expected.as_slice(), &["answer"]].concat()
    );
    let history = harness.port.history.lock().unwrap();
    assert_eq!(history.iter().filter(|m| m.content == saved).count(), 1);
}

#[tokio::test(start_paused = true)]
async fn secret_corpus_672_actual_card_posts_hide_sentinels_and_error_result_bodies() {
    let cases: &[(&str, &[&str])] = &[
        (
            "curl -H 'Authorization: Basic dXNlcjpwYXNz' https://example.test",
            &["dXNlcjpwYXNz"],
        ),
        (
            "curl -H 'aUtHoRiZaTiOn: Bearer HEADERLEAK' https://example.test",
            &["HEADERLEAK"],
        ),
        (
            "curl -H 'Authorization: CUSTOMLEAK' https://example.test",
            &["CUSTOMLEAK"],
        ),
        ("echo Basic BASIC_LEAK", &["BASIC_LEAK"]),
        ("echo Bearer BEARER_LEAK", &["BEARER_LEAK"]),
        (
            "mysql --password 'FLAG_HEAD FLAG_TAIL'",
            &["FLAG_HEAD", "FLAG_TAIL"],
        ),
        ("mysql -pSHORTPWD", &["SHORTPWD"]),
        (
            "cat '/Users/SPACE_HEAD SPACE_TAIL/file.rs'",
            &["SPACE_HEAD", "SPACE_TAIL"],
        ),
        (
            "mysql --pass\"word\" OBFUSCATED_VALUE",
            &["OBFUSCATED_VALUE"],
        ),
        ("echo to\"ken\"=OBFUSCATED_TOKEN", &["OBFUSCATED_TOKEN"]),
        ("echo gh\"p\"_QUOTE_LEAK9", &["QUOTE_LEAK9"]),
        (
            "curl ht\"tps\"://QUOTE_USER:QUOTE_PASS@example.test/path",
            &["QUOTE_USER", "QUOTE_PASS"],
        ),
        ("cat /Us\"ers\"/FAKE_ACCOUNT/file.rs", &["FAKE_ACCOUNT"]),
        (
            "mysql --PaSsWoRd='FLAG_HEAD'\"FLAG_TAIL\"",
            &["FLAG_HEAD", "FLAG_TAIL"],
        ),
        (
            "echo \"token=WRAPPED_HEAD WRAPPED_TAIL\"",
            &["WRAPPED_HEAD", "WRAPPED_TAIL"],
        ),
        (
            "password = 'SPACED_HEAD SPACED_TAIL' echo safe",
            &["SPACED_HEAD", "SPACED_TAIL"],
        ),
        ("passwd PASSWD_LEAK", &["PASSWD_LEAK"]),
        ("token=TOKEN_LEAK", &["TOKEN_LEAK"]),
        ("api_key=API_LEAK", &["API_LEAK"]),
        ("secret=SECRET_LEAK", &["SECRET_LEAK"]),
        (
            "export SERVICE_KEY=ENV_KEY_LEAK echo safe",
            &["ENV_KEY_LEAK"],
        ),
        ("export SERVICE_TOKEN=ENV_TOKEN_LEAK", &["ENV_TOKEN_LEAK"]),
        (
            "export SERVICE_SECRET=ENV_SECRET_LEAK",
            &["ENV_SECRET_LEAK"],
        ),
        (
            "export MY_PASSWORD_VALUE=ENV_PASSWORD_LEAK",
            &["ENV_PASSWORD_LEAK"],
        ),
        (
            "curl https://SHORTUSER:SHORTPASS@example.test/path",
            &["SHORTUSER", "SHORTPASS"],
        ),
        (
            "curl 'https://example.test/path?X-Amz-Signature=AMZLEAK&sig=SIGLEAK&token=QUERYLEAK'",
            &["AMZLEAK", "SIGLEAK", "QUERYLEAK"],
        ),
        ("echo ghp_ShortFakeLeak9", &["ghp_ShortFakeLeak9"]),
        ("echo gho_ShortFakeLeak9", &["gho_ShortFakeLeak9"]),
        (
            "echo github_pat_ShortFakeLeak9",
            &["github_pat_ShortFakeLeak9"],
        ),
        ("echo sk-FakeLeak123", &["sk-FakeLeak123"]),
        ("echo sk-ant-FakeLeak123", &["sk-ant-FakeLeak123"]),
        ("echo xoxb-FakeLeak123", &["xoxb-FakeLeak123"]),
        ("echo xoxp-FakeLeak123", &["xoxp-FakeLeak123"]),
        ("echo AKIAFAKELEAK123", &["AKIAFAKELEAK123"]),
        ("echo ASIAFAKELEAK123", &["ASIAFAKELEAK123"]),
        ("echo AIzaFakeLeak123", &["AIzaFakeLeak123"]),
        (
            "echo eyJhbGciOiJub25lIn0.eyJpZCI6MTIzfQ.fake",
            &["eyJhbGciOiJub25lIn0", "eyJpZCI6MTIzfQ", ".fake"],
        ),
        (
            "echo abcdef0123456789abcdef0123456789",
            &["abcdef0123456789abcdef0123456789"],
        ),
        (
            "echo QWxwaGFCZXRhR2FtbWFEZWx0YUVwc2lsb24=",
            &["QWxwaGFCZXRhR2FtbWFEZWx0YUVwc2lsb24="],
        ),
        (
            "echo -----BEGIN PRIVATE KEY-----\nPEMLEAK\n-----END PRIVATE KEY-----",
            &["PEMLEAK", "BEGIN PRIVATE KEY"],
        ),
        (
            "TOKEN=$(security find-generic-password -s KEYCHAINLEAK -w)",
            &["KEYCHAINLEAK"],
        ),
        (
            "curl https://ENCUSER:ENCPASS@example.test/%67%68%70_LEAK",
            &["ENCUSER", "ENCPASS", "LEAK"],
        ),
        ("echo safe\necho SECOND_LINE_LEAK", &["SECOND_LINE_LEAK"]),
        ("cat <<EOF\nHEREDOC_LEAK\nEOF", &["HEREDOC_LEAK"]),
        (
            "echo token='UNTERMINATED_HEAD UNTERMINATED_TAIL",
            &["UNTERMINATED_HEAD", "UNTERMINATED_TAIL"],
        ),
        (
            "echo TOKEN=$'ANSI_HEAD ANSI_TAIL'",
            &["ANSI_HEAD", "ANSI_TAIL"],
        ),
        (
            "curl --header 'Cookie: COOKIE_HEAD COOKIE_TAIL'",
            &["COOKIE_HEAD", "COOKIE_TAIL"],
        ),
        (
            "curl -u admin:PairLeak9 example.test",
            &["admin", "PairLeak9"],
        ),
        (
            "curl --user admin:PairLeak9 example.test",
            &["admin", "PairLeak9"],
        ),
        ("sshpass -p CmdLeak9 ssh host", &["CmdLeak9"]),
        ("MYSQL_PWD=EnvLeak9 client", &["EnvLeak9"]),
        ("DB_PASS=EnvLeak9 client", &["EnvLeak9"]),
        ("redis-cli -a CmdLeak9", &["CmdLeak9"]),
        ("export GITLAB=glpat-SmallLeak9", &["glpat-SmallLeak9"]),
        ("htpasswd -b f admin CmdLeak9", &["CmdLeak9"]),
        (
            "echo CmdLeak9 | docker login --password-stdin",
            &["CmdLeak9"],
        ),
        ("the password is ProseLeak9", &["ProseLeak9"]),
        ("SERVICE_AUTH=EnvLeak9 client", &["EnvLeak9"]),
        ("SERVICE_CRED=EnvLeak9 client", &["EnvLeak9"]),
        ("client --api-key APILEAK9", &["APILEAK9"]),
        ("inspect glptt-SmallLeak9", &["glptt-SmallLeak9"]),
        ("inspect npm_SmallLeak9", &["npm_SmallLeak9"]),
        ("inspect pypi-SmallLeak9", &["pypi-SmallLeak9"]),
        ("inspect hf_SmallLeak9", &["hf_SmallLeak9"]),
        ("inspect xapp-SmallLeak9", &["xapp-SmallLeak9"]),
        ("inspect xoxa-SmallLeak9", &["xoxa-SmallLeak9"]),
        ("inspect xoxr-SmallLeak9", &["xoxr-SmallLeak9"]),
        ("inspect shpat_SmallLeak9", &["shpat_SmallLeak9"]),
        ("inspect SG.SmallLeak9.part", &["SG.SmallLeak9.part"]),
        ("echo $HOME ${PROJECT} ghp_RefLeak9", &["ghp_RefLeak9"]),
        ("DB_PASS=RefLeak9 echo $HOME", &["RefLeak9"]),
        ("echo $(client --password SubLeak9)", &["SubLeak9"]),
        ("echo `client --password TickLeak9`", &["TickLeak9"]),
        (
            "echo $HOME https://UsrLeak9:PwdLeak9@example.test",
            &["UsrLeak9", "PwdLeak9"],
        ),
        ("curl $HOST/path?sig=SignedLeak9", &["SignedLeak9"]),
        ("npm config set _authToken SpacedLeak9", &["SpacedLeak9"]),
        (
            "rclone config secret_access_key SpacedLeak9",
            &["SpacedLeak9"],
        ),
        ("the password was ProseLeak9", &["ProseLeak9"]),
        ("비밀번호는 KoreanLeak9", &["KoreanLeak9"]),
        ("비밀번호: KoreanLeak9", &["KoreanLeak9"]),
        ("echo $ghp_RefTokenLeak9 $HOME", &["RefTokenLeak9"]),
        ("echo ${ghp_RefTokenLeak9} $HOME", &["RefTokenLeak9"]),
        ("echo $sk-RefTokenLeak9 $HOME", &["RefTokenLeak9"]),
        ("export $KEY=RefAssignLeak9", &["RefAssignLeak9"]),
    ];
    assert_eq!(cases.len(), 84);
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut derive = deriver(&mut writer, Arc::new(AtomicBool::new(true)));
    let mut card_posts = 0;
    for (case_index, (command, secrets)) in cases.iter().enumerate() {
        for (tool_index, name) in ["Bash", "exec_command", "Task", "WebSearch"]
            .into_iter()
            .enumerate()
        {
            let input = serde_json::json!({
                "command":command, "cmd":command, "description":command, "query":command,
            });
            for (encoding, value) in [input.clone(), serde_json::json!(input.to_string())]
                .into_iter()
                .enumerate()
            {
                let id = format!("corpus-{case_index}-{tool_index}-{encoding}");
                let call_id = format!("call-{id}");
                let tool = captured(serde_json::json!({
                    "type":"assistant", "uuid":format!("uuid-{id}"), "apiBlockIndex":0,
                    "cwd":"/work/project", "message":{"id":id, "content":[{
                        "type":"tool_use", "id":call_id, "name":name, "input":value,
                    }]},
                }));
                deliver_all(&mut writer, &derive.derive(&tool)).await;
                let result = captured(serde_json::json!({
                    "type":"user", "uuid":format!("result-{id}"), "message":{"content":[{
                        "type":"tool_result", "tool_use_id":call_id, "is_error":true,
                        "content":format!("SECRET_RESULT_BODY: {command}"),
                    }]},
                }));
                deliver_all(&mut writer, &derive.derive(&result)).await;
                let closing = derive.derive(&body(&format!("body-{id}")));
                let expected = card(&closing);
                assert_eq!(expected.unit_key, card_key(&id));
                deliver_all(&mut writer, &closing).await;
                let posts = harness.port.posts.lock().unwrap();
                let posted = &posts[card_posts * 2];
                assert_eq!(
                    posted, &expected.payload,
                    "the checked bytes must reach POST"
                );
                assert_eq!(posts[card_posts * 2 + 1], "answer");
                assert_eq!(posts.len(), (card_posts + 1) * 2);
                assert!(posted.starts_with("-# ▸ ") && posted.ends_with('✗'));
                let visible = posted.replace(['\\', '\u{200b}'], "");
                assert!(
                    !posted.contains("SECRET_RESULT_BODY")
                        && !visible.contains("SECRET_RESULT_BODY")
                );
                for secret in *secrets {
                    assert!(
                        !posted.contains(secret) && !visible.contains(secret),
                        "case {case_index}, {name}, encoding {encoding}: {secret:?} survived POST {posted:?}",
                    );
                }
                card_posts += 1;
            }
        }
    }
    assert_eq!(card_posts, 672);
    assert_eq!(harness.port.posts().len(), 1344);
    assert_eq!(writer.store().ledger().next_serial(), 1344);
    assert_eq!(writer.store().ledger().violation(), None);
}

#[tokio::test(start_paused = true)]
async fn minimal_empty_poll_and_inner_call_settle_after_late_result() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut stream =
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude).with_tool_cards(pieces::ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: Arc::new(|| Level::Minimal),
        });
    let mut inner: serde_json::Value = serde_json::from_slice(&tool("inner", "Bash").line).unwrap();
    inner["isVirtual"] = true.into();
    let mut poll: serde_json::Value = serde_json::from_slice(&tool("poll", "Poll").line).unwrap();
    poll["message"]["content"][0]["input"] = serde_json::json!({});
    for record in [
        tool("root", "REPL"),
        result("root"),
        body("first"),
        captured(poll),
        result("poll"),
        captured(serde_json::json!({"type":"data-flow-records","records":[
            {"tool_use_id":"tool-root","inner_call_index":0,"tool_name":"Bash"}
        ]})),
        captured(inner),
        body("last"),
        result("inner"),
    ] {
        let work = stream.derive(&record);
        publish_repl(&mut writer, &mut stream, work).await;
    }
    assert_eq!(harness.port.posts(), ["-# ▸ REPL  ✓", "answer", "answer"]);
    assert_eq!(stream.tool_card_debt(), 0);
}

fn repl_stream(writer: &mut Writer, level: Level) -> UnitDeriver {
    let ledger = writer.store().ledger();
    UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
        .with_tool_cards(pieces::ToolCardInputs {
            known: ledger.non_card_tool_keys(),
            recorded_cards: Default::default(),
            switch: Arc::new(move || level),
        })
        .restore_tool_cards(ledger)
}

fn repl_error(suffix: &str) -> [CapturedRecord; 2] {
    let id = format!("repl-error-{suffix}");
    [
        captured(serde_json::json!({
            "type":"assistant","uuid":format!("u-{id}"),"apiBlockIndex":0,"isVirtual":true,
            "message":{"id":id,"content":[{"type":"tool_use","name":"REPL","id":id,"input":{}}]}
        })),
        captured(serde_json::json!({
            "type":"user","uuid":format!("result-{id}"),"isVirtual":true,
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":true,"content":"planned"}]}
        })),
    ]
}

#[tokio::test]
async fn standalone_repl_error_survives_restart_before_card_close() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let [call, failure] = repl_error("1");
    let mut stream = repl_stream(&mut writer, Level::Detail);
    deliver_all(&mut writer, &stream.derive(&call)).await;
    drop((stream, writer));
    let mut writer = harness.writer();
    let mut replay = repl_stream(&mut writer, Level::Off);
    for record in [call, failure, body("after-error")] {
        let work = replay.derive(&record);
        publish_repl(&mut writer, &mut replay, work).await;
    }
    assert_eq!(harness.port.posts(), ["-# ▸ REPL  ✗", "answer"]);
}

async fn publish_repl(writer: &mut Writer, stream: &mut UnitDeriver, items: Vec<Derived>) {
    for entry in std::mem::take(&mut stream.cards.as_mut().unwrap().entries) {
        writer.record(entry.into()).unwrap();
    }
    deliver_all(writer, &items).await;
}

async fn flush_repl(writer: &mut Writer, stream: &mut UnitDeriver) {
    use tokio::time::{Duration, Instant, advance};
    advance(Duration::from_secs(2)).await;
    let work = stream.cards.as_mut().unwrap().expire(Instant::now());
    publish_repl(writer, stream, work).await;
    let edits = &mut stream.cards.as_mut().unwrap().edits;
    for key in edits.due(Instant::now()) {
        assert!(writer.edit_card(&key, edits.edit(&key)).await);
        edits.ack(&key);
    }
}

#[tokio::test(start_paused = true)]
async fn claude_user_stop_keeps_the_card_unknown_and_the_previous_failure_visible() {
    use serde_json::json;

    let rejection =
        "The user doesn't want to proceed with this tool use. The tool use was rejected";
    let error = |id: &str, stopped: bool, text: &str| {
        let mut row = json!({
            "type":"user", "uuid":format!("result-{id}-{stopped}"),
            "message":{"role":"user","content":[{
                "type":"tool_result","tool_use_id":format!("tool-{id}"),
                "is_error":true,"content":text
            }]},
            "toolUseResult":format!("Error: {text}")
        });
        if stopped {
            row["toolDenialKind"] = json!("user-rejected");
            row["toolUseResult"] = json!("User rejected tool use");
        }
        captured(row)
    };
    for posted in [false, true] {
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = harness.writer();
        let mut stream = repl_stream(&mut writer, Level::Detail);
        for record in [
            tool("first", "Bash"),
            error("first", false, rejection),
            tool("second", "Bash"),
        ] {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        if posted {
            flush_repl(&mut writer, &mut stream).await;
            tokio::time::advance(std::time::Duration::from_secs(11)).await;
        }
        for record in [
            error("second", true, rejection),
            error("first", true, rejection),
            error("second", false, "Exit code 137"),
        ] {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        flush_repl(&mut writer, &mut stream).await;
        drop((writer, stream));
        let mut writer = harness.writer();
        let mut replay = repl_stream(&mut writer, Level::Detail);
        let late = replay.derive(&error("second", false, "Exit code 137"));
        publish_repl(&mut writer, &mut replay, late).await;
        flush_repl(&mut writer, &mut replay).await;
        let expected = "-# ▸ Bash  cargo check  ✗\n-# ▸ Bash  cargo check  ?";
        assert_eq!(harness.port.posts(), [expected]);
        assert!(
            harness
                .port
                .edits()
                .iter()
                .all(|(_, text)| text == expected)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn background_command_is_named_by_its_stored_call_after_restart() {
    let call = |id: &str, name: &str, description: Option<&str>, inner: bool| {
        let mut value: serde_json::Value = serde_json::from_slice(&tool(id, name).line).unwrap();
        value["isVirtual"] = inner.into();
        if let Some(text) = description {
            value["message"]["content"][0]["input"]["description"] = text.into();
        }
        captured(value)
    };
    for level in [Level::Minimal, Level::Detail] {
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = harness.writer();
        let mut stream = repl_stream(&mut writer, level);
        let work = stream.derive(&call("root", "REPL", Some("run checks"), false));
        publish_repl(&mut writer, &mut stream, work).await;
        flush_repl(&mut writer, &mut stream).await;
        for record in [
            captured(serde_json::json!({"type":"data-flow-records","records":[
                {"tool_use_id":"tool-root","inner_call_index":0,"tool_name":"Bash"}
            ]})),
            call("inner", "Bash", None, true),
            call("own", "Bash", Some("build"), false),
            call("plain", "Bash", None, false),
        ] {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        flush_repl(&mut writer, &mut stream).await;
        drop((writer, stream));
        let named = ["tool-inner", "tool-own", "tool-plain"]
            .map(|id| harness.store.command_name(CHANNEL, id));
        let expected = [Some("run checks".into()), Some("build".into()), None];
        assert_eq!(named, expected, "{level:?}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PollWait {
    OpenCard,
    PostedCard,
    LaterCard,
    RestartBeforeEdit,
}

#[tokio::test(start_paused = true)]
async fn failed_poll_names_only_the_proven_waiting_repl() {
    use PollWait::*;
    let named = "-# ▸ Poll  Inspect build output  ✗";
    let bare = "-# ▸ Poll  ✗";
    let mut wrong = Vec::new();
    for level in [Level::Detail, Level::Minimal] {
        for (wait, eval, count, failed, expected) in [
            (OpenCard, 7, 1, true, Some(named)),
            (OpenCard, 8, 1, true, Some(bare)),
            (OpenCard, 7, 2, true, Some(bare)),
            (OpenCard, 7, 1, false, None),
            (PostedCard, 7, 1, true, Some(named)),
            (PostedCard, 8, 1, true, Some(bare)),
            (PostedCard, 7, 1, false, None),
            (LaterCard, 7, 1, true, Some(named)),
            (RestartBeforeEdit, 7, 1, true, Some(named)),
        ] {
            let harness = Harness::new();
            harness.gate.acquired();
            let mut writer = harness.writer();
            let mut stream = repl_stream(&mut writer, level);
            let edited = |record: CapturedRecord, field: &str, data: serde_json::Value| {
                let mut value: serde_json::Value = serde_json::from_slice(&record.line).unwrap();
                *value.pointer_mut(field).unwrap() = data;
                captured(value)
            };
            let repl = edited(
                tool("root", "REPL"),
                "/message/content/0/input",
                serde_json::json!({"description":"Inspect build output"}),
            );
            let mut dispatch: serde_json::Value =
                serde_json::from_slice(&result("root").line).unwrap();
            dispatch["toolUseResult"] = serde_json::json!({"asyncDispatched":true,"evalId":7});
            let poll = edited(
                tool("poll", "Poll"),
                "/message/content/0/input",
                serde_json::json!({}),
            );
            let mut settled: serde_json::Value =
                serde_json::from_slice(&result("poll").line).unwrap();
            settled["message"]["content"][0]["is_error"] = failed.into();
            let envelope = format!(
                "<event nonce=\"n\" kind=\"repl-eval\" eval=\"{eval}\" status=\"settled\">\n<result>done</result>\n</event>"
            );
            settled["toolUseResult"] = serde_json::json!({"content":envelope,"eventCount":count});
            let settled = captured(settled);
            for record in [repl, captured(dispatch)] {
                let work = stream.derive(&record);
                publish_repl(&mut writer, &mut stream, work).await;
            }
            if wait == LaterCard {
                flush_repl(&mut writer, &mut stream).await;
            }
            let work = stream.derive(&poll);
            publish_repl(&mut writer, &mut stream, work).await;
            if matches!(wait, PostedCard | RestartBeforeEdit) {
                flush_repl(&mut writer, &mut stream).await;
            }
            let work = stream.derive(&settled);
            publish_repl(&mut writer, &mut stream, work).await;
            if wait == RestartBeforeEdit {
                drop((stream, writer));
                writer = harness.writer();
                stream = repl_stream(&mut writer, level);
                let work = stream.derive(&settled);
                publish_repl(&mut writer, &mut stream, work).await;
            }
            flush_repl(&mut writer, &mut stream).await;
            let history = harness.port.history.lock().unwrap();
            let shown: Vec<_> = history
                .iter()
                .flat_map(|message| message.content.lines())
                .collect();
            let polls: Vec<_> = shown
                .iter()
                .copied()
                .filter(|line| line.starts_with("-# ▸ Poll"))
                .collect();
            let settled_repl = shown.contains(&"-# ▸ REPL  Inspect build output  ✓");
            if polls != Vec::from_iter(expected) || settled_repl != (eval == 7) {
                wrong.push((level, wait, eval, count, failed, shown.join(" / ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test(start_paused = true)]
async fn dispatched_repl_keeps_one_line_until_its_own_eval_settles() {
    let edited = |record: CapturedRecord, change: &dyn Fn(&mut serde_json::Value)| {
        let mut value = serde_json::from_slice(&record.line).unwrap();
        change(&mut value);
        captured(value)
    };
    let bare = |id, name| {
        edited(tool(id, name), &|value| {
            value["message"]["content"][0]["input"] = serde_json::json!({});
        })
    };
    let inner = |id: &str| {
        let call = edited(tool(id, "Bash"), &|value| value["isVirtual"] = true.into());
        [call, result(id)]
    };
    let settled = |outcome: &str| {
        let event = format!(
            "<system>nonces: n</system>\n<event nonce=\"n\" kind=\"repl-eval\" at=\"t\" eval=\"7\" ms=\"9\" status=\"settled\">\n{outcome}\n</event>"
        );
        edited(result("poll"), &|value| {
            value["toolUseResult"] = serde_json::json!({"content": event, "eventCount": 1});
        })
    };
    let dispatch = || {
        edited(result("root"), &|value| {
            value["toolUseResult"] = serde_json::json!({"asyncDispatched":true,"evalId":7});
        })
    };
    let flow = || {
        let records: Vec<_> = (0..3)
            .map(|index| {
                serde_json::json!({
                    "tool_use_id":"tool-root","inner_call_index":index,"tool_name":"Bash"
                })
            })
            .collect();
        captured(serde_json::json!({"type":"data-flow-records","records":records}))
    };
    let calls =
        || std::iter::once(flow()).chain(["one", "two", "three"].into_iter().flat_map(inner));
    let success = || settled("<result>3</result>");
    let failed = || settled("<log>x</log>\n<error>Error: planned</error>");
    let mut shown = Vec::new();
    for (level, late_dispatch, before_restart, after_restart, after_edit) in [
        (
            Level::Minimal,
            false,
            None,
            vec![success()].into_iter().chain(calls()).collect(),
            vec![],
        ),
        (
            Level::Minimal,
            false,
            Some(calls().collect()),
            vec![success()],
            vec![],
        ),
        (
            Level::Minimal,
            true,
            Some(calls().chain([dispatch()]).collect()),
            vec![success()],
            vec![],
        ),
        (
            Level::Minimal,
            true,
            Some(vec![dispatch()]),
            vec![success()],
            vec![],
        ),
        (
            Level::Minimal,
            false,
            None,
            vec![success()],
            calls().collect(),
        ),
        (
            Level::Minimal,
            false,
            Some(vec![]),
            [failed()].into_iter().chain(repl_error("1")).collect(),
            vec![],
        ),
        (
            Level::Minimal,
            false,
            Some(vec![failed()]),
            repl_error("1").into(),
            vec![],
        ),
        (
            Level::Minimal,
            false,
            None,
            [failed(), flow()]
                .into_iter()
                .chain(repl_error("1"))
                .collect(),
            vec![],
        ),
        (
            Level::Minimal,
            false,
            None,
            repl_error("1").into_iter().chain([failed()]).collect(),
            vec![],
        ),
        (
            Level::Minimal,
            false,
            None,
            vec![
                success(),
                captured(serde_json::json!({"type":"system","subtype":"stop_hook_summary"})),
            ],
            calls().collect(),
        ),
        (
            Level::Minimal,
            false,
            None,
            repl_error("1").into(),
            vec![failed()],
        ),
        (
            Level::Minimal,
            false,
            Some(vec![
                failed(),
                captured(serde_json::json!({
                    "type":"user","uuid":"next","message":{"content":"continue"}
                })),
            ]),
            repl_error("1").into(),
            vec![],
        ),
        (
            Level::Detail,
            false,
            None,
            vec![settled("<result>&lt;error&gt;</result>")],
            calls().collect(),
        ),
    ] {
        let harness = Harness::new();
        harness.gate.acquired();
        let mut writer = harness.writer();
        let mut stream = repl_stream(&mut writer, level);
        for record in std::iter::once(bare("root", "REPL"))
            .chain((!late_dispatch).then(dispatch))
            .chain([bare("poll", "Poll"), flow()])
        {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        flush_repl(&mut writer, &mut stream).await;
        let waiting = if level == Level::Minimal {
            "-# ▸ REPL  ?"
        } else {
            "-# ▸ REPL  ?\n-# ▸ Poll  ?"
        };
        assert_eq!(harness.port.posts(), [waiting]);
        if let Some(records) = before_restart {
            for record in records {
                let work = stream.derive(&record);
                publish_repl(&mut writer, &mut stream, work).await;
            }
            drop((writer, stream));
            writer = harness.writer();
            stream = repl_stream(&mut writer, level);
        }
        for records in [after_restart, after_edit] {
            for record in records {
                let work = stream.derive(&record);
                publish_repl(&mut writer, &mut stream, work).await;
            }
            flush_repl(&mut writer, &mut stream).await;
        }
        let history = harness.port.history.lock().unwrap();
        shown.push(
            history
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>()
                .join(" / "),
        );
    }
    assert_eq!(
        shown,
        [
            "-# ▸ REPL  (Bash 3)  ✓",
            "-# ▸ REPL  (Bash 3)  ✓",
            "-# ▸ REPL  (Bash 3)  ✓",
            "-# ▸ REPL  ✓",
            "-# ▸ REPL  (Bash 3)  ✓",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✓",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✗",
            "-# ▸ REPL  ✓ / -# ▸ Bash ×3  cargo check  ✓",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn each_failed_repl_in_one_turn_keeps_its_own_single_line() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let mut stream = repl_stream(&mut writer, Level::Minimal);
    for (id, eval) in [("a", 7), ("b", 8)] {
        let mut call: serde_json::Value = serde_json::from_slice(&tool(id, "REPL").line).unwrap();
        call["message"]["content"][0]["input"] = serde_json::json!({});
        let mut dispatch: serde_json::Value = serde_json::from_slice(&result(id).line).unwrap();
        dispatch["toolUseResult"] = serde_json::json!({"asyncDispatched":true,"evalId":eval});
        for record in [captured(call), captured(dispatch)] {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        flush_repl(&mut writer, &mut stream).await;
        let event = format!(
            r#"<event nonce="n" kind="repl-eval" eval="{eval}" status="settled">
<error>Error: planned</error>
</event>"#
        );
        let failed = captured(serde_json::json!({
            "type":"attachment","uuid":format!("settled-{id}"),
            "attachment":{"type":"poll_events","envelopes":[event]}
        }));
        for record in [failed].into_iter().chain(repl_error(id)) {
            let work = stream.derive(&record);
            publish_repl(&mut writer, &mut stream, work).await;
        }
        flush_repl(&mut writer, &mut stream).await;
        drop((stream, writer));
        writer = harness.writer();
        stream = repl_stream(&mut writer, Level::Minimal);
    }
    let shown = || {
        harness
            .port
            .history
            .lock()
            .unwrap()
            .iter()
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(), ["-# ▸ REPL  ✗"; 2]);
    for record in repl_error("standalone") {
        let work = stream.derive(&record);
        publish_repl(&mut writer, &mut stream, work).await;
    }
    flush_repl(&mut writer, &mut stream).await;
    assert_eq!(shown(), ["-# ▸ REPL  ✗"; 3]);
}
