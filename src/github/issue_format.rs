use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};

use crate::db::projects::items;
use crate::domain::pipeline::Criterion;

const WHY: &str = "## 왜 하나요";
const WHAT: &str = "## 무엇이 달라지나요";
const DONE: &str = "## 완료 기준";
const FILES: &str = "## 대상 파일";
const SUMMARY: &str = "<summary>자세한 내용</summary>";
pub(crate) const PROGRESS: &str = "adk-progress:";

pub(super) fn progress_comment(body: &str) -> bool {
    body.lines()
        .any(|line| line.trim() == "<!-- adk-progress:start -->")
}

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)<!--|-->|</?[a-z]|(?:^|[^a-z0-9])i[0-9]+-|",
        r"(?:project|feature|feat|fix|hotfix|chore|refactor|lane|land|work|issue|refs/heads|",
        r"src|docs|scripts|tests|crates|api|\.github)/\S+|/commits?/|",
        r"(?:commit|커밋|sha)\s*[:=]?\s*`?[0-9a-f]{7,40}(?:[^a-f0-9]|$)|",
        r"(?:^|[\s`(])(?:[.~]?/|[\w.-]+/)[\w./-]+/|",
        r"[\w.-]+\.(?:rs|py|sh|tsx?|jsx?|ya?ml|log|toml|json|md)\b|::\w+|",
        r"(?:^|\s)(?:error|warn|trace|debug|panic)(?:\[|:|\s)|`{3}|~{3}"
    ))
    .unwrap()
});
static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)\b[0-9a-f]{7,40}\b").unwrap());
static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:\[|【|(?:feat|fix|bug|ci-red|ops|api-friction|chore|refactor|docs|test|",
        r"perf|ci|build|style)(?:\([^)]*\))?!?\s*:)"
    ))
    .unwrap()
});
static TASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:(?:[-+*]|\d+[.)])\s+)?\[[ xX]?\]").unwrap());

pub(crate) fn report_line(line: Option<String>, title: bool) -> Option<String> {
    line.filter(|text| {
        (!title || !PREFIX.is_match(text.trim_start()))
            && !text.chars().any(|c| c.is_control())
            && validate_public(text, ReadMode::Report).is_ok()
    })
}

