use super::build_slash_help_messages;
use crate::services::discord::commands::command_policy::{CommandRisk, SLASH_COMMAND_RISKS};
use crate::services::discord::runtime_bootstrap::run_bot_build_slash_commands;
use crate::services::provider::ProviderKind;
use std::collections::BTreeSet;

/// Command names at the start of help lines (`` `/name ...` ``).
fn help_command_names(messages: &[String]) -> BTreeSet<String> {
    messages
        .iter()
        .flat_map(|message| message.lines())
        .filter_map(|line| line.strip_prefix("`/"))
        .map(|rest| {
            let end = rest.find([' ', '`']).unwrap_or(rest.len());
            format!("/{}", &rest[..end])
        })
        .collect()
}

/// The registered slash commands, the `/help` list and the risk table name the
/// same commands, and every help message fits a Discord message.
#[test]
fn slash_registration_help_and_risk_table_name_the_same_commands() {
    let commands = run_bot_build_slash_commands();
    let registered: Vec<String> = commands
        .iter()
        .map(|command| format!("/{}", command.name))
        .collect();
    let registered_set: BTreeSet<String> = registered.iter().cloned().collect();
    assert_eq!(
        registered_set.len(),
        registered.len(),
        "duplicate registration"
    );

    let risk_names: Vec<&str> = SLASH_COMMAND_RISKS.iter().map(|(name, _)| *name).collect();
    let risk_set: BTreeSet<String> = risk_names.iter().map(|name| name.to_string()).collect();
    assert_eq!(risk_set.len(), risk_names.len(), "duplicate risk entry");
    assert_eq!(risk_set, registered_set, "risk table vs registration");

    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let messages = build_slash_help_messages(&provider, &commands);
        assert!(
            messages
                .iter()
                .flat_map(|message| message.lines())
                .any(|line| line.starts_with("`/fast`") && line.contains("Claude·Codex만"))
        );
        let mut expected = registered_set.clone();
        if provider == ProviderKind::Antigravity {
            expected.remove("/terminal");
        }
        assert_eq!(
            help_command_names(&messages),
            expected,
            "/help vs registration ({provider:?})"
        );
        assert!(
            messages
                .iter()
                .all(|message| message.chars().count() <= 2000)
        );
        if matches!(provider, ProviderKind::Claude) {
            let body = messages.join("\n");
            assert!(body.contains("`/cancel-queued [message_id]`"));
            assert!(body.contains("omit the ID"));
            assert!(body.contains("`/effort` — "));
            assert!(body.contains("`/terminal` — "));
            assert!(!body.contains("reaction remove"));
            let listed: BTreeSet<&str> = body
                .lines()
                .filter_map(|line| line.strip_prefix("`!"))
                .map(|rest| &rest[..rest.find([' ', '`']).unwrap_or(rest.len())])
                .collect();
            assert_eq!(listed, BTreeSet::from(["clear", "restart", "stop"]));
        }
    }

    {
        let tiers = super::super::risk_tier_summary_for_help();
        assert!(tiers.chars().count() <= 2000);
        let tier_names: BTreeSet<String> = tiers
            .split_whitespace()
            .filter(|token| token.starts_with('/'))
            .map(str::to_string)
            .collect();
        assert_eq!(
            tier_names, registered_set,
            "risk tier block vs registration"
        );
    }

    // A boot-time guild overwrite removes retired slash commands.
    for retired in [
        "start",
        "receipt",
        "meeting",
        "vc_join",
        "vc_leave",
        "deadlock-recover",
        "machine-flip",
        "stuck-pr-rebase",
        "down",
        "shell",
        "cc",
        "metrics",
        "cost",
        "context",
        "allowedtools",
        "allowed",
        "debug",
        "adduser",
        "removeuser",
        "adk-phase",
        "sessions",
        "deletesession",
    ] {
        assert!(
            !commands.iter().any(|command| command.name == retired),
            "/{retired} is registered"
        );
    }

    let registered = |name| {
        commands
            .iter()
            .find(|command| command.name == name)
            .expect("registered command")
    };

    assert!(SLASH_COMMAND_RISKS.contains(&("/cancel-queued", CommandRisk::Mutating)));
    assert!(SLASH_COMMAND_RISKS.contains(&("/allowall", CommandRisk::CredentialSystem)));

    assert!(registered("system-prompt").slash_action.is_some());
    assert!(
        registered("system-prompt")
            .description
            .as_ref()
            .is_some_and(|d| d.contains("system prompt"))
    );

    let command = registered("tool-call");
    assert!(command.slash_action.is_some());
    assert!(command.prefix_action.is_none());
    assert_eq!(command.parameters.len(), 1);
    assert_eq!(
        command.parameters[0]
            .choices
            .iter()
            .map(|choice| choice.name.as_ref())
            .collect::<Vec<_>>(),
        ["on", "off", "status"]
    );
    assert!(command.description.as_ref().unwrap().chars().count() <= 100);
    assert!(SLASH_COMMAND_RISKS.contains(&("/tool-call", CommandRisk::Mutating)));

    let session_id = registered("resume")
        .parameters
        .iter()
        .find(|parameter| parameter.name == "session_id")
        .expect("session_id parameter");
    assert!(session_id.autocomplete_callback.is_some());

    // Discord enforces the two registered period choices.
    let command = registered("usage");
    let period = command
        .parameters
        .iter()
        .find(|parameter| parameter.name == "period")
        .expect("period parameter");
    assert!(!period.required);
    let choices: Vec<&str> = period
        .choices
        .iter()
        .map(|choice| choice.name.as_ref())
        .collect();
    assert_eq!(choices, ["ratelimit", "month"]);
}
