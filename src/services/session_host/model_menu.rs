use regex::{Captures, Regex};
use std::sync::LazyLock;

fn captures<'a>(provider: &str, screen: &'a str) -> Option<Captures<'a>> {
    static CLAUDE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Select model(?: *\n +Your pick [^\n]*)?)\s+",
            r"((?: *(?:❯ )?[1-9]\. +\S[^\n]*\n){2,9}",
            r"(?P<more> *(?:❯ )?▾ +More models *\n(?: *(?:❯ )?(?:[6-9]|1[0-5])\. +\S[^\n]*\n){1,10}",
            r"| *❯ ▸ +More models *\n)?)",
            r"(?: *(?:[^\s0-9❯][^\n]*)?\n)*",
            r" *↑/↓ to navigate · (?:s to use this session only · enter to save|enter to (?P<toggle>expand|collapse)) · esc to cancel\s*\z"
        ))
        .unwrap()
    });
    static CODEX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Select Model and Effort",
            r"|Approaching rate limits *\n +Switch to \S+ for lower credit usage\?",
            r"|Usage limit reached *\n +Request a limit increase from your owner[^\n]*(?:\n +[^1-9›\s][^\n]*){0,2}",
            r"|You can choose a rewrite to start a new chat with your earlier context:",
            r"|Start a new chat with a rewrite or switch models in this chat\.",
            r"|Turn on Daybreak for (?:this chat|your next request)\?)\s+",
            r"((?P<scroll>↑\s+)?(?: *(?:› )?[1-9]\. +\S[^\n]*\n(?: {5,}\S[^\n]*\n)*){2,9})",
            r"\s*(?:↓\s+)?enter select · esc back\s*\z"
        ))
        .unwrap()
    });
    static EFFORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Select Reasoning Level for GPT-[0-9]+\.[0-9]+ [A-Za-z]+) *\n\s*",
            r"((?:› )?1\. Low \(default\)(?: \(current\))? {2,}Fast responses with lighter reasoning *\n",
            r" *(?:› )?2\. Medium {2,}Balances speed and reasoning depth for everyday tasks *\n",
            r" *(?:› )?3\. High {2,}Greater reasoning depth for complex problems *\n",
            r" *(?:› )?4\. Extra high {2,}Extra high reasoning depth for complex problems *\n",
            r" *(?:› )?5\. More reasoning… {2,}Max and Ultra consume usage limits faster *\n)",
            r"\s*(?:enter default · s session|(?P<select>enter select)) · esc back\s*\z"
        ))
        .unwrap()
    });
    static ADVANCED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Advanced Reasoning)\s+⚠ Consumes usage limits faster\s+",
            r"((?:› )?1\. (?P<advanced>Max)  +\S[^\n]*\n *(?:› )?2\. Ultra  +\S[^\n]*)",
            r"\s*enter (?:default|apply) · s session · esc back\s*\z"
        ))
        .unwrap()
    });
    match provider {
        "claude" => CLAUDE.captures(screen),
        "codex" => CODEX
            .captures(screen)
            .or_else(|| EFFORT.captures(screen))
            .or_else(|| ADVANCED.captures(screen)),
        _ => None,
    }
}

pub fn card<'a>(provider: &str, screen: &'a str) -> Option<Captures<'a>> {
    captures(provider, screen).filter(|m| m.iter().skip(3).all(|extra| extra.is_none()))
}

pub fn model_title(title: &str) -> bool {
    matches!(
        title.lines().next().map(str::trim),
        Some("Select model" | "Select Model and Effort" | "Advanced Reasoning")
    ) || title.starts_with("Select Reasoning Level for GPT-")
}

pub(super) fn open(provider: &str, screen: &str) -> bool {
    captures(provider, screen).is_some_and(|m| {
        model_title(&m[1])
            && m[2]
                .lines()
                .filter(|row| row.trim_start().starts_with(['❯', '›']))
                .count()
                == 1
    })
}