fn validate_public(text: &str, mode: ReadMode) -> Result<()> {
    static API: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[\s`(])/api(?:/(?:[a-zA-Z0-9_-]+|\{[a-zA-Z0-9_-]+\}))+").unwrap()
    });
    ensure!(!text.trim().is_empty(), "빈 문장입니다. 내용을 적으세요.");
    ensure!(
        !text.contains(['\r', '\n']),
        "줄바꿈이 있습니다. 한 줄로 적으세요."
    );
    let start = text.trim_start();
    let heading = start.starts_with("# ") || start.starts_with("##") || start.starts_with('>');
    ensure!(
        !heading && !TASK.is_match(start),
        "제목이나 체크 기호를 빼고 문장만 적으세요."
    );
    let prose = match mode {
        ReadMode::Report => API.replace_all(text, |m: &regex::Captures<'_>| m[0].replace('/', "-")),
        _ => text.into(),
    };
    ensure!(
        !PRIVATE.is_match(&prose)
            && !text.contains(PROGRESS)
            && !HASH
                .find_iter(text)
                .any(|m| m.as_str().bytes().any(|b| b.is_ascii_alphabetic())),
        "기계 표지·내부 이름·커밋·코드 위치·로그는 빼고 필요한 기록은 상세로 옮기세요."
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedIssue {
    title: String,
    body: String,
    labels: Vec<String>,
}

impl PreparedIssue {
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn labels(&self) -> &[String] {
        &self.labels
    }
}

#[derive(Default)]
pub struct IssueDraft {
    pub title: String,
    pub summary: Option<String>,
    pub background: String,
    pub content: Vec<String>,
    pub dod: Vec<String>,
    pub dod_summaries: BTreeMap<usize, String>,
    pub details: Vec<(&'static str, Vec<String>)>,
    pub labels: Vec<String>,
    pub target_files: Vec<String>,
}

fn literal(text: &str) -> String {
    let width = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(width + 1));
    format!("{fence}text\n{text}\n{fence}")
}

impl IssueDraft {
    pub fn prepare(self) -> Result<PreparedIssue, Vec<String>> {
        self.prepare_in(ReadMode::Publish)
    }

    pub(crate) fn prepare_report(self) -> Result<PreparedIssue, Vec<String>> {
        self.prepare_in(ReadMode::Report)
    }

    fn prepare_in(self, mode: ReadMode) -> Result<PreparedIssue, Vec<String>> {
        let mut errors = Vec::new();
        let title = self.title.trim().to_string();
        if title.is_empty() {
            errors.push("title is required".into());
        } else if PREFIX.is_match(&title) {
            errors.push("title · 분류 접두어를 labels로 옮기고 달라지는 점을 적으세요.".into());
        } else if let Err(e) = validate_public(&self.title, mode) {
            errors.push(format!("title · {e}"));
        }
        let summary = self.summary.as_deref();
        if let Some(Err(e)) = summary.map(|s| validate_public(s, mode)) {
            errors.push(format!("summary · {e}"));
        }
        let background = self.background.trim();
        if background.is_empty() {
            errors.push("background is required".into());
        }
        for (i, line) in self.background.lines().enumerate() {
            if !line.trim().is_empty()
                && let Err(e) = validate_public(line, mode)
            {
                errors.push(format!("background {}줄 · {e}", i + 1));
            }
        }
        let summary = summary.unwrap_or(&title).trim();
        let mut lines = vec![[summary, "", WHY, background, "", WHAT].join("\n")];
        if self.content.is_empty() {
            errors.push("content must contain at least one item".into());
        }
        for (i, text) in self.content.iter().enumerate() {
            if let Err(e) = validate_public(text, mode) {
                errors.push(format!("content[{i}] · {e}"));
            }
            lines.push(format!("- {}", text.trim()));
        }
        lines.extend([String::new(), DONE.into()]);
        if self.dod.is_empty() {
            errors.push("dod must contain at least one item".into());
        }
        if self.dod.len() > 10 {
            errors.push("dod items must be 10 or fewer".into());
        }
        for key in self.dod_summaries.keys() {
            if !(1..=self.dod.len()).contains(key) {
                errors.push(format!(
                    "dod_summaries[{key}] · 1부터 {}까지의 순번을 쓰세요.",
                    self.dod.len()
                ));
            }
        }
        let mut details = Vec::new();
        for (i, original) in self.dod.iter().enumerate() {
            let n = i + 1;
            let display = self.dod_summaries.get(&n).unwrap_or(original);
            if original.trim().is_empty() || original.contains(PROGRESS) {
                errors.push(format!(
                    "dod[{i}] ({n}번째) · 진행 표지 없이 원문을 적으세요."
                ));
            } else if let Err(e) = validate_public(display, mode) {
                errors.push(format!(
                    "dod[{i}] ({n}번째) · {e} dod_summaries의 {n}번에 표시문을 넣으세요."
                ));
            } else if display.chars().count() > 94 {
                errors.push(format!("dod[{i}] ({n}번째) · 공개 줄 {}자 · dod_summaries의 {n}번에 94자 이내 문장을 넣으세요.",display.chars().count()+6));
            }
            lines.push(format!("- [ ] {}", display.trim()));
            if display.trim() != original {
                details.push(format!("### 기준 {n} 원문\n{}", literal(original)));
            }
        }
        for (heading, items) in self.details {
            if !items.is_empty() {
                details.push(format!("### {heading}\n{}", literal(&items.join("\n"))));
            }
        }
        if !details.is_empty() {
            lines.push(format!(
                "\n<details>\n{SUMMARY}\n\n{}\n\n</details>",
                details.join("\n\n")
            ));
        }
        let mut files = String::new();
        for (i, path) in self.target_files.iter().enumerate() {
            let line = format!("- `{path}`");
            if listed_path(&line) != Some(path) {
                errors.push(format!(
                    "target_files[{i}] {path:?} · 저장소 상대 파일 경로를 적으세요."
                ));
            }
            files.push_str(&format!("\n{line}"));
        }
        let mut labels: Vec<String> = Vec::new();
        let mut assigned = false;
        for label in self.labels.iter().map(|l| l.trim()) {
            if label.is_empty() || labels.iter().any(|s| s.eq_ignore_ascii_case(label)) {
                continue;
            }
            let agent = label.to_ascii_lowercase().starts_with("agent:");
            if label.contains([',', '\r', '\n'])
                || (agent && (assigned || label[6..].trim().is_empty()))
            {
                errors
                    .push("labels · 라벨을 한 개씩 적고 agent: 담당자를 하나만 지정하세요.".into());
            }
            assigned |= agent;
            labels.push(label.to_owned());
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut body = lines.join("\n");
        let parsed = read_criteria(&body, mode).map_err(|e| vec![format!("body · {e}")])?;
        if !parsed.is_some_and(|criteria| criteria.iter().map(|c| &c.text).eq(&self.dod)) {
            return Err(vec![
                "dod · 본문에서 원문을 복원할 수 없습니다. 기준과 줄바꿈을 확인하세요.".into(),
            ]);
        }
        if !files.is_empty() {
            body.push_str(&format!("\n\n{FILES}{files}"));
        }
        Ok(PreparedIssue {
            title,
            body,
            labels,
        })
    }
}

fn fence(line: &str) -> Option<&str> {
    let first = line.chars().next()?;
    if !matches!(first, '`' | '~') {
        return None;
    }
    let width = line.len() - line.trim_start_matches(first).len();
    (width >= 3).then(|| &line[..width])
}

