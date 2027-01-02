use super::*;

static AUTH_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)((?:\b|{ESCAPE_END})authorization[ \t]*:[ \t]*(?:[a-z][a-z0-9._~+/-]*[ \t]+)?)(?:[^\r\n]+(?:\r?\n[ \t]+[^\r\n]+)*|(?:\r?\n[ \t]+[^\r\n]+)+)",
    ))
    .unwrap()
});
static COOKIE_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?im)((?:^|{ESCAPE_END}|[^"!#$%&'*+.^_`|~a-z0-9=\-\r\n])(?:set-cookie|cookie)[ \t]*:[ \t]*)(?:[^\r\n]+(?:\r?\n[ \t]+[^\r\n]+)*|(?:\r?\n[ \t]+[^\r\n]+)+)"#,
    ))
    .unwrap()
});
const HEADER_OPTION_PATTERN: &str =
    r"(?:-[A-Za-z]*?H[ \t]*(?:\\\r?\n[ \t]*)*|(?i:--header)(?:[ \t]+|=[ \t]*)(?:\\\r?\n[ \t]*)*)";
const CURL_COOKIE_OPTION_PATTERN: &str =
    r"(?:-[A-Za-z]*?b[ \t]*(?:\\\r?\n[ \t]*)*|(?i:--cookie)(?:[ \t]+|=[ \t]*)(?:\\\r?\n[ \t]*)*)";
const SHELL_WORD_FRAGMENT_PATTERN: &str = r#"(?:\\(?:\r?\n[ \t]*|[^\r\n])|[^ \t\r\n;&|()<>'"$\\]|'[^']*'|"(?:\\(?:\r?\n|[^\r\n])|[^"\\])*"|\$'(?:\\(?:\r?\n|[^\r\n])|[^'\\])*')"#;

const COOKIE_NAME_PATTERN: &str = r"(?i:set-cookie|cookie)[ \t]*:[ \t]*";
const QUOTED_SHELL_VALUES: [(&str, &str); 3] = [
    (r"\$'", r"(?:\\(?:\r?\n|[^\r\n])|[^'\\])*('?)"),
    ("'", "[^']*('?)"),
    ("\"", r#"(?:\\(?:\r?\n|[^\r\n])|[^"\\])*("?)"#),
];

fn shell_argument_rules(
    quoted_option: &str,
    option: &str,
    name: &str,
    unquoted: &str,
) -> [Regex; 4] {
    let rule = |pattern: String| {
        Regex::new(&format!(r"(?m)((?:^|[ \t;&|()<>]){pattern}")).expect("shell argument rule")
    };
    let [ansi_c, single, double] = QUOTED_SHELL_VALUES.map(|(open, value)| {
        rule(format!(
            "{quoted_option}{open}{name}){value}(?:{SHELL_WORD_FRAGMENT_PATTERN})*"
        ))
    });
    [
        ansi_c,
        single,
        double,
        rule(format!("{option}{name}){unquoted}")),
    ]
}

static COOKIE_HEADER_ARGUMENT_RES: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    shell_argument_rules(
        &format!("(?:{HEADER_OPTION_PATTERN})?"),
        HEADER_OPTION_PATTERN,
        COOKIE_NAME_PATTERN,
        &format!("(?:{SHELL_WORD_FRAGMENT_PATTERN})+"),
    )
});
static SHELL_COOKIE_HEADER_OPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?m)(?:^|[ \t;&|()<>]){}(?:\$?'|")?(?i:set-cookie|cookie)[ \t]*:"#,
        HEADER_OPTION_PATTERN
    ))
    .unwrap()
});
static CURL_COMMAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[ \t;&|()<>/'"\\])curl(?:\.exe)?(?:$|[ \t;&|()<>/'"\\])"#).unwrap()
});
static CURL_COOKIE_OPTION_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?m)(?:^|[ \t;&|()<>]){}",
        CURL_COOKIE_OPTION_PATTERN
    ))
    .unwrap()
});
static CURL_COOKIE_OPTION_RES: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    shell_argument_rules(
        CURL_COOKIE_OPTION_PATTERN,
        CURL_COOKIE_OPTION_PATTERN,
        "",
        &format!(r#"(?:\\[^\r\n]|[^ \t\r\n;&|()<>'"$\\])(?:{SHELL_WORD_FRAGMENT_PATTERN})*"#),
    )
});
static SENSITIVE_HEADER_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?m)(?:^|{ESCAPE_END}|[^!#$%&*+.^_`|~a-z0-9\-])(?:(?i:authorization|set-cookie|cookie)[ \t]*:|{}(?:\$?'|")?(?i:set-cookie|cookie)[ \t]*:)"#,
        HEADER_OPTION_PATTERN
    ))
    .unwrap()
});
fn shell_line_continues(line: &str) -> bool {
    let trimmed = line.trim_end_matches(['\r', '\n']).trim_end();
    trimmed
        .as_bytes()
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count()
        % 2
        == 1
}

pub fn contains_sensitive_header_prefix(input: &str) -> bool {
    SENSITIVE_HEADER_PREFIX_RE.is_match(input)
        || (CURL_COMMAND_RE.is_match(input) && CURL_COOKIE_OPTION_PREFIX_RE.is_match(input))
}

fn values(masks: &mut Masks, text: &str, offset: usize, rule: &Regex) {
    for cap in rule.captures_iter(text) {
        let start = cap.get(1).unwrap().end();
        let end = cap.get(0).unwrap().end();
        let quote = cap.get(2).map_or("", |m| m.as_str());
        let mask = match quote {
            "'" => Mask::Single,
            "\"" => Mask::Double,
            _ => Mask::Secret,
        };
        masks.push((offset + start..offset + end, mask));
    }
}

pub(super) fn collect(text: &str, masks: &mut Masks) {
    values(masks, text, 0, &AUTH_HEADER_RE);
    for rule in COOKIE_HEADER_ARGUMENT_RES.iter() {
        values(masks, text, 0, rule);
    }
    let mut cursor = 0;
    for option in SHELL_COOKIE_HEADER_OPTION_RE.find_iter(text) {
        values(
            masks,
            &text[cursor..option.start()],
            cursor,
            &COOKIE_HEADER_RE,
        );
        cursor = option.end();
    }
    values(masks, &text[cursor..], cursor, &COOKIE_HEADER_RE);

    let mut start = 0;
    let mut end = 0;
    let mut curl = false;
    for line in text.split_inclusive('\n') {
        end += line.len();
        curl |= CURL_COMMAND_RE.is_match(line);
        if end < text.len() && shell_line_continues(line) {
            continue;
        }
        if curl {
            for rule in CURL_COOKIE_OPTION_RES.iter() {
                values(masks, &text[start..end], start, rule);
            }
        }
        start = end;
        curl = false;
    }
}

pub(super) fn curl_cookie_options(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    CURL_COOKIE_OPTION_PREFIX_RE.find_iter(text).filter(|key| {
        let prefix = text[..key.start()]
            .rsplit(['\r', '\n', ';', '&', '|', ')'])
            .next()
            .unwrap();
        CURL_COMMAND_RE.is_match(prefix)
    })
}
