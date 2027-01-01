use super::super::local_api::answer_choice;
use super::*;
use crate::services::chat::models::auto::work;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
pub(in crate::services::chat) use cards::advance_answer as advance;
use chrono::{DateTime, Utc};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};
use tokio::time::{Duration, timeout};

static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\s*>>> .*|^\s*>[^\n]*|```.*?(?:```|\z)|~~~.*?(?:~~~|\z)|`[^`\n]*`").unwrap()
});
static ASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[?？]|까요|나요|습니까|어느 쪽|(?:골라|선택해|정해)\s*주세요|번호로 알려)")
        .unwrap()
});
static REQUEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"시면|해\s*주세요").unwrap());
static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)[.)]\s+(.+)$").unwrap());

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[①-⑳]|\d+번").unwrap());
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[①-⑳]|\d+").unwrap());
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    let join = r"\s*(?:[,·/]|와|과|하고|이나|나|및|또는|혹은)\s*";
    let mark = r"[①-⑳](?:(?:\s+[^\s①-⑳,]+?){1,2})?";
    let among = r"\s*(?:둘\s*)?(?:중(?:에|\s|,)|가운데)";
    let pick = r"(?:,?\s*(?:어느|어떤)|(?:을|를)?\s*(?:하나(?:를|만)?\s*)?(?:골라|선택))";
    let plain = format!(r"(?:[①-⑳](?:{join}[①-⑳])+|(?:\d+번?{join})+\d+번)(?:{among}|{pick})");
    Regex::new(&format!("{mark}(?:{join}{mark})+{among}|{plain}")).unwrap()
});
static BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^\s*](?:[^*]*[^\s*])?)\*\*").unwrap());

pub(super) type Choice = (String, String);
pub(super) type Decision = (
    &'static str,
    &'static str,
    Option<(Vec<Choice>, Option<String>)>,
);

pub(super) fn excluded(text: &str) -> Option<Decision> {
    if text.contains("결정 포럼")
        || text.contains("discord.com/channels/")
        || text.ends_with("답이 길이 한도에서 잘렸어요.)")
    {
        return Some(("rule_skip", "not_candidate", None));
    }
    let plain = MARKUP.replace_all(text, "");
    (!asks(&plain)).then_some(("not_question", "no_question", None))
}

pub(super) fn question(plain: &str) -> Option<&str> {
    plain
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !ITEM.is_match(s))
        .take(2)
        .find(|s| ASK.is_match(s))
}

fn asks(text: &str) -> bool {
    ASK.is_match(text) || REQUEST.is_match(text)
}

fn requests(agent: &str, lines: &[&str]) -> Vec<usize> {
    let shown = |s: &str| s.contains(|c: char| c != '\0' && !c.is_whitespace());
    let lines = lines.iter().enumerate().rev();
    let lines = lines.filter(|(_, s)| shown(s) && !ITEM.is_match(s));
    if work(agent) {
        lines.filter(|(_, s)| asks(s)).map(|(at, _)| at).collect()
    } else {
        let mut closing = lines.take(2);
        let found = closing.find(|(_, s)| ASK.is_match(s));
        found.map(|(at, _)| at).into_iter().collect()
    }
}

pub(super) fn quoted<'a>(
    token: &str,
    surface: &'a Surface,
    text: Option<&'a str>,
) -> Option<&'a str> {
    let automatic = token.starts_with("a1157e12a1157e12");
    let kept = surface.model()["question"].as_str();
    kept.filter(|_| automatic)
        .or_else(|| text.and_then(question))
}

fn marks(text: &str) -> Vec<(usize, Choice)> {
    let marks: BTreeSet<char> = text
        .matches(|c: char| ('①'..='⑳').contains(&c))
        .flat_map(str::chars)
        .collect();
    let choice = |c: char| (c as usize - '①' as usize + 1, (c.into(), c.into()));
    marks.into_iter().map(choice).collect()
}

fn item(line: &str) -> Option<(usize, Choice)> {
    if let Some(item) = ITEM.captures(line) {
        let (number, text) = (&item[1], item[2].trim());
        return Some((number.parse().ok()?, (number.into(), text.into())));
    }
    let mut marks = marks(line);
    let first = marks.pop().filter(|(_, mark)| line.starts_with(&mark.0))?;
    (marks.is_empty() && !asks(line)).then_some(first)
}

fn named(sentence: &str) -> Option<BTreeSet<&str>> {
    let phrase = NAMED.find(sentence)?;
    let digit = |s: &str| s.starts_with(|c: char| c.is_ascii_digit());
    let tokens = TOKEN.find_iter(phrase.as_str()).map(|m| m.as_str());
    let named: BTreeSet<_> = tokens
        .filter(|s| digit(s) == digit(phrase.as_str()))
        .collect();
    let rest = [&sentence[..phrase.start()], &sentence[phrase.end()..]];
    let mut rest = rest.into_iter().flat_map(|s| NUMBER.find_iter(s));
    let again = rest.any(|m| named.contains(m.as_str().trim_end_matches('번')));
    (!again).then_some(named)
}

fn linked(lines: &[&str], at: usize) -> Option<Vec<Choice>> {
    let sentences = || lines[at].split_inclusive(['.', '?', '!', '？']);
    let scope = |s: &&str| NAMED.is_match(s) || (asks(s) && NUMBER.is_match(s));
    let named = match sentences().rev().find(scope) {
        Some(sentence) => match named(sentence) {
            Some(named) => named,
            None => return Some(Vec::new()),
        },
        None => BTreeSet::new(),
    };
    let direct = marks(&named.iter().copied().collect::<String>());
    if !direct.is_empty() {
        return Some(direct.into_iter().map(|(_, mark)| mark).collect());
    }
    let items = lines.iter().enumerate();
    let items: Vec<_> = items.filter_map(|(at, s)| Some((at, item(s)?))).collect();
    let groups = items.chunk_by(|_, (_, next)| next.0 != 1).map(|group| {
        let (first, last) = (group[0].0, group[group.len() - 1].0);
        let between = lines.get(last + 1..at).or(lines.get(at + 1..first));
        let between = between.unwrap_or_default();
        let filled = lines[first..=last].iter().filter(|s| !s.is_empty());
        let whole = filled.count() == group.len();
        let group = group.iter().filter(|_| whole).map(|(_, item)| item.clone());
        let near = between.iter().all(|s| s.is_empty());
        (near.then_some(between.len().min(1)), group.collect())
    });
    let inline = sentences()
        .map(marks)
        .filter(|m| m.len() > 1 && m[m.len() - 1].0 == m.len());
    let mut found: Vec<(_, Vec<_>)> = groups.chain(inline.map(|m| (Some(0), m))).collect();
    let nearest = found.iter().filter_map(|(gap, _)| *gap).min();
    if nearest.is_none() && named.is_empty() && !lines[at].contains("번호") {
        return None;
    }
    found.retain(|(gap, _)| *gap == nearest);
    let (_, bundle) = found.pop().filter(|_| found.is_empty()).unwrap_or_default();
    let texts: BTreeSet<_> = bundle.iter().map(|(_, item)| item.1.as_str()).collect();
    let cut = |s: &&str| s.contains('\0') || s.ends_with('…') || s.ends_with("...");
    let ordered = bundle.iter().map(|(n, _)| *n).eq(1..=bundle.len());
    let known = named
        .iter()
        .all(|n| bundle.iter().any(|(_, item)| item.0 == *n));
    if !ordered || !known || texts.len() != bundle.len() || texts.iter().any(cut) {
        return Some(Vec::new());
    }
    let items = bundle.into_iter().map(|(_, item)| item);
    Some(
        items
            .filter(|x| named.is_empty() || named.contains(x.0.as_str()))
            .collect(),
    )
}

pub(super) fn record(agent: &str, provider: &str, (result, reason, _): &Decision) {
    let ai = match provider {
        "claude" | "codex" | "antigravity" => provider,
        _ => "other",
    };
    let (kind, route) = match agent {
        _ if work(agent) => ("work", "classifier"),
        "claude" | "codex" | "antigravity" => ("test", "rules"),
        _ if agent.ends_with("-e2e") => ("test", "rules"),
        _ => ("other", "rules"),
    };
    tracing::info!(ai = %ai, channel_kind = %kind, route = %route, result = %result, reason = %reason, "answer_button_decision");
}

pub(super) async fn classify(
    agent: &str,
    text: &str,
    decide: impl AsyncFnOnce(&Value) -> Result<Value, String>,
) -> Decision {
    let masked = MARKUP.replace_all(text, |found: &regex::Captures| {
        let chars = found[0].chars();
        chars
            .map(|c| if c == '\n' { c } else { '\0' })
            .collect::<String>()
    });
    let lines: Vec<&str> = masked.lines().map(str::trim).collect();
    let asked = requests(agent, &lines);
    let attach = |reason, items: Vec<Choice>, at: Option<usize>| {
        let question = at.and_then(|at| text.lines().nth(at));
        let question = question.map(|s| s.trim().to_owned());
        ("attached", reason, Some((items, question)))
    };
    let yes_no = || {
        let items = ["네", "아니요"].map(|s| (s.to_owned(), s.to_owned()));
        attach("yes_no", items.into(), asked.first().copied())
    };
    let list = || {
        let mut linked = asked
            .iter()
            .filter_map(|&at| Some((linked(&lines, at)?, at)));
        let found = linked
            .next()
            .filter(|(items, _)| (2..=5).contains(&items.len()));
        match found {
            Some((items, at)) => attach("numbered", items, Some(at)),
            None => ("rule_skip", "missing_numbered", None),
        }
    };
    if !work(agent) {
        static DANGER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new("삭제|지우|지울|지워|없애|제거|비우|버리|결제|주문|구매|송금|보내|보낼|보냅|발송|외부|공개|게시|업로드|올리|올릴").unwrap()
        });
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
        let multiple = text.matches(['?', '？']).count() > 1;
        return match asked {
            _ if DANGER.is_match(text) => ("rule_skip", "danger", None),
            _ if multiple => ("rule_skip", "many_questions", None),
            q if PICK.is_match(q) || OPEN.is_match(q) => list(),
            _ if SINGLE.is_match(plain.trim()) => yes_no(),
            _ if closing => ("rule_skip", "not_single", None),
            _ => ("not_question", "not_closing", None),
        };
    }
    let body = json!({"format":"choice","state":text,
    "question":"이 답을 받은 사용자가 지금 어떻게 답하면 되는가?","options":[
        ["예아니오","글 어디에서든 그대로 진행할지 말지, 예나 아니오로 답할 수 있는 것을 하나만 묻거나 승인을 청하고 지금 사용자의 답을 기다린다. 뒤에 다른 보고가 이어져도 여기다. 번호 목록이 있어도 그것이 고를 후보가 아니라 이유, 할 일, 기준이면 여기다"],
        ["목록","답 안에 적힌 둘 이상의 후보 가운데 하나를 고르라고 묻는다"],
        ["직접","사용자가 글로 써야 답할 수 있거나, 서로 다른 것을 여러 개 묻는다"],
        ["없음","지금 답을 구하는 물음이 없다. 스스로 묻고 답한 글, 다른 곳에서 기다리는 답을 알리는 글도 여기다"],
        ["되돌리기 어려운 승인","지우기, 결제와 주문, 밖으로 보내기(메일 발송 포함), 외부 공개 중 하나를 허락할지 묻는다. 본문에 적고 이대로 할까요로 끝나도 다른 선택지보다 우선한다. 배포, 진행, 전달만 묻는 것은 제외한다"]
    ]});
    let result = match timeout(Duration::from_millis(1500), decide(&body)).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => return ("error", "api", None),
        Err(_) => return ("timeout", "deadline", None),
    };
    let Some(answer) = result["answer"].as_str() else {
        return ("error", "invalid_reply", None);
    };
    match (answer, result["probabilities"][answer].as_f64()) {
        (_, Some(p)) if p < 0.6 => ("low_probability", "below_threshold", None),
        ("예아니오", Some(_)) => yes_no(),
        ("목록", Some(_)) => list(),
        ("직접", Some(_)) => ("rule_skip", "free_text", None),
        ("없음", Some(_)) => ("not_question", "no_question", None),
        ("되돌리기 어려운 승인", Some(_)) => ("irreversible", "approval", None),
        _ => ("error", "invalid_reply", None),
    }
}

pub(super) fn token(id: u64) -> String {
    format!("a1157e12a1157e12{id:016x}")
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

pub(super) fn snapshot(answers: &[Choice], start: DateTime<Utc>) -> Value {
    let mut nodes = vec![json!({"id":"root","component":"Row","children":
        (0..answers.len()).map(|i| format!("b{i}")).collect::<Vec<_>>()})];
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
        "surfaceId":"answer","oneShot":true,"dataModel":{"start":start,"answers":answers},"components":nodes}})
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
        let available = || free(&scope, channel, parent.get(), agent, start, through);
        let token = token(message);
        static OBSERVER: LazyLock<uuid::Uuid> = LazyLock::new(uuid::Uuid::new_v4);
        let mut pending = snapshot(&[], through);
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
            let mut card = snapshot(answers, through);
            card["createSurface"]["dataModel"]["question"] = json!(question);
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
                resume(pool, Some(http), &token, &Default::default(), |_| false).await?;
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