fn checkbox(line: &str) -> Option<(bool, &str)> {
    match line.strip_prefix("- [")?.split_once("] ")? {
        (" ", text) => Some((false, text)),
        ("x" | "X", text) => Some((true, text)),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    Publish,
    Report,
    Sync,
}

#[derive(Default)]
struct Document<'a> {
    visible: Vec<(usize, &'a str)>,
    originals: BTreeMap<usize, (usize, String)>,
    malformed: Option<usize>,
}

fn scan(body: &str, mode: ReadMode) -> Document<'_> {
    let publishing = mode != ReadMode::Sync;
    let mut doc = Document::default();
    let mut lines = body.split_inclusive('\n').enumerate().peekable();
    let mut details = Vec::new();
    let mut comment = false;
    while let Some((index, raw)) = lines.next() {
        let line = raw.trim_end_matches(['\r', '\n']);
        let text = line.trim();
        let pos = index + 1;
        if comment || text.starts_with("<!--") {
            comment = !text.contains("-->");
            if publishing && details.is_empty() {
                doc.malformed.get_or_insert(pos);
            }
            continue;
        }
        if text.starts_with('>') {
            if publishing && details.is_empty() {
                doc.malformed.get_or_insert(pos);
            }
            continue;
        }
        if let Some(mark) = fence(text) {
            if publishing && details.is_empty() {
                doc.malformed.get_or_insert(pos);
            }
            if !lines.any(|(_, l)| l.trim().starts_with(mark) && fence(l.trim()) == Some(l.trim()))
            {
                doc.malformed.get_or_insert(pos);
            }
            continue;
        }
        let tag = text.to_ascii_lowercase();
        if tag.starts_with("<details>") || tag.starts_with("<details ") {
            if publishing
                && (line != "<details>"
                    || !details.is_empty()
                    || lines.peek().is_none_or(|(_, l)| l.trim_end() != SUMMARY))
            {
                doc.malformed.get_or_insert(pos);
            }
            if !tag.contains("</details>") {
                details.push(pos);
            }
            continue;
        }
        if tag == "</details>" {
            if details.pop().is_none() {
                doc.malformed.get_or_insert(pos);
            }
            continue;
        }
        if details.is_empty() {
            if !text.is_empty() {
                doc.visible.push((pos, line));
            }
        } else if text.starts_with("### 기준") {
            let number = text
                .strip_prefix("### 기준 ")
                .and_then(|s| s.strip_suffix(" 원문"))
                .and_then(|s| s.parse().ok());
            let opener = lines
                .next()
                .and_then(|(_, l)| l.trim().strip_suffix("text"));
            let (Some(n), Some(mark)) = (
                number,
                opener.filter(|m| m.starts_with("```") && fence(m) == Some(*m)),
            ) else {
                doc.malformed.get_or_insert(pos);
                continue;
            };
            let mut original = String::new();
            let closed = lines.any(|(_, l)| {
                if l.trim().starts_with(mark) && fence(l.trim()) == Some(l.trim()) {
                    if l.trim() != mark {
                        doc.malformed.get_or_insert(pos);
                    }
                    return true;
                }
                original.push_str(l);
                false
            });
            if !closed || original.trim().is_empty() || doc.originals.contains_key(&n) {
                doc.malformed.get_or_insert(pos);
            }
            if original.ends_with('\n') {
                original.pop();
            }
            if raw.ends_with("\r\n") && original.ends_with('\r') {
                original.pop();
            }
            doc.originals.insert(n, (pos, original));
        } else if publishing
            && text != SUMMARY
            && (tag.contains("<summary") || tag.contains("details>"))
        {
            doc.malformed.get_or_insert(pos);
        }
    }
    if let Some(open) = details.first() {
        doc.malformed.get_or_insert(*open);
    }
    if comment {
        doc.malformed.get_or_insert(body.lines().count());
    }
    doc
}

