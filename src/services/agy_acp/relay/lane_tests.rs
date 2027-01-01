use super::super::recorded_fixture::{Observation, TestRelay, snapshot};
use super::*;
use crate::test_support::wait::{WAIT_CAP, await_within};
use uuid::Uuid;

#[tokio::test]
async fn claude_lanes_keep_their_permissions_and_end_an_unanswered_turn() {
    const AGENT: &str = r#"while IFS= read -r frame; do
        case "$frame" in
            *'"method":"initialize"'*) reply='"id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp"},"agentCapabilities":{}}' ;;
            *'"method":"session/new"'*) reply='"id":2,"result":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","configOptions":[{"id":"mode","currentValue":"'"$1"'"}]}' ;;
            *'"method":"session/prompt"'*) reply="$2" ;;
            *'"method":"session/cancel"'*) reply='"id":3,"result":{"stopReason":"cancelled"}' ;;
            *) continue ;;
        esac
        printf '{"jsonrpc":"2.0",%s}\n' "$reply"
    done"#;
    const PERMISSION: &str = r#""id":"write","method":"session/request_permission","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","options":[{"kind":"allow_once","optionId":"allow-once"},{"kind":"reject_once","optionId":"reject"}],"toolCall":{"toolCallId":"write","kind":"edit"}}"#;
    const LINK: &str = r#""id":"write","method":"elicitation/create","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","mode":"url","url":"https://example.com/connect","message":"Connect"}"#;
    for (review, ask, sources, tools) in [
        (true, PERMISSION, json!(["user"]), json!(["Bash", "Read"])),
        (true, LINK, json!(["user"]), json!(["Bash", "Read"])),
        (
            false,
            PERMISSION,
            json!(["user", "project"]),
            json!(["Bash", "Read", "Write", "AskUserQuestion", "Edit"]),
        ),
    ] {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let mut plan = TestRelay::plan();
        plan.logical_channel = 808_124;
        plan.owner.channel_id = "808124".into();
        plan.owner.provider = "claude".into();
        let agent = crate::services::agy_acp::Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: ["-c", AGENT, "fixture", "auto", ask]
                .map(String::from)
                .to_vec(),
            cwd: root.path().to_owned(),
            env: Vec::new(),
            unset_env: Vec::new(),
        };
        let relay = TestRelay::start_approved(root.path(), &agent, plan, Some(review));
        let gate = OwnershipGate::default();
        let authority = (&gate, gate.acquired());
        let mut seen = Observation::default();
        let turn = prompt_recorded(&relay.launch, relay.request(None), authority, &mut seen);
        let unanswered = async {
            while recorded_state(808_124).is_none_or(|turn| turn.question.is_none()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(9)).await;
            tokio::time::resume();
        };
        let (done, ()) = await_within(async { tokio::join!(turn, unanswered) }, WAIT_CAP).await;
        done.unwrap();
        let prompt = snapshot(&relay, relay.key);
        assert!(prompt.permission_timeout() && !prompt.user_stopped());
        let opened = relay.params("session/new").remove(0);
        let options = &opened["_meta"]["claudeCode"]["options"];
        assert_eq!(
            opened["configOptions"],
            json!([{"configId":"mode","value":"auto"}])
        );
        assert_eq!(options["settingSources"], sources);
        assert_eq!(options["allowDangerouslySkipPermissions"], false);
        assert_eq!(options["tools"], tools);
    }
}

#[tokio::test(start_paused = true)]
async fn lane_permission_refresh_cannot_extend_or_auto_accept_a_plan() {
    let mut header = Header::new(808_123, Uuid::new_v4(), "fixture".into());
    header.lane_review = Some(true);
    let key = TurnKey::autonomous(808_123.try_into().unwrap(), header.execution_nonce, 1);
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    for (ai, id) in [
        (Dialect::Claude, "exit-plan-bypass"),
        (Dialect::Codex, "implement_plan"),
    ] {
        let source = (Path::new(""), &header, key);
        assert!(begin_display(source, (&gate, epoch), ai, None));
        let ask = json!({"options":[{"kind":"allow_once","optionId":id}],
            "toolCall":{"toolCallId":"call","kind":"switch_mode"}});
        let answer = || TurnDisplay::form((&header, epoch), 1, &ask, true, true, ai);
        assert!(matches!(answer(), Some(None)));
        let shown = recorded_state_for(808_123, ai.id()).unwrap();
        shown.permission_shown();
        tokio::time::advance(Duration::from_secs(89)).await;
        shown.permission_shown();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(shown.pick("allow".into(), || {}).is_none());
        let (reply, _) = answer().flatten().unwrap();
        assert_eq!(reply, wire::permission_outcome(None));
        assert!(matches!(answer(), Some(None)));
        assert!(
            recorded_state_for(808_123, ai.id())
                .unwrap()
                .pick("allow".into(), || {})
                .is_some()
        );
        assert!(answer().is_none());
    }
}
