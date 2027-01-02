use super::super::local_api::answer_choice;
use super::*;
use crate::services::chat::cards::receipt::{ASK, ITEM, answer_token, pending_card, question};
use crate::services::chat::models::auto::{private, work};
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
pub(in crate::services::chat) use cards::advance_answer as advance;
use chrono::{DateTime, Utc};
use pulldown_cmark::{Event, Parser};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};
use tokio::time::{Duration, Instant, timeout, timeout_at};

static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\s*>>> .*|^\s*>[^\n]*|```.*?(?:```|\z)|~~~.*?(?:~~~|\z)|`[^`\n]*`").unwrap()
});
static REQUEST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"시면|(?:해|알려|골라)\s*(?:주세요|(?:주면|줘요?)\b)").unwrap());

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[①-⑳]|\d+번").unwrap());
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[①-⑳]|\d+").unwrap());
static RUN: LazyLock<Regex> = LazyLock::new(|| {
    let join = r"\s*(?:[,·/]|와|과|하고|이나|나|및|또는|혹은)\s*";
    Regex::new(&format!(r"[①-⑳](?:{join}[①-⑳])+|(?:\d+번?{join})+\d+번")).unwrap()
});
static EXCEPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:.*(?:중에서?|가운데))?(.*(?:제외[하한했입]|빼고|뺀|(?:번|[①-⑳])\s*(?:대신|말고)))",
    )
    .unwrap()
});
static REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"완료(?:[한했됐된됨]|입니다|[^가-힣\s]|$)|끝[났난]|마친|[했았었였쳤났됐냈겼렸](?:습니다|어요|음|다)|중(?:입니다|이에요)").unwrap()
});
static REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:주|라고\s*하|승인하|동의하|괜찮으)시면.*(?:겠|게요)|해\s*주세요").unwrap()
});
static OPTIONAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"면,?\s.*주세요").unwrap());
static BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^\s*](?:[^*]*[^\s*])?)\*\*").unwrap());

static INLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\s)\d+[.)]\s+").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-*•]\s+(.+)$").unwrap());
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:#{1,6}\s+(.+)|\*\*([^*]+)\*\*)$").unwrap());
static SENTENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[.!:]\**(?:\s+|$)").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\S+").unwrap());
static JOIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:와|과|이랑|하고|이나)\s+|\s+(?:또는|혹은|아니면)\s+|\s*[,/·]\s*").unwrap()
});
static CLAUSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[?？]\s+|까요,\s*)(?:아니면\s+)?|지,?\s+").unwrap());
static AMONG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+(?:중|가운데)(?:에서?)?(?:\s.*)?$").unwrap());
static PARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?\S{2})(?:으로|로|을|를|은|는|에서|에)$").unwrap());

pub(super) type Choice = (String, String);
pub(super) type Decision = (&'static str, &'static str, Option<(Vec<Choice>, String)>);

pub(super) fn excluded(text: &str) -> Option<Decision> {
    if text.contains("결정 포럼")
        || text.contains("discord.com/channels/")
        || text.ends_with("답이 길이 한도에서 잘렸어요.)")
    {
        return Some(("rule_skip", "not_candidate", None));
    }
    let masked = mask(text);
    (!asks(&masked) && groups(&masked).is_empty()).then_some(("not_question", "no_question", None))
}

fn mask(text: &str) -> String {
    let hide = |found: &regex::Captures| {
        let chars = found[0].chars();
        chars
            .map(|c| if c == '\n' { c } else { '\0' })
            .collect::<String>()
    };
    MARKUP.replace_all(text, hide).into_owned()
}

fn asks(text: &str) -> bool {
    ASK.is_match(text) || REQUEST.is_match(text)
}

fn trial(agent: &str) -> bool {
    matches!(agent, "claude" | "codex" | "antigravity")
        || agent.ends_with("-e2e") && !private(agent)
}

fn judged(agent: &str) -> bool {
    work(agent) || trial(agent)
}

fn urgency(text: &str) -> (bool, bool) {
    let strong = (ASK.is_match(text) || REPLY.is_match(text)) && !OPTIONAL.is_match(text);
    (!strong, !asks(text))
}

fn asking(line: &str) -> Option<&str> {
    let sentences = line.split_inclusive(['?', '？']);
    let sentences = sentences
        .flat_map(|s| SENTENCE.split(s))
        .filter(|s| asks(s));
    sentences.min_by_key(|s| urgency(s)).map(str::trim)
}

fn heading(question: &str) -> String {
    let unbold = BOLD.replace_all(question, "$1");
    let parts = Parser::new(&unbold).filter_map(|event| match event {
        Event::Code(s) => Some(("\0".repeat(s.len()), s.into_string())),
        Event::Text(s) | Event::Html(s) => Some((s.to_string(), s.into_string())),
        _ => None,
    });
    let (masked, plain): (String, String) = parts.unzip();
    let asked = asking(&masked)
        .filter(|_| plain.chars().count() > 40)
        .map(|s| {
            let at = s.as_ptr() as usize - masked.as_ptr() as usize;
            &plain[at..at + s.len()]
        });
    asked.unwrap_or(&plain).trim().replace('\n', " ")
}

fn request(agent: &str, lines: &[&str]) -> Option<usize> {
    let shown = |s: &str| s.contains(|c: char| c != '\0' && !c.is_whitespace());
    let lines = lines.iter().enumerate().rev();
    let mut lines = lines.filter(|(_, s)| shown(s) && !ITEM.is_match(s));
    let found = if judged(agent) {
        lines
            .filter(|(_, s)| asks(s))
            .min_by_key(|(_, s)| asking(s).map(|s| (urgency(s), urgency(s).0 && !ASK.is_match(s))))
    } else {
        lines.by_ref().take(2).find(|(_, s)| ASK.is_match(s))
    };
    found.map(|(at, _)| at)
}

type Item<'a> = (&'a str, Choice);
type Group<'a> = Vec<Item<'a>>;
type Listed<'a> = (usize, (usize, Item<'a>));

fn marks(text: &str) -> Vec<Item<'_>> {
    let marks: BTreeSet<&str> = text.matches(|c: char| ('①'..='⑳').contains(&c)).collect();
    let marks = marks.into_iter();
    marks.map(|s| (s, (s.to_owned(), s.to_owned()))).collect()
}

fn item(line: &str) -> Option<(usize, Item<'_>)> {
    if let Some(found) = ITEM.captures(line) {
        let (number, text) = (found.get(1)?.as_str(), found.get(2)?.as_str().trim());
        return Some((number.parse().ok()?, (text, (number.into(), text.into()))));
    }
    let mark = line.chars().next().filter(|c| ('①'..='⑳').contains(c))?;
    let text = line[mark.len_utf8()..].trim();
    (marks(text).is_empty() && !asks(line)).then(|| {
        (
            mark as usize - '①' as usize + 1,
            (text, (mark.into(), mark.into())),
        )
    })
}

fn choice(text: &str) -> Item<'_> {
    let head = text.split([':', '—']).next().unwrap_or_default();
    let short = [text, head.trim_matches([' ', '*'])];
    let short = short.into_iter().find(|s| s.encode_utf16().count() <= 80);
    (
        text,
        (short.unwrap_or_default().to_owned(), text.to_owned()),
    )
}

fn words(text: &str, last: bool, most: usize) -> Vec<&str> {
    let words: Vec<_> = WORD.find_iter(text).collect();
    let spans = (1..=most.min(words.len())).map(|n| match last {
        true => &text[words[words.len() - n].start()..],
        false => &text[words[0].start()..words[n - 1].end()],
    });
    spans.collect()
}

fn clean(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || "*'\"‘’“”「」".contains(c))
}

fn bare(text: &str) -> &str {
    let text = clean(text);
    let stem = PARTICLE.captures(text).and_then(|found| found.get(1));
    stem.map_or(text, |m| clean(m.as_str()))
}

fn joined(clause: &str) -> Vec<Group<'_>> {
    let mut found = Vec::new();
    let parts: Vec<&str> = JOIN.split(clause).collect();
    for at in 0..parts.len() {
        for last in at + 1..parts.len().min(at + 5) {
            let middle = &parts[at + 1..last];
            if middle.iter().any(|s| s.split_whitespace().count() > 3) {
                break;
            }
            let among = AMONG.find(parts[last]);
            let tail = among.map_or(parts[last], |m| &parts[last][..m.start()]);
            let ends = words(tail, false, if among.is_some() { 3 } else { 2 });
            let whole = among.map(|_| clean(tail));
            let ends: Vec<&str> = ends.into_iter().map(bare).chain(whole).collect();
            for first in words(parts[at], true, 3) {
                for end in &ends {
                    let named = std::iter::once(first).chain(middle.iter().copied());
                    found.push(named.chain([*end]).map(|s| choice(clean(s))).collect());
                }
            }
        }
    }
    found
}

fn opposed(sentence: &str) -> Vec<Group<'_>> {
    let openings = |clause| {
        let all = words(clause, false, 3);
        let most = all.len().saturating_sub(1).max(1);
        all.into_iter().take(most).map(bare)
    };
    let mut found = Vec::new();
    let clauses: Vec<&str> = CLAUSE.split(sentence).collect();
    for pair in clauses.windows(2) {
        for first in openings(pair[0]) {
            found.extend(openings(pair[1]).map(|last| [first, last].map(choice).into()));
        }
    }
    found
}

fn sound(group: &Group) -> bool {
    let whole = |(text, (short, _)): &Item| {
        let task = ["[ ]", "[x]", "[X]"].iter().any(|s| text.starts_with(s));
        let cut = text.contains('\0') || text.ends_with('…') || text.ends_with("...");
        !short.is_empty() && !cut && !task
    };
    let texts: BTreeSet<_> = group.iter().map(|(text, _)| text).collect();
    let shorts: BTreeSet<_> = group.iter().map(|(_, (short, _))| short).collect();
    texts.len() == group.len()
        && shorts.len() == group.len()
        && group.iter().all(whole)
        && !group.iter().all(|(text, _)| REPORT.is_match(text))
}

fn ranked<'a>(source: &str, mut groups: Vec<Group<'a>>) -> Vec<((bool, bool), usize, Group<'a>)> {
    let paired = |s: &str| s.matches('(').count() == s.matches(')').count();
    groups.retain(|group| group.iter().all(|(s, _)| !asks(s) && paired(s)) && sound(group));
    let groups = groups.into_iter().enumerate();
    groups
        .map(|(nth, group)| (urgency(source), nth, group))
        .collect()
}

fn groups(masked: &str) -> Vec<Group<'_>> {
    let lines: Vec<&str> = masked.lines().map(str::trim).collect();
    let listed = numbered(&lines);
    let lists = listed.chunk_by(|_, (_, next)| next.0 != 1);
    let lists = lists.map(|list| list.iter().map(|(_, (_, item))| item.clone()).collect());
    let lists: Vec<Group> = lists.collect();
    let mut found = lists.clone();
    let mut spoken = Vec::new();
    found.extend(lists.iter().cloned().map(|mut list| {
        list.retain(|(text, _)| !REPORT.is_match(text));
        list
    }));
    let outer = masked
        .lines()
        .filter(|s| s.trim_start() == *s && !s.is_empty());
    let outer: Vec<&str> = outer.collect();
    for block in outer.chunk_by(|a, b| BULLET.is_match(a) == BULLET.is_match(b)) {
        let items = block.iter().filter_map(|s| BULLET.captures(s)?.get(1));
        found.push(items.map(|m| choice(m.as_str().trim())).collect());
    }
    for level in 0..=6 {
        let same = |s: &&&str| s.chars().take_while(|c| *c == '#').count() == level;
        let titles = lines.iter().filter(same).filter_map(|s| TITLE.captures(s));
        let titles = titles.filter_map(|m| m.get(1).or(m.get(2)));
        let titles: Group = titles.map(|m| choice(m.as_str().trim())).collect();
        let runs = (2..=5).rev().flat_map(|size| titles.windows(size));
        let runs = runs.map(<[Item]>::to_vec).filter(sound).enumerate();
        spoken.extend(runs.map(|(nth, run)| ((true, false), nth, run)));
        found.push(titles);
    }
    for line in &lines {
        let items = INLINE.split(line).skip(1).map(|s| {
            let end = SENTENCE.find_iter(s).find(|m| !m.as_str().starts_with(':'));
            let text = s[..end.map_or(s.len(), |m| m.end())].trim();
            let whole = text.strip_suffix(['.', '!']);
            choice(whole.filter(|s| !s.ends_with('.')).unwrap_or(text))
        });
        found.push(items.collect());
    }
    for table in lines.chunk_by(|a, b| a.starts_with('|') && b.starts_with('|')) {
        if let [head, _, body @ ..] = table
            && head.starts_with('|')
        {
            let cell = |s| choice(str::trim_matches(s, [' ', '*']));
            let head: Group = head.trim_matches('|').split('|').map(cell).collect();
            found.extend([head[1..].to_vec(), head]);
            let first = body.iter().filter_map(|s| s.split('|').nth(1));
            found.push(first.map(cell).collect());
        }
    }
    let prose = |s: &&&str| !BULLET.is_match(s) && !s.starts_with('|') && item(s).is_none();
    for sentence in lines.iter().filter(prose).flat_map(|s| SENTENCE.split(s)) {
        for clause in sentence.split_inclusive(['?', '？']) {
            if numbers(clause).is_empty() {
                spoken.extend(ranked(clause, joined(clause.trim_end_matches(['?', '？']))));
            }
        }
        let named = numbers(sentence);
        if named.is_empty() {
            spoken.extend(ranked(sentence, opposed(sentence)));
            continue;
        }
        let runs = RUN.find_iter(sentence).map(|m| numbers(m.as_str()));
        for named in runs.chain([named.clone()]) {
            let has = |list: &&Group| {
                let mut named = named.iter();
                named.all(|n| list.iter().any(|(_, x)| x.0 == *n))
            };
            let mut pointed = lists.iter().filter(has).peekable();
            if pointed.peek().is_none() {
                let mut shown = marks(sentence);
                shown.retain(|(mark, _)| named.contains(mark));
                found.push(shown);
            }
            for list in pointed {
                let (kept, rest) = list
                    .iter()
                    .cloned()
                    .partition(|(_, x)| named.contains(x.0.as_str()));
                found.extend([kept, rest]);
            }
        }
    }
    let mut kept: Vec<Group> = Vec::new();
    spoken.reverse();
    spoken.sort_by_key(|(urgency, nth, _)| (*urgency, *nth));
    let spoken = spoken.into_iter().map(|(_, _, group)| group);
    for group in found.into_iter().chain(spoken) {
        let same = |other: &Group| other.iter().map(|x| x.0).eq(group.iter().map(|x| x.0));
        let few = kept.len() < 32 && (2..=5).contains(&group.len());
        if few && sound(&group) && !kept.iter().any(same) {
            kept.push(group);
        }
    }
    kept
}

fn numbers(text: &str) -> BTreeSet<&str> {
    let runs = RUN
        .find_iter(text)
        .flat_map(|run| TOKEN.find_iter(run.as_str()));
    let found = runs.chain(NUMBER.find_iter(text)).map(|m| m.as_str());
    found.map(|s| s.trim_end_matches('번')).collect()
}

fn numbered<'a>(lines: &[&'a str]) -> Vec<Listed<'a>> {
    let items = lines.iter().enumerate();
    items.filter_map(|(at, &s)| Some((at, item(s)?))).collect()
}

fn nearest<'a>(
    lines: &[&str],
    at: usize,
    pointed: bool,
    items: &[Listed<'a>],
) -> Option<Group<'a>> {
    let lists = items.chunk_by(|_, (_, next)| next.0 != 1);
    let alone = lists.clone().count() == 1;
    let near = lists.filter_map(|list| {
        let (first, last) = (list[0].0, list[list.len() - 1].0);
        let between = lines.get(last + 1..at).or(lines.get(at + 1..first));
        let between = between.unwrap_or_default();
        let far = between.iter().any(|s| !s.is_empty());
        let filled = lines[first..=last].iter().filter(|s| !s.is_empty());
        let whole =
            filled.count() == list.len() && list.iter().map(|(_, (n, _))| *n).eq(1..=list.len());
        let group: Group = list.iter().map(|(_, (_, item))| item.clone()).collect();
        (whole && sound(&group) && (!far || pointed && alone))
            .then_some(((!between.is_empty(), last < at), group))
    });
    Some(near.min_by_key(|(rank, _)| *rank)?.1)
}

fn linked(lines: &[&str], at: usize) -> Option<Vec<Choice>> {
    let mut sentences = lines[at].split_inclusive(['.', '?', '!', '？']).rev();
    let scope = sentences
        .find(|s| EXCEPT.is_match(s) || (NUMBER.is_match(s) && (asks(s) || !REPORT.is_match(s))));
    let scope = scope.unwrap_or_default();
    let except = EXCEPT.captures(scope).and_then(|found| found.get(1));
    let rest = except.map_or(scope.to_owned(), |m| scope.replacen(m.as_str(), "", 1));
    let run = RUN
        .find_iter(&rest)
        .last()
        .map_or(&rest[..], |m| m.as_str());
    let named = Some(numbers(run)).filter(|named| named.len() > 1);
    let named = named.unwrap_or_default();
    let pointed = !scope.is_empty() || lines[at].contains("번호");
    let direct: String = named.iter().copied().collect();
    let mut offered = nearest(lines, at, pointed, &numbered(lines)).unwrap_or_default();
    if !named.iter().all(|n| offered.iter().any(|(_, x)| x.0 == *n)) {
        offered = marks(&direct);
    }
    if let Some(except) = except.map(|m| m.as_str()) {
        let (gone, done, total) = (numbers(except), REPORT.is_match(except), offered.len());
        offered.retain(|(text, x)| {
            let report = done && REPORT.is_match(text);
            !report && !gone.contains(x.0.as_str()) && !except.contains(text)
        });
        if named.is_empty() && offered.len() == total {
            offered.clear();
        }
    }
    offered.retain(|(_, x)| named.is_empty() || named.contains(x.0.as_str()));
    let fits = (2..=5).contains(&offered.len());
    (fits || except.is_some()).then(|| offered.into_iter().map(|(_, x)| x).collect())
}

pub(super) fn record(agent: &str, provider: &str, (result, reason, _): &Decision) {
    let ai = match provider {
        "claude" | "codex" | "antigravity" => provider,
        _ => "other",
    };
    let (kind, route) = match agent {
        _ if work(agent) => ("work", "classifier"),
        _ if trial(agent) => ("test", "classifier"),
        _ if agent.ends_with("-e2e") => ("test", "rules"),
        _ => ("other", "rules"),
    };
    tracing::info!(ai = %ai, channel_kind = %kind, route = %route, result = %result, reason = %reason, "answer_button_decision");
}

pub(super) async fn classify(
    agent: &str,
    text: &str,
    decide: impl AsyncFn(&Value) -> Result<Value, String>,
) -> Decision {
    let masked = mask(text);
    let lines: Vec<&str> = masked.lines().map(str::trim).collect();
    let asked = request(agent, &lines);
    let attach = |reason, items: Vec<Choice>| match asked.and_then(|at| text.lines().nth(at)) {
        Some(line) => ("attached", reason, Some((items, line.trim().to_owned()))),
        None => ("rule_skip", "not_single", None),
    };
    let yes_no = || {
        let items = ["네", "아니요"].map(|s| (s.to_owned(), s.to_owned()));
        attach("yes_no", items.into())
    };
    let list = || {
        let found = asked.and_then(|at| linked(&lines, at));
        match found.filter(|items| (2..=5).contains(&items.len())) {
            Some(items) => attach("numbered", items),
            None => ("rule_skip", "missing_numbered", None),
        }
    };
    static DANGER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("삭제|지우|지울|지워|없애|제거|비우|버리|결제|주문|구매|송금|보내|보낼|보냅|발송|외부|공개|게시|업로드|올리|올릴").unwrap()
    });
    if !work(agent) && judged(agent) && DANGER.is_match(text) {
        return ("rule_skip", "danger", None);
    }
    if !judged(agent) {
        static OPEN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("어느|어떤|어떻게|언제|어디|무엇|얼마|몇 ").unwrap());
        static SINGLE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:할까요|맞나요|될까요|볼까요|드릴까요|괜찮나요|좋을까요)[?？]?$")
                .unwrap()
        });
        static PICK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:(?:골라|선택해)\s*주세요|번호로 알려(?:\s*주세요)?)[.!?？]?$").unwrap()
        });
        let plain = MARKUP.replace_all(text, "");
        let Some(asked) = question(&plain) else {
            let reason = if ASK.is_match(&plain) {
                "not_closing"
            } else {
                "no_question"
            };
            return ("not_question", reason, None);
        };
        let closing = plain.trim_end().ends_with(['?', '？']);
        let multiple = plain.matches(['?', '？']).count() > 1;
        return match asked {
            _ if DANGER.is_match(text) => ("rule_skip", "danger", None),
            _ if multiple => ("rule_skip", "many_questions", None),
            q if PICK.is_match(q) || OPEN.is_match(q) => list(),
            _ if SINGLE.is_match(plain.trim()) => yes_no(),
            _ if closing => ("rule_skip", "not_single", None),
            _ => ("not_question", "not_closing", None),
        };
    }
    let deadline = Instant::now() + Duration::from_millis(1500);
    let judge = async |question: &str, options: Value| -> Result<String, Decision> {
        let body = json!({"format":"choice","state":text,"question":question,"options":options});
        let result = match timeout_at(deadline, decide(&body)).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => return Err(("error", "api", None)),
            Err(_) => return Err(("timeout", "deadline", None)),
        };
        let answer = result["answer"].as_str().unwrap_or_default();
        match result["probabilities"][answer].as_f64() {
            Some(p) if p < 0.6 => Err(("low_probability", "below_threshold", None)),
            Some(_) => Ok(answer.to_owned()),
            None => Err(("error", "invalid_reply", None)),
        }
    };
    let kind = judge(
        "이 답을 받은 사용자가 지금 어떻게 답하면 되는가?",
        json!([
            [
                "예아니오",
                "이 글을 읽는 사용자가 정할 것이 글 전체에 하나뿐이고, 네라고 할 때와 아니요라고 할 때의 뜻이 저마다 하나로 정해진다. 할까요, 맞나요로 묻거나 진행할지 정해 달라, 확정하거나 승인해 주시면 진행하겠다는 말이다. 여러 일을 묶어 한꺼번에 진행할지 물어도 하나다. 번호 목록이 고를 후보가 아니라 이유, 할 일, 기준이어도, 뒤에 보고나 추천, 답이 없을 때 할 일이 이어져도 여기다. '세 시가 되면 배포해도 될지 알려 주세요'처럼 할 일에 조건이 붙은 승인도 여기다"
            ],
            [
                "목록",
                "이 글을 읽는 사용자가 정할 것이 글 전체에 하나뿐이고, 답 안에 적힌 둘 이상의 후보 가운데 하나를 고르라고 묻는다. 후보를 번호, 글머리, 문장 속 어디에 적었든, 물음표 없이 그 후보를 두고 정하시면, 골라 주시면, 알려 주세요라고 하든 여기다"
            ],
            [
                "직접",
                "사용자가 글로 써야 하는 정보를 묻는다. 안을 확정하기 전에 필요한 사실을 먼저 묻는 것, 정할 것을 둘 이상 묻는 것, 고르거나 승인하면서 다른 정보도 적어 달라는 것도 여기다"
            ],
            [
                "없음",
                "이 글을 읽는 사용자에게 지금 답을 구하는 물음이 없거나, 네와 아니요가 어느 쪽으로도 읽힌다. 스스로 묻고 답한 글, 다른 곳에서 기다리는 답이나 다른 사람이 정할 것을 알리는 보고, 묻지 않고 추천이나 남은 일만 적은 보고가 여기다. '그 시간이 곤란하시면 말씀해 주세요'처럼 답할지에 조건이 붙어 곤란하시면, 다르면, 원하시면, 바꾸고 싶은 점이 있으면 말씀해 달라는 말과, 사실을 물은 뒤 그렇다면 말씀해 달라는 말도 여기다. 다른 선택지와 헷갈리면 여기다"
            ],
            [
                "되돌리기 어려운 승인",
                "지우기, 결제와 주문, 밖으로 보내기(메일 발송 포함), 외부 공개 중 하나를 허락할지 묻는다. 본문에 적고 이대로 할까요로 끝나도 다른 선택지보다 우선한다. 배포, 진행, 전달만 묻는 것은 제외한다"
            ]
        ]),
    );
    match kind.await.as_deref() {
        Ok("예아니오") => return yes_no(),
        Ok("목록") => {}
        Ok("직접") => return ("rule_skip", "free_text", None),
        Ok("없음") => return ("not_question", "no_question", None),
        Ok("되돌리기 어려운 승인") => return ("irreversible", "approval", None),
        Ok(_) => return ("error", "invalid_reply", None),
        Err(skip) => return skip.clone(),
    }
    let mut groups = groups(&masked);
    if groups.is_empty() {
        return ("rule_skip", "missing_numbered", None);
    }
    let shown = groups.iter().enumerate().map(|(at, group)| {
        let texts = group
            .iter()
            .map(|(text, _)| text.chars().take(80).collect());
        json!([
            (at + 1).to_string(),
            texts.collect::<Vec<String>>().join(" / ")
        ])
    });
    let none = json!([
        "없음",
        "고르라는 보기가 위 묶음에 없다. 위 묶음은 이미 한 일, 할 일, 이유, 물어보는 정보일 뿐이다"
    ]);
    let options = shown.chain([none]).collect();
    let picked = judge(
        "사용자에게 지금 하나를 고르라고 내놓은 보기들은 어느 묶음인가?",
        options,
    );
    match picked.await {
        Ok(label) if label == "없음" => ("rule_skip", "missing_numbered", None),
        Ok(label) => match label.parse::<usize>() {
            Ok(at @ 1..) if at <= groups.len() => {
                let group = groups.swap_remove(at - 1);
                attach(
                    "numbered",
                    group.into_iter().map(|(_, item)| item).collect(),
                )
            }
            _ => ("error", "invalid_reply", None),
        },
        Err(skip) => skip,
    }
}

pub(super) async fn free(
    scope: &Scope,
    channel: u64,
    parent: u64,
    agent: &str,
    start: DateTime<Utc>,
    through: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT NOT EXISTS(
        SELECT FROM discord_chat_cards c WHERE c.channel_id=$1 AND c.agent_id=$2 AND c.created_at>=$3
        AND c.card_token NOT LIKE 'a1157e12a1157e12%' AND c.discord_view<>'text' AND CASE WHEN c.kind IS NOT NULL
          THEN c.kind<>'view' ELSE EXISTS (SELECT FROM jsonb_array_elements(c.snapshot#>'{createSurface,components}') AS e
          WHERE e->>'component' IN ('Button','LinkButton','Select','ChoicePicker','Overflow','Modal')) END)
        AND NOT EXISTS(SELECT FROM decision_requests WHERE requester_agent_id=$2 AND logical_channel_id=$4
          AND target_channel_id=$1::bigint::text AND created_at>=$3)
        AND NOT EXISTS(SELECT FROM kv_meta WHERE setting_name='session_choice'
          AND value::jsonb->>'channel'=$1::bigint::text AND value::jsonb->>'provider'=$5
          AND value::jsonb->>'state'<>'closed')
        AND NOT EXISTS(SELECT FROM kv_meta WHERE setting_name='answer_cutoff'
          AND scope_key=$1::bigint::text AND value::timestamptz>$8)
        AND NOT EXISTS(SELECT FROM intake_session_owners WHERE raw_channel_id=$1::bigint::text
          AND provider=$5 AND status='active' AND (owner_instance_id,generation) IS DISTINCT FROM ($6::text,$7::bigint))")
        .bind(channel as i64).bind(agent).bind(start).bind(parent.to_string()).bind(&scope.provider)
        .bind(scope.execution.as_ref().map(|x| &x.0)).bind(scope.execution.as_ref().map(|x| x.1))
        .bind(through).fetch_one(&scope.pool).await
}

pub(super) fn snapshot(answers: &[Choice], question: Option<&str>, start: DateTime<Utc>) -> Value {
    let row = question.map_or("root", |_| "answers");
    let mut nodes = vec![json!({"id":row,"component":"Row","children":
        (0..answers.len()).map(|i| format!("b{i}")).collect::<Vec<_>>()})];
    if let Some(question) = question {
        nodes.push(json!({"id":"root","component":"Column","children":["question",row]}));
        nodes.push(json!({"id":"question","component":"Text","text":heading(question)}));
    }
    let shown: Vec<_> = answers
        .iter()
        .map(|(_, s)| BOLD.replace_all(s, "$1").into_owned())
        .collect();
    let distinct = shown.iter().collect::<BTreeSet<_>>().len() == answers.len();
    for (i, (short, text)) in answers.iter().enumerate() {
        let text = if distinct { &shown[i] } else { text };
        let label = if text.encode_utf16().count() > 80 {
            short
        } else {
            text
        };
        nodes.push(
            json!({"id":format!("b{i}"),"component":"Button","child":format!("t{i}"),
            "action":{"event":{"name":"answer"}}}),
        );
        nodes.push(json!({"id":format!("t{i}"),"component":"Text","text":label}));
    }
    let answers: Vec<_> = answers.iter().map(|(_, text)| text).collect();
    json!({"version":"1.0","createSurface":{"catalogId":super::super::a2ui::CATALOG,
        "surfaceId":"answer","oneShot":true,"dataModel":{"start":start,"question":question,"answers":answers},"components":nodes}})
}

pub(in crate::services::chat) async fn display(
    scope: Option<&Scope>,
    channel: u64,
    turn: Option<(i64, i64)>,
    text: &str,
) -> Option<String> {
    use super::super::a2ui::{TEXT_LIMIT, blocks::answer_blocks};
    if !(text.contains('|') || text.contains('[')) || text.encode_utf16().count() > TEXT_LIMIT {
        return None;
    }
    let mut shown = Vec::new();
    if text.contains('|')
        && text.contains('-')
        && let Some(scope) = scope
        && let Some((start_ms, end_ms)) = turn
        && start_ms > 0
        && end_ms >= start_ms
    {
        let start = DateTime::<Utc>::from_timestamp_millis(start_ms)?;
        let end = DateTime::<Utc>::from_timestamp_millis(end_ms)?;
        let query = sqlx::query_as::<_, (Value, i64, String)>(
            "SELECT snapshot,COALESCE(parent_channel_id,channel_id),agent_id
             FROM discord_chat_cards WHERE channel_id=$1 AND provider=$2 AND created_at BETWEEN $3 AND $4
             AND card_token NOT LIKE 'a1157e12a1157e12%' AND displayed_revision=revision
             AND revision=0 AND card_message_id>0 AND discord_view<>'text'",
        )
        .bind(channel as i64)
        .bind(&scope.provider)
        .bind(start)
        .bind(end)
        .fetch_all(&scope.pool);
        for (snapshot, parent, agent) in timeout(Duration::from_millis(100), query)
            .await
            .ok()?
            .ok()?
        {
            if let Some((bound, provider)) = binding(ChannelId::new(parent as u64))
                && bound == agent
                && provider.as_str() == scope.provider
                && let Ok(surface) = Surface::publication(&snapshot)
            {
                shown.extend(surface.tables());
            }
        }
    }
    let display = answer_blocks(text, &shown);
    (display != text).then_some(display)
}

pub(in crate::services::chat) async fn attach(
    mut scope: Scope,
    http: &Arc<Http>,
    channel: u64,
    start_ms: i64,
    posted: Option<crate::services::tui_o::writer::PostedAnswer>,
) -> Result<(), Error> {
    let mut agent = None;
    let mut decision = ("error", "preflight", None);
    let result = async {
        let start = DateTime::from_timestamp_millis(start_ms).ok_or("invalid turn start")?;
        advance(&scope.pool, channel, start).await?;
        let Some(post) = &posted else {
            return Ok(());
        };
        if let Some(skip) = excluded(&post.text) {
            decision = skip;
            return Ok(());
        }
        if let Some(origin) = &post.origin
            && !origin.restore_execution(&mut scope, channel)
        {
            decision = ("rule_skip", "stale_origin", None);
            return Ok(());
        }
        let pool = &scope.pool;
        let message = post.id;
        let through = post
            .through_ms
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or(start)
            .max(start);
        let id = ChannelId::new(channel);
        let parent = match session_runtime::known_thread_parent(id) {
            Some(parent) => parent.into(),
            None if binding(id).is_some() => id,
            None => session_runtime::checked_thread_parent(&turn_io(http), id)
                .await
                .map_err(|_| "thread lookup failed")?
                .ok_or("unknown thread")?,
        };
        let (name, provider) = binding(parent).ok_or("unbound answer")?;
        let agent = agent.insert(name);
        if !judged(agent) && !asks(&mask(&post.text)) {
            decision = ("not_question", "no_question", None);
            return Ok(());
        }
        let available = || free(&scope, channel, parent.get(), agent, start, through);
        let token = answer_token(message);
        static OBSERVER: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);
        let mut pending = snapshot(&[], None, through);
        pending["createSurface"]["dataModel"]["observer"] = json!(*OBSERVER);
        if provider.as_str() != scope.provider
            || !available().await?
            || !cards::publish(
                pool,
                &token,
                (channel, (parent != id).then_some(parent.get()), message),
                (agent, provider.as_str()),
                pending,
            )
            .await?
        {
            decision = ("rule_skip", "unavailable", None);
            return Ok(());
        }
        decision = classify(agent, &post.text, answer_choice).await;
        if let Some((answers, question)) = &decision.2
            && available().await?
            && binding(parent) == Some((agent.clone(), provider))
        {
            let card = snapshot(answers, Some(question), through);
            Surface::publication(&card)?.card(&token, 1, Phase::Live)?;
            if cards::show_answer(
                pool,
                &token,
                card,
                &post.text,
                post.after_turn_id.as_deref(),
            )
            .await?
            {
                if let Some(card) = pending_card(pool, &token).await?
                    && card.displayed_revision < card.revision
                    && let Err(error) =
                        project(pool, http, &token, &card, &Default::default()).await
                {
                    tracing::warn!(%error, "card edit deferred");
                }
            }
        }
        Ok(())
    }
    .await;
    if posted.is_some() {
        let name = agent.or_else(|| {
            let id = ChannelId::new(channel);
            binding(session_runtime::known_thread_parent(id).map_or(id, Into::into)).map(|b| b.0)
        });
        record(&name.unwrap_or_default(), &scope.provider, &decision);
    }
    result
}

const PHASES: [&str; 3] = ["보내는 중", "전달 여부 미확인", "보냄"];
const REFUSED_PREFIX: &str = "보내지 못함:";

fn button_labels(snapshot: &Value) -> Vec<String> {
    let Some(nodes) = snapshot["createSurface"]["components"].as_array() else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter(|node| node["component"] == "Button")
        .filter_map(|node| {
            let child = node["child"].as_str()?;
            nodes
                .iter()
                .find(|entry| entry["id"] == child)
                .and_then(|entry| entry["text"].as_str())
                .map(|text| text.replace('\n', " "))
        })
        .collect()
}

fn footer_text(
    phase: Phase<'_>,
    live_buttons: bool,
    question: Option<&str>,
    chosen: Option<&str>,
) -> Option<String> {
    match phase {
        Phase::Live => question.map(|q| format!("-# {q}")),
        Phase::Pressed(word, _) => Some(match chosen.filter(|s| !s.is_empty()) {
            Some(label) => format!("-# {word}: {label}"),
            None => format!("-# {word}"),
        }),
        Phase::Refused(reason) => {
            let reason = reason.replace('\n', " ");
            let fail = if reason.starts_with(REFUSED_PREFIX) {
                format!("-# {reason}")
            } else {
                format!("-# {REFUSED_PREFIX} {reason}")
            };
            Some(match question.filter(|_| live_buttons) {
                Some(q) => format!("-# {q}\n{fail}"),
                None => fail,
            })
        }
        Phase::Disabled => None,
    }
}

fn strip_last_line<'a>(text: &'a str, matches: impl FnOnce(&str) -> bool) -> Option<&'a str> {
    let (prefix, last) = text.rsplit_once('\n').unwrap_or(("", text));
    matches(last).then_some(prefix)
}

fn strip_footer<'a>(content: &'a str, question: Option<&str>, labels: &[String]) -> &'a str {
    let pressed = |line: &str| {
        line.strip_prefix("-# ").is_some_and(|rest| {
            PHASES.iter().any(|&word| {
                rest == word
                    || rest
                        .strip_prefix(word)
                        .and_then(|s| s.strip_prefix(": "))
                        .is_some_and(|label| labels.iter().any(|known| known.as_str() == label))
            })
        })
    };
    if let Some(rest) = strip_last_line(content, pressed) {
        return rest;
    }
    let refused = |line: &str| {
        line.strip_prefix("-# ")
            .is_some_and(|rest| rest.starts_with(REFUSED_PREFIX))
    };
    let after = strip_last_line(content, refused).unwrap_or(content);
    question
        .and_then(|q| strip_last_line(after, |line| line.strip_prefix("-# ") == Some(q)))
        .unwrap_or(after)
}

fn is_footer_embed(
    embed: &poise::serenity_prelude::Embed,
    question: Option<&str>,
    labels: &[String],
) -> bool {
    embed.title.is_none()
        && embed.author.is_none()
        && embed.footer.is_none()
        && embed.fields.is_empty()
        && embed.image.is_none()
        && embed.thumbnail.is_none()
        && embed.url.is_none()
        && embed
            .description
            .as_deref()
            .is_some_and(|text| !text.is_empty() && strip_footer(text, question, labels).is_empty())
}

pub(super) fn edit(
    card: &Card,
    phase: Phase<'_>,
    message: &poise::serenity_prelude::Message,
    rows: Value,
) -> Value {
    use crate::domain::message_split::{
        DISCORD_MSG_LIMIT, byte_index_at_discord_message_units, discord_message_units,
    };
    let rows = rows.as_array().cloned().unwrap_or_default();
    let question = rows
        .first()
        .filter(|row| row["type"] == 10)
        .and_then(|row| row["content"].as_str());
    let live_buttons = !card.closed && card.delivery_state == "idle";
    let components: Vec<Value> = if live_buttons {
        rows.iter()
            .filter(|row| row["type"] == 1)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let labels = button_labels(&card.snapshot);
    let chosen = usize::try_from(card.pressed)
        .ok()
        .and_then(|i| labels.get(i))
        .map(String::as_str);
    let footer = footer_text(phase, live_buttons, question, chosen);
    let base = strip_footer(&message.content, question, &labels);
    let mut embeds: Vec<Value> = message
        .embeds
        .iter()
        .filter(|embed| !is_footer_embed(embed, question, &labels))
        .map(|embed| json!(embed))
        .collect();
    let had_embed = embeds.len() != message.embeds.len();
    let flags = message.flags.map_or(0, |f| f.bits());
    let no_previews = super::super::http::NO_LINK_PREVIEWS.bits();

    let mut next_content = base.to_owned();
    let mut embed_footer = false;
    if let Some(footer) = footer {
        let joined = if base.is_empty() {
            footer.clone()
        } else {
            format!("{base}\n{footer}")
        };
        if discord_message_units(&joined) <= DISCORD_MSG_LIMIT {
            next_content = joined;
        } else {
            let end = byte_index_at_discord_message_units(&footer, 4096);
            if embeds.len() < 10 {
                embeds.push(json!({"description": &footer[..end]}));
            }
            embed_footer = true;
        }
    }
    let mut body = json!({"components": components});
    if next_content != message.content {
        body["content"] = json!(next_content);
        body["allowed_mentions"] = json!({"parse": []});
    }
    if embed_footer || had_embed || (body.get("content").is_some() && !embeds.is_empty()) {
        body["embeds"] = json!(embeds);
    }
    if embed_footer {
        body["flags"] = json!(flags & !no_previews);
    } else if embeds.is_empty() && (had_embed || (body.get("content").is_some() && flags != 0)) {
        body["flags"] = json!(flags | no_previews);
    }
    body
}