fn remaining(
    rows: Vec<(bool, &str)>,
    mut originals: BTreeMap<usize, (usize, String)>,
) -> Vec<Criterion> {
    rows.into_iter()
        .enumerate()
        .filter(|(_, (done, _))| !*done)
        .map(|(i, (_, text))| {
            let n = i + 1;
            Criterion {
                id: format!("dod-{n}"),
                text: originals
                    .remove(&n)
                    .map_or_else(|| text.to_owned(), |(_, original)| original),
            }
        })
        .collect()
}

pub(super) fn acceptance(body: &str) -> Result<Option<Vec<Criterion>>> {
    read_criteria(body, ReadMode::Sync)
}

pub fn target_files(body: &str) -> Option<Value> {
    let doc = scan(body, ReadMode::Sync);
    let lines = doc.visible.iter().map(|(_, line)| line.trim());
    let paths: Vec<_> = lines
        .skip_while(|line| *line != FILES)
        .skip(1)
        .take_while(|line| !line.starts_with("## ") && !line.starts_with("# "))
        .filter_map(listed_path)
        .collect();
    (!paths.is_empty()).then(|| json!(paths))
}

fn listed_path(line: &str) -> Option<&str> {
    let text = ["- ", "* ", "+ "]
        .iter()
        .find_map(|mark| line.strip_prefix(mark))?
        .trim();
    let (path, named) = match text.strip_prefix('`') {
        Some(quoted) => (quoted.split_once('`')?.0.trim(), true),
        None => (text, false),
    };
    let mut words = path.split_whitespace();
    let command = match (words.next()?, words.next()) {
        ("bash" | "sh" | "node" | "python" | "python3", Some(arg)) => {
            arg.starts_with('-') || [".sh", ".js", ".py"].iter().any(|end| arg.ends_with(end))
        }
        ("cargo" | "git" | "make" | "npm" | "npx", Some(arg)) => !arg.contains('.'),
        _ => false,
    } || path
        .split(" --")
        .skip(1)
        .any(|flag| flag.starts_with(char::is_alphanumeric));
    let shaped = named || path.contains(['/', '.']) && !path.contains(char::is_whitespace);
    let empty = ["없음", "해당 없음", "none", "n/a"].contains(&&*path.to_lowercase());
    let odd = empty || command || path.starts_with('~') || path.ends_with('.');
    let valid = || items::target_files(&json!({"target_files": [path]})).is_ok();
    (shaped && !odd && valid()).then_some(path)
}

