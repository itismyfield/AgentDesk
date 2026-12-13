use super::*;

fn sha8(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn idle_evidence_tail_masks_user_input_and_strips_controls() {
    let screen = "❯ deploy the secret build please\n  second line of that prompt\n  ⎿  Interrupted · What should Claude do instead?\n\n> quoted user text\n! git push --force\n\x1b[1mbold\x1b[0m tab\there\x07bell\u{85}c1\r\n────────\n❯\u{a0}ghost text suggestion\u{a0}\n────────\n  status line\n";
    let (tail, below) = tail(screen);
    assert_eq!(
        tail,
        vec![
            format!(
                "❯ <masked chars=30 sha={}>",
                sha8("deploy the secret build please")
            ),
            format!(
                "<masked chars=26 sha={}>",
                sha8("second line of that prompt")
            ),
            "⎿  Interrupted · What should Claude do instead?".to_owned(),
            format!("> <masked chars=16 sha={}>", sha8("quoted user text")),
            format!("! <masked chars=16 sha={}>", sha8("git push --force")),
            "bold tabherebellc1".to_owned(),
            "─×8".to_owned(),
            format!("❯ <masked chars=21 sha={}>", sha8("ghost text suggestion")),
            "─×8".to_owned(),
            "status line".to_owned(),
        ]
    );
    assert_eq!(below, Some(2));
    assert_eq!(
        super::tail("x\n❯ \n").0,
        vec!["x", "❯"],
        "an empty composer is its marker"
    );
}

#[test]
fn idle_evidence_tail_redacts_known_secrets() {
    let token = format!("{}-live-abc123", "sk");
    let password = ["hunt", "er2"].concat();
    let screen = format!(
        "⏺ Bash(deploy)\n  ⎿  $ OPENAI_API_KEY={token} psql postgres://agent:{password}@db/x (3s · timeout 2m)\n"
    );
    let joined = tail(&screen).0.join("\n");
    assert!(!joined.contains(&token), "{joined}");
    assert!(!joined.contains(&password), "{joined}");
    assert!(joined.contains("OPENAI_API_KEY=***"), "{joined}");
}
