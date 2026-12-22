use super::*;
#[test]
fn discord_sendcard_requires_exactly_one_source() {
    for (args, ok) in [
        (vec!["--json", "{}"], true),
        (vec!["--file", "card.json"], true),
        (vec!["--stdin"], true),
        (vec!["--stdin", "--file", "card.json"], false),
        (vec!["--stdin", "--json", "{}"], false),
        (vec!["{}"], false),
        (vec![], false),
    ] {
        let result = Cli::try_parse_from(
            ["agentdesk", "discord-sendcard", "--channel", "42"]
                .into_iter()
                .chain(args),
        );
        assert_eq!(result.is_ok(), ok);
    }
}