fn read_criteria(body: &str, mode: ReadMode) -> Result<Option<Vec<Criterion>>> {
    let publishing = mode != ReadMode::Sync;
    let doc = scan(body, mode);
    let visible = doc.visible;
    let has = |heading: &str| visible.iter().any(|(_, line)| line.trim() == heading);
    let v2 = [WHY, WHAT, DONE]
        .into_iter()
        .filter(|heading| has(heading))
        .count()
        >= 2
        || !doc.originals.is_empty();
    if !v2 {
        let mut lines = visible.iter().map(|(_, l)| l.trim());
        if !lines.any(|l| l.starts_with("## DoD")) {
            return Ok(None);
        }
        let rows = lines
            .take_while(|l| !l.starts_with("## "))
            .filter_map(checkbox)
            .filter(|(_, text)| !text.trim().is_empty())
            .collect();
        return Ok(Some(remaining(rows, BTreeMap::new())));
    }
    if let Some(line) = doc.malformed {
        bail!("{line}줄 · 접힘, 표지 또는 원문 형식을 확인하세요.");
    }
    if publishing && let Some(i) = body.lines().position(|line| line.contains(PROGRESS)) {
        bail!("{}줄 · 진행 표지는 자동 댓글로 옮기세요.", i + 1);
    }
    let mut section = 0;
    let mut count = 0;
    let mut rows = Vec::new();
    let mut last_heading = 1;
    let mut after_criteria = false;
    for (pos, line) in visible {
        let text = line.trim();
        ensure!(
            !text.starts_with("### 기준 "),
            "{pos}줄 · 기준 원문을 접힌 칸에 넣으세요."
        );
        if matches!(text, WHY | WHAT | DONE) {
            ensure!(
                (!publishing || count > 0) && [WHY, WHAT, DONE].get(section) == Some(&text),
                "{pos}줄 · 공개 제목의 내용과 순서를 확인하세요."
            );
            section += 1;
            last_heading = pos;
            count = 0;
        } else if section == 3 {
            if let Some((checked, criterion)) = checkbox(line) {
                ensure!(
                    !after_criteria,
                    "{pos}줄 · 체크 목록을 완료 기준 한 곳에 모으세요."
                );
                ensure!(
                    !criterion.trim().is_empty(),
                    "{pos}줄 · 빈 완료 기준을 채우세요."
                );
                if publishing {
                    ensure!(
                        line.chars().count() <= 100,
                        "{pos}줄 · 완료 기준을 100자 이내로 줄이고 원문을 접으세요."
                    );
                    validate_public(criterion, mode)
                        .map_err(|e| anyhow::anyhow!("{pos}줄 · {e}"))?;
                }
                rows.push((checked, criterion));
            } else if publishing
                || text.starts_with("- [")
                || TASK.is_match(text)
                || text.starts_with("## DoD")
            {
                bail!("{pos}줄 · 완료 기준을 - [ ] 문장으로 한 줄씩 적으세요.");
            } else if text.starts_with("## ") || text.starts_with("# ") {
                after_criteria = true;
            }
        } else if publishing {
            ensure!(
                section != 0 || count == 0,
                "{pos}줄 · 요약은 한 줄만 적으세요."
            );
            validate_public(line, mode).map_err(|e| anyhow::anyhow!("{pos}줄 · {e}"))?;
            count += 1;
        } else if TASK.is_match(text) || text.starts_with("## DoD") {
            bail!("{pos}줄 · 체크 목록을 완료 기준 한 곳에 모으세요.");
        }
    }
    ensure!(
        section == 3 && !rows.is_empty(),
        "{last_heading}줄 · 왜 하나요, 무엇이 달라지나요, 완료 기준을 순서대로 채우세요."
    );
    for (n, (pos, _)) in &doc.originals {
        ensure!(
            (1..=rows.len()).contains(n),
            "{pos}줄 · 기준 {n} 원문 순번을 확인하세요."
        );
    }
    Ok(Some(remaining(rows, doc.originals)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "한 줄 요약\n\n진행 10개 중 9개 끝남\n\n## 왜 하나요\n이유\n\n## 무엇이 달라지나요\n- 변화\n\n## 완료 기준\n";

    fn draft(text: &str) -> IssueDraft {
        IssueDraft {
            title: "목록에 필터가 남는다".into(),
            background: "#12345678 요청을 2026-12-26에 받았다.".into(),
            content: vec!["조건을 복원한다.".into()],
            dod: vec![text.into()],
            ..Default::default()
        }
    }

    #[test]
    fn public_limits_and_originals_round_trip() {
        for unit in ["한", "a", "🧭"] {
            for n in [93, 94] {
                assert!(draft(&unit.repeat(n)).prepare().is_ok());
            }
            let errors = draft(&unit.repeat(95)).prepare().unwrap_err();
            assert!(errors[0].contains("101자"));
        }
        let mut listed = draft("보인다");
        listed.target_files = vec!["src/A.rs".into(), "design notes.md".into()];
        let listed = listed.prepare().unwrap();
        assert!(
            listed
                .body()
                .ends_with("\n\n## 대상 파일\n- `src/A.rs`\n- `design notes.md`")
        );
        assert_eq!(
            target_files(listed.body()),
            Some(json!(["src/A.rs", "design notes.md"]))
        );
        assert_eq!(
            acceptance(listed.body()).unwrap().unwrap()[0].text,
            "보인다"
        );
        let original = "원문\r\n```text\n- [ ] 예시\n</details>\n```\n조건 3개를 모두 지킨다.";
        let mut input = draft(original);
        input.dod_summaries.insert(1, "조건을 지킨다.".into());
        let issue = input.prepare().unwrap();
        assert_eq!(acceptance(issue.body()).unwrap().unwrap()[0].text, original);
        for changed in [
            issue.body().replace("기준 1", "기준 2"),
            issue.body().replace("````text", "```text"),
            issue.body().replace("<details>", "<details open>"),
            issue.body().replace(SUMMARY, "<summary>deadbee</summary>"),
            issue
                .body()
                .replace("</details>\n```", "<!-- adk-progress:start -->\n```"),
            format!("{}\nproject/issue-1", issue.body()),
        ] {
            assert!(
                read_criteria(&changed, ReadMode::Publish).is_err(),
                "{changed}"
            );
        }
    }

    #[test]
    fn public_fields_reject_metadata_and_injected_tasks() {
        let route = "GET /api/docs/kanban 응답을 확인한다";
        assert!(draft(route).prepare().is_err());
        assert!(draft(route).prepare_report().is_ok());
        for path in [
            "/api/docs/../internal/config",
            "/api/docs/main.rs",
            "/api/agents/abcdeff",
        ] {
            assert!(draft(path).prepare_report().is_err(), "{path}");
        }
        for private in [
            "src/main.rs",
            "abcdeff",
            " error 발생",
            "adk-progress:start",
        ] {
            assert!(
                draft(&format!("{route} {private}"))
                    .prepare_report()
                    .is_err()
            );
        }
        let mut conflict = draft("보인다");
        conflict.labels = vec!["agent:first".into(), "Agent:second".into()];
        assert!(conflict.prepare().unwrap_err()[0].contains("labels"));
        for value in [
            "i11377-build",
            "project/issue-1",
            "커밋 1234567",
            "abcdef0",
            "a123456789012345678901234567890123456789",
            "https://github.com/a/b/commit/1234567",
            "<!-- tracker -->",
            "src/main.rs",
            "ERROR: crash",
            "내용\r\n- [ ] 추가",
            " ",
        ] {
            let mut issue = draft(value);
            issue.title = value.into();
            issue.summary = Some(value.into());
            assert!(issue.prepare().unwrap_err().len() >= 3, "{value}");
        }
        for value in ["[bug] 화면", "fix: 화면"] {
            let mut issue = draft("화면이 열린다");
            issue.title = value.into();
            assert!(issue.prepare().unwrap_err()[0].contains("labels"));
        }
    }

    #[test]
    fn only_listed_repository_paths_become_target_files() {
        for (body, expected) in [
            (
                "## 대상 파일\n- src/a.rs\n* `src/b.rs` 시험\n\n+ `Makefile`\n## 기타\n- src/c.rs",
                json!(["src/a.rs", "src/b.rs", "Makefile"]),
            ),
            (
                "## 대상 파일\r\n- src/a.rs\r\n- .github/x.yml\r\n",
                json!(["src/a.rs", ".github/x.yml"]),
            ),
            (
                "## 대상 파일\n- ../a.rs\n- /etc/hosts\n- ~/a.rs\n- src/*.rs\n- C:\\a.rs\n- https://a.b/c",
                Value::Null,
            ),
            (
                "## 대상 파일\n- 없음\n- 없음.\n- src/a.rs를 고친다 모두\n- `cargo test src/a.rs`\nsrc/b.rs",
                Value::Null,
            ),
            (
                "## 대상 파일\n- `Makefile` 빌드\n- `docs/설치 안내.md` 고침\n- `설치 안내.md`\n- `My Docs/a.md`\n- `design notes.md`\n- `release notes/v1 draft`\n- `git notes.md`\n- `docs/a -- b.md`",
                json!([
                    "Makefile",
                    "docs/설치 안내.md",
                    "설치 안내.md",
                    "My Docs/a.md",
                    "design notes.md",
                    "release notes/v1 draft",
                    "git notes.md",
                    "docs/a -- b.md"
                ]),
            ),
            (
                "## 대상 파일\n- `없음`\n- `없음` 아직\n- `해당 없음`\n- N/A\n- `python3 scripts/a.py`\n- `scripts/a.py --all`\n- `scripts/a.py --to src/b.rs`\n- `cargo test`\n- `python3 -m pytest a.py`\n- `bash scripts/a.sh src/b.rs`",
                Value::Null,
            ),
            ("## 대상 파일\n\n## DoD\n- [ ] src/a.rs", Value::Null),
            (
                "```\n## 대상 파일\n- src/a.rs\n```\n> ## 대상 파일\n- src/a.rs",
                Value::Null,
            ),
            ("src/a.rs를 고친다\n- src/b.rs", Value::Null),
        ] {
            assert_eq!(json!(target_files(body)), expected, "{body}");
        }
    }

    #[test]
    fn sync_preserves_positions_and_distinguishes_absent_from_complete() {
        let legacy = "```\n## DoD\n- [ ] 예시\n```\n## DoD (기존)\n- [x] 끝\n- [ ] 하나\n## 기타\n- [ ] 아님";
        let result = acceptance(legacy).unwrap().unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, "dod-2");
        assert!(acceptance("## 완료 기준\n- [ ] 하나").unwrap().is_none());
        let body = format!(
            "{HEAD}- [x] 끝\n- [ ] 동일\n> - [ ] 인용\n<details>\n{SUMMARY}\n\n- [ ] 예시\n### 기준 2 원문\n```text\n조건 하나\n조건 둘\n```\n\n</details>\n- [X] 끝\n- [ ] 동일"
        );
        for done in [9, 10, 10, 8] {
            let text = body.replace("9개 끝남", &format!("{done}개 끝남"));
            let result = acceptance(&text).unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(result).unwrap(),
                serde_json::json!([{"id":"dod-2","text":"조건 하나\n조건 둘"},{"id":"dod-4","text":"동일"}])
            );
        }
        let edited = body
            .replace(
                "이유",
                "이슈/PR/댓글 사진 src/main.rs\n\n```md\n- [ ] 예시\n```\n<!-- 변경 -->",
            )
            .replace(SUMMARY, "<summary>조사 기록</summary>")
            .replace("동일", &"한".repeat(101));
        let criteria = acceptance(&edited).unwrap().unwrap();
        assert_eq!(criteria.len(), 2);
        assert_eq!(criteria[0].text, "조건 하나\n조건 둘");
        assert_eq!(criteria[1].id, "dod-4");
        assert_eq!(criteria[1].text, "한".repeat(101));
        let many = format!("{HEAD}{}", "- [ ] 동일\n".repeat(58)).replace('\n', "\r\n");
        assert_eq!(acceptance(&many).unwrap().unwrap().len(), 58);
        assert_eq!(
            acceptance(&many.replace("[ ]", "[X]")).unwrap(),
            Some(vec![])
        );
        for extra in [
            "## 완료 기준\n- [ ] 추가",
            "## 별도 기록\n- [ ] 예시",
            "### 기준 4 원문\n```text\n원문\n```",
            "  - [ ] 중첩",
            "- [ ] ",
            "<details>",
        ] {
            assert!(acceptance(&format!("{body}\n{extra}")).is_err());
        }
        let manual = include_str!("../../.github/ISSUE_TEMPLATE/issue.md")
            .split("---\n")
            .nth(2)
            .unwrap();
        assert_eq!(acceptance(manual).unwrap().unwrap().len(), 1);
    }
}
