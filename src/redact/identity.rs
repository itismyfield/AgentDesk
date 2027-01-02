use super::*;

pub(super) static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b").expect("valid email regex")
});

const LIST_MARKER: &str = r"(?:[-*+•└▶✓✗?]|\[[ xX✓-]\]|\d+[.)])";

pub fn anonymize_home(input: &str) -> String {
    let mut masks = Vec::new();
    homes(input, &mut masks);
    render(input, masks).0.into_owned()
}

pub(super) fn homes(raw: &str, masks: &mut Masks) {
    static HOME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:[a-z]:[/\\]users[/\\]|/(?:users|home)/)[\p{L}\p{N}_.-]+"#).unwrap()
    });
    for home in HOME.find_iter(raw) {
        let mut range = home.range();
        let before = &raw[..range.start];
        if before.ends_with(['\'', '"']) || home.as_str().contains(':') {
            let tail = &raw[range.end..];
            if let Some(i) = tail.find(['/', '\\', '\'', '"', '\r', '\n', ';', '|', '&']) {
                let rest = &tail[..i];
                if rest.starts_with(' ')
                    && !rest.ends_with(' ')
                    && rest
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.' | '_'))
                {
                    range.end += i;
                }
            }
        }
        masks.push((range, Mask::Home));
    }
}

fn anonymize_accounts(input: &str) -> String {
    static LABEL: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)((?:\b(?:username|user|login|owner)[ \t]*[:=][ \t]*|--(?:owner|username)(?:=|[ \t]+)))({WORD})")).ok()
    });
    static SWITCH_USER: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?i)((?:^|[\s;&|('"])(?:\S*/)?(?:sudo(?:[ \t]+-\S+(?:[ \t]+[^\s-]\S*)?)*?[ \t]+(?:-[a-z]*u[ \t]*|--user(?:=|[ \t]+))|ssh(?:[ \t]+-\S+(?:[ \t]+[^\s-]\S*)?)*?[ \t]+(?:(?-i:-l)[ \t]*|-o[ \t]*user[ \t]*=[ \t]*)))({WORD})"#)).ok()
    });
    static OWNER_ARG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?im)((?:^[ \t]*(?:{LIST_MARKER}[ \t]+)*|[;&|('"`]|\b(?:sudo|doas)\b[^\n;&|]*?[ \t])[ \t]*(?:\S*/)?(?:su(?:[ \t]+(?:-[cs]|--command|--shell)[ \t]+{WORD}|[ \t]+-\S*)*|chown(?:[ \t]+-\S+)*)[ \t]+)({WORD})"#)).ok()
    });
    static ADDRESS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|[\s'"])([a-z0-9_.+-]+)@([a-z0-9][a-z0-9.-]*)"#).ok()
    });
    static VERSION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)^\d+(?:\.(?:\d+|x)){0,2}(?:[-+][0-9a-z.-]*)?$").ok());
    static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:v\d+(?:\.(?:\d+|x)){0,2}(?:[-+][0-9a-z.-]*)?|latest|next|beta|alpha|canary|rc|stable|nightly|lts|main|master|experimental|insiders|edge|dev|preview)$").ok()
    });
    static CONTEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s;&|(])(?:\S*/)?(?:(ssh|scp|sftp|rsync|mosh|sshfs|ssh-copy-id)|(npm|npx|pnpm|pnpx|yarn|bun|bunx|uv|uvx|pip|pip3|pipx|cargo|go|deno|gem|brew|corepack|volta|nvm|fnm|asdf|mise))\b").ok()
    });
    let (
        Some(label),
        Some(switch_user),
        Some(owner_arg),
        Some(address),
        Some(version),
        Some(tag),
        Some(context),
    ) = (
        LABEL.as_ref(),
        SWITCH_USER.as_ref(),
        OWNER_ARG.as_ref(),
        ADDRESS.as_ref(),
        VERSION.as_ref(),
        TAG.as_ref(),
        CONTEXT.as_ref(),
    )
    else {
        return "***".into();
    };
    let keep_paths = |capture: &regex::Captures<'_>| {
        if capture[2].contains(['/', '\\']) {
            capture[0].to_string()
        } else {
            format!("{}***", &capture[1])
        }
    };
    let masked = label.replace_all(input, keep_paths);
    let masked = switch_user.replace_all(&masked, keep_paths);
    let masked = owner_arg.replace_all(&masked, keep_paths);
    address
        .replace_all(&masked, |capture: &regex::Captures<'_>| {
            let before = &masked[..capture.get(1).map_or(0, |user| user.start())];
            let segment = before
                .rsplit(['\n', ';', '&', '|'])
                .next()
                .unwrap_or(before);
            let command = context.captures_iter(segment).last();
            let login = command.as_ref().is_some_and(|c| c.get(1).is_some());
            let package = command.as_ref().is_some_and(|c| c.get(2).is_some());
            let host = &capture[2];
            if !login && (version.is_match(host) || package && tag.is_match(host)) {
                capture[0].to_string()
            } else {
                capture[0].replacen(&capture[1], "***", 1)
            }
        })
        .into_owned()
}

pub fn redact_text_with_identity(input: &str) -> String {
    let mut masks = secret_masks(input);
    homes(input, &mut masks);
    for email in EMAIL_RE.find_iter(input) {
        if !masks
            .iter()
            .any(|(range, kind)| *kind == Mask::UserInfo && range.contains(&email.start()))
        {
            masks.push((email.range(), Mask::Email));
        }
    }
    let (masked, _, _) = render(input, masks);
    anonymize_accounts(&masked)
}
