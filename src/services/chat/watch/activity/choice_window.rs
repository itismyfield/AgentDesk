use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState,
};
use crate::services::session_host::model::HostKey;
use crate::services::session_host::registry;
use adk_runtime::services::agent_protocol::choice::ChoiceRequest;
use std::sync::OnceLock;
use tokio::sync::watch;

#[derive(Default)]
pub struct ChoiceWindows {
    pub active: HashMap<u64, Option<ChoiceWindow>>,
    reports: HashMap<u64, MenuReport>,
}

pub static CHOICE_WINDOWS: LazyLock<watch::Sender<ChoiceWindows>> = LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowQuestion {
    pub request: (u64, String, ChoiceRequest),
    pub input: QuestionInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionInput {
    Direct,
    Text,
    NumberAndEnter,
    Number,
    CursorAndEnter,
}

type ScreenQuestion = Result<Option<WindowQuestion>, HostError>;

struct MenuReport {
    owner: HostedOwner,
    nonce: String,
    status: Osc7501Record,
    question: Arc<OnceLock<ScreenQuestion>>,
}

fn dialog(provider: &str, status: &Osc7501Record) -> bool {
    provider == "claude"
        && status.state == Osc7501State::Blocked
        && status.kind.is_none()
        && status.says("dialog open")
}

pub(in crate::services::chat) fn screen_question(
    run: &HostedExecution,
    core: Option<&CoreExecution>,
    status: Option<&Osc7501Record>,
) -> ScreenQuestion {
    let (Some(core), Some(status), Ok(channel)) = (core, status, run.owner.channel_id.parse())
    else {
        return Ok(None);
    };
    let provider = run.owner.provider.as_str();
    let blocked = dialog(provider, status);
    let resting = matches!(status.state, Osc7501State::Idle | Osc7501State::Done)
        && status.kind.is_none()
        && !status.says("dialog open");
    if !(blocked || resting)
        || status.window_stamp().is_none()
        || run.state != HostedState::Bound
        || run.external().is_some()
        || !(matches!(provider, "claude" | "codex")
            || provider == ProviderKind::Antigravity.as_str())
        || permission_open(core.execution_nonce())
    {
        return Ok(None);
    }
    let read = || visible_menu(provider, core, status).map(|menu| menu.map(|(q, _)| q));
    if !blocked {
        return read();
    }
    let mut question = Arc::<OnceLock<ScreenQuestion>>::default();
    CHOICE_WINDOWS.send_if_modified(|windows| {
        if let Some(report) = windows.reports.get(&channel)
            && report.nonce == run.execution_nonce
            && report.owner == run.owner
            && report.status == *status
            && report.status.window_stamp() == status.window_stamp()
        {
            question = report.question.clone();
        } else {
            windows.reports.insert(
                channel,
                MenuReport {
                    owner: run.owner.clone(),
                    nonce: run.execution_nonce.clone(),
                    status: status.clone(),
                    question: question.clone(),
                },
            );
        }
        false
    });
    question
        .get_or_init(|| {
            let result = read();
            match result {
                Ok(None) => {
                    tracing::warn!("Claude dialog layout did not match, no choice card")
                }
                Err(_) => {
                    tracing::warn!("Claude dialog unavailable, no choice card");
                    return Ok(None);
                }
                _ => {}
            }
            result
        })
        .clone()
}

const CLAUDE_LIMIT: &str = "What do you want to do?";
const WAIT: &str = "Stop and wait for limit to reset";
const CONTINUE: &str = "Wait here, then continue";
const AUTO: &str = "Wait here, then continue automatically";

fn visible_menu(
    provider: &str,
    core: &CoreExecution,
    status: &Osc7501Record,
) -> Result<Option<(WindowQuestion, usize)>, HostError> {
    let Some(stamp) = status.window_stamp() else {
        return Ok(None);
    };
    let screen = core.host().visible_screen(core.session())?;
    let input = if provider == ProviderKind::Antigravity.as_str() {
        QuestionInput::CursorAndEnter
    } else {
        QuestionInput::Number
    };
    let menu = screen
        .as_deref()
        .and_then(|text| menu(provider, dialog(provider, status), text));
    Ok(menu.map(|(question, cursor)| {
        let request = (stamp as u64, String::new(), question);
        (WindowQuestion { request, input }, cursor)
    }))
}

fn menu(provider: &str, blocked: bool, screen: &str) -> Option<(ChoiceRequest, usize)> {
    use regex::Regex;
    static CLAUDE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Select model(?: *\n +Your pick [^\n]*)?)\s+",
            r"((?: *(?:❯ )?[1-9]\. +\S[^\n]*\n){2,9})",
            r"(?: *(?:[^\s0-9❯][^\n]*)?\n)*",
            r" *↑/↓ to navigate · s to use this session only · enter to save · esc to cancel\s*\z"
        ))
        .unwrap()
    });
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(What do you want to do\?) *\n\s*?",
            r"((?: *(?:❯ )?[1-9]\. +\S[^\n]*\n(?: {5,}\S[^\n]*\n)*){1,9})",
            r"\s*enter to confirm · esc to cancel\s*\z"
        ))
        .unwrap()
    });
    static FALLBACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(You've hit your usage limit for the current model\. *\n",
            r" +You can continue with the fallback model until the limit resets\.)\s*\n",
            r"( *(?:❯ )?1\. Continue with the fallback model *\n *(?:❯ )?2\. Wait until reset *\n)",
            r"\s*Enter to confirm · Esc to cancel\s*\z"
        ))
        .unwrap()
    });
    static PAUSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^ *(Session paused *\n\s*\S[^\n]*safeguards flagged this (?:message|session)\.[^\n]*\n",
            r"(?: *\n| +[^\s❯0-9][^\n]*\n){0,12}?)",
            r"( *(?:❯ )?1\. Switch to \S[^\n]*\n *(?:❯ )?2\. Edit prompt and retry[^\n]*\n)",
            r"\s*enter to confirm · esc to cancel\s*\z"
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
            r"((?: *(?:› )?[1-9]\. +\S[^\n]*\n(?: {5,}\S[^\n]*\n)*){2,9})",
            r"\s*(?:↓\s+)?enter select · esc back\s*\z"
        ))
        .unwrap()
    });
    static EFFORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            concat!(
                r"(?m)^ *(Select Reasoning Level for \S[^\n]*)\n\s*",
                r"((?:› )?1\. Low{detail} *(?:› )?2\. Medium{detail}",
                r" *(?:› )?3\. High{detail} *(?:› )?4\. Extra high{detail}",
                r" *(?:› )?5\. More reasoning…{detail})",
                r"\s*enter default · s session · esc back\s*\z"
            ),
            detail = r"(?: \(default\))?(?: \(current\))?  +\S[^\n]*\n"
        ))
        .unwrap()
    });
    static AGY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^(Switch Model) *\n *\n +Search: *\n +─+ *\n *\n",
            r"((?:[> ] [[:alnum:]][^\n]*\n){2,9}) *\n",
            r"(?:[^\n]*\S[^\n]*\n){2,3} *\n",
            r"(?i:Keyboard: ↑/↓ navigate  ←/→ (?:effort|planner  tab next field)",
            r"  enter select  esc go back) *(?:\s*\n {20,}\S[^\n]*)?\s*\z"
        ))
        .unwrap()
    });
    let numbered = provider != ProviderKind::Antigravity.as_str();
    let menu = match provider {
        "claude" if blocked => [&LIMIT, &FALLBACK, &PAUSED]
            .into_iter()
            .find_map(|pattern| pattern.captures(screen)),
        "claude" => CLAUDE.captures(screen),
        "codex" => CODEX.captures(screen).or_else(|| EFFORT.captures(screen)),
        _ if !numbered => AGY.captures(screen),
        _ => None,
    }?;
    let cursor = ['❯', '›', '>'];
    let rows = || menu[2].lines().enumerate();
    let mut marked = rows().filter(|(_, row)| row.trim_start().starts_with(cursor));
    let (Some((at, _)), None) = (marked.next(), marked.next()) else {
        return None;
    };
    let mut options: Vec<(String, String)> = Vec::new();
    let mut label_at = 0;
    for (_, line) in rows() {
        let row = line.trim().trim_start_matches(cursor).trim_start();
        if !numbered {
            let label: Vec<_> = row.split_whitespace().collect();
            options.push((label.join(" "), String::new()));
            continue;
        }
        let Some(text) = row.strip_prefix(&format!("{}. ", options.len() + 1)) else {
            let (label, about) = options.last_mut()?;
            let text = line.trim_start();
            if !line.starts_with("     ")
                || text.starts_with(cursor)
                || text
                    .split_once(". ")
                    .is_some_and(|(n, _)| n.parse::<usize>().is_ok())
            {
                return None;
            }
            let wraps_label = line.len() - text.len() <= label_at;
            let wrapped = if wraps_label { label } else { about };
            wrapped.push(' ');
            wrapped.push_str(text.trim_end());
            continue;
        };
        let text = text.trim_start();
        label_at = line.trim_end().chars().count() - text.chars().count();
        let (label, about) = text.split_once("  ").unwrap_or((text, ""));
        options.push((label.to_owned(), about.trim_start().to_owned()));
    }
    if blocked
        && menu[1].trim() == CLAUDE_LIMIT
        && !options.iter().any(|(label, detail)| {
            matches!(label.as_str(), WAIT | CONTINUE | AUTO) && detail.is_empty()
        })
    {
        return None;
    }
    let question = ChoiceRequest::Question {
        title: menu[1]
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        options,
        multiple: false,
        written: false,
    };
    Some((question, at))
}

fn agy_trust(screen: &str) -> Option<(&str, usize)> {
    static SCREEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?m)^Accessing workspace: *\n\s*(/[^\n]*?) *\n\s*",
            r"Do you trust the contents of this project\? *\n\s*",
            r"Antigravity CLI requires permission to read, edit, and execute files here\. *\n\s*?\n",
            r"([> ]) Yes, I trust this folder *\n([> ]) No, exit *\n\s*",
            r"↑/↓ navigate · enter confirm *(?:\s*\n {20,}\S[^\n]*)?\s*\z"
        ))
        .unwrap()
    });
    let seen = SCREEN.captures(screen)?;
    let cursor = match (&seen[2], &seen[3]) {
        (">", " ") => 0,
        (" ", ">") => 1,
        _ => return None,
    };
    Some((seen.get(1)?.as_str(), cursor))
}

fn cursor_keys(cursor: usize, target: usize) -> Vec<HostKey> {
    let step = if target < cursor {
        HostKey::Up
    } else {
        HostKey::Down
    };
    let mut keys = vec![step; target.abs_diff(cursor)];
    keys.push(HostKey::Enter);
    keys
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceWindow {
    pub first_screen: bool,
    pub opened: uuid::Uuid,
    pub nonce: String,
    pub owner: HostedOwner,
    pub location: Option<HostedLocation>,
    pub record: Option<Osc7501Record>,
    pub question: Option<WindowQuestion>,
}

impl ChoiceWindow {
    pub fn is_agy(&self) -> bool {
        self.owner.provider == ProviderKind::Antigravity.as_str()
    }

    pub fn folder_trust(&self) -> bool {
        self.record.as_ref().is_some_and(|r| {
            r.kind == Some(BlockedKind::Permission)
                && (r.status_id.as_deref() == Some("startup/trust")
                    || r.status_id.is_none()
                        && ((self.owner.provider == "claude" || self.is_agy())
                            && r.says("trust this folder")
                            || self.is_agy() && r.says("Trust this folder?")))
        })
    }

    pub fn agy_trust_keys(
        &self,
        core: &CoreExecution,
        trust: bool,
    ) -> Result<Option<Vec<HostKey>>, HostError> {
        let Some(dir) = core.working_dir().filter(|_| self.is_agy()) else {
            return Ok(None);
        };
        let screen = core.host().visible_screen(core.session())?;
        Ok(screen
            .as_deref()
            .and_then(agy_trust)
            .filter(|(folder, _)| dir.to_str() == Some(*folder))
            .map(|(_, cursor)| cursor_keys(cursor, usize::from(!trust))))
    }

    pub fn claude_dialog(&self) -> bool {
        self.record
            .as_ref()
            .is_some_and(|r| dialog(&self.owner.provider, r))
    }

    pub fn takes_button(&self, label: &str, detail: &str) -> bool {
        use regex::Regex;
        if !self.reads_screen() {
            return true;
        }
        if self.claude_dialog() {
            static MODEL: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"\A(?:Switch to|Edit prompt and retry with) (?:Opus|Sonnet|Haiku|Fable) [0-9]+\.[0-9]+\z").unwrap()
            });
            return detail.is_empty()
                && (matches!(
                    label,
                    WAIT | CONTINUE
                        | AUTO
                        | "Continue with the fallback model"
                        | "Wait until reset"
                        | "Continue automatically"
                        | "Don't continue automatically"
                        | "Do not continue automatically"
                        | "Edit prompt and retry"
                ) || MODEL.is_match(label));
        }
        static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)\b(?:account|billing|buy|credits?|log ?in|pay(?:ment)?|plans?|sign ?in|subscribe|upgrade|verify)\b").unwrap()
        });
        !ACCOUNT.is_match(label) && !ACCOUNT.is_match(detail)
    }

    pub fn answers_with(&self, input: QuestionInput) -> bool {
        self.question.as_ref().is_some_and(|q| q.input == input)
    }

    pub fn reads_screen(&self) -> bool {
        self.answers_with(QuestionInput::Number) || self.answers_with(QuestionInput::CursorAndEnter)
    }

    pub(in crate::services::chat) fn recheck_menu(
        &self,
        core: &CoreExecution,
    ) -> Result<Option<(WindowQuestion, usize)>, HostError> {
        let Some(record) = &self.record else {
            return Ok(None);
        };
        let seen = visible_menu(&self.owner.provider, core, record)?;
        Ok(seen.filter(|(question, _)| self.question.as_ref() == Some(question)))
    }

    pub fn menu_keys(
        &self,
        core: &CoreExecution,
        number: usize,
    ) -> Result<Option<Vec<HostKey>>, HostError> {
        Ok(self.recheck_menu(core)?.and_then(|(question, cursor)| {
            if question.input == QuestionInput::Number {
                return HostKey::digit(number).map(|key| vec![key]);
            }
            Some(cursor_keys(cursor, number.checked_sub(1)?))
        }))
    }

    pub fn current_question(&self, channel: u64) -> Option<bool> {
        let watch = lock(&WATCHES).get(&channel)?.clone();
        let watch = lock(&watch);
        let facts = watch.facts()?;
        let pending = question(facts, self.record.as_ref()?);
        Some(pending == self.question && facts.caught_up().ok()?)
    }

    pub fn belongs(&self, shared: &SharedData, provider: &ProviderKind) -> bool {
        self.owner.provider == provider.as_str()
            && self.owner.discord_token_hash == shared.token_hash
    }
}

const TRUST_WAIT: &str = "폴더 신뢰 확인에서 멈췄어요.";
pub const TRUST: &str = "이 폴더를 신뢰할지 직접 결정해 주세요.";

pub fn trust_window_text(record: &HostedExecution) -> Option<String> {
    use crate::domain::tool_summary::CardText::Permission;
    use crate::domain::tool_text::CardChanges;
    let owner = &record.owner;
    let channel = owner.channel_id.parse::<u64>().ok()?;
    {
        let windows = CHOICE_WINDOWS.borrow();
        let current = windows.active.get(&channel)?.as_ref()?;
        if current.nonce != record.execution_nonce
            || current.owner != *owner
            || current.location != record.location
            || !current.folder_trust()
        {
            return None;
        }
    }
    let folder = registry::working_dir(record)
        .and_then(|dir| {
            let path = dir.to_str()?;
            let mut changes = CardChanges::default();
            let shown = Permission.render(path, &mut changes);
            (dir.is_absolute()
                && !path.chars().any(char::is_control)
                && !path.contains('`')
                && changes.unchanged_except_home()
                && shown.len() <= 1024)
                .then(|| format!(" 폴더 `{shown}`."))
        })
        .unwrap_or_default();
    let open = crate::services::chat::session_canonical_identity::window_instructions(record);
    Some(format!(
        "{TRUST_WAIT}{folder} 폴더 설정과 훅이 명령을 실행할 수 있어요. {open} 창에 표시된 폴더를 본 뒤 직접 답해 주세요. {TRUST}"
    ))
}

pub(crate) fn is_trust_window_text(text: &str) -> bool {
    text.starts_with(TRUST_WAIT)
        && (text.ends_with(TRUST) || text.ends_with("이 폴더를 신뢰할지 확인해 주세요."))
}

fn question(facts: &InputFacts, status: &Osc7501Record) -> Option<WindowQuestion> {
    use Osc7501State::*;
    let (id, asynchronous, ask) = facts.question_pending.as_ref()?;
    let input = match (*asynchronous, status.state, status.kind) {
        (true, Working | Done | Idle, _) => QuestionInput::Text,
        (false, Blocked, Some(BlockedKind::Question)) => QuestionInput::NumberAndEnter,
        _ => return None,
    };
    Some(WindowQuestion {
        request: (0, id.clone(), ask.clone()?),
        input,
    })
}

pub(super) fn clear(channel: u64, nonce: &str) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let current = windows.active.get(&channel).and_then(Option::as_ref);
        current.is_none_or(|window| window.nonce == nonce)
            && windows.active.insert(channel, None) != Some(None)
    });
}

pub(in crate::services::chat) fn forget_execution(channel: u64, nonce: &str) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        if windows
            .reports
            .get(&channel)
            .is_some_and(|r| r.nonce == nonce)
        {
            windows.reports.remove(&channel);
        }
        matches!(windows.active.get(&channel), Some(Some(w)) if w.nonce == nonce)
            && windows.active.remove(&channel).is_some()
    });
}

pub(super) fn starting(channel: u64, run: &HostReading) {
    show(
        channel,
        &run.owner,
        &run.location,
        &run.nonce,
        true,
        None,
        None,
    );
}

pub(super) fn note(channel: u64, run: &HostReading, facts: Option<&InputFacts>) {
    if run.liveness == SessionLiveness::ProbeFailed {
        return;
    }
    let ready = || question(facts?, run.status.as_ref()?);
    let question = if facts.is_some_and(|facts| facts.question_pending.is_some()) {
        ready().filter(|_| run.owner.provider == "codex")
    } else {
        let Ok(menu) = &run.menu else { return };
        menu.clone()
    };
    observe(
        channel,
        &run.owner,
        &run.location,
        &run.nonce,
        run.first_screen,
        run.status.as_ref(),
        question,
    );
}

pub(in crate::services::chat) fn observe(
    channel: u64,
    owner: &HostedOwner,
    location: &Option<HostedLocation>,
    nonce: &str,
    first_screen: bool,
    status: Option<&Osc7501Record>,
    question: Option<WindowQuestion>,
) {
    let active = |r: &&Osc7501Record| r.state == Osc7501State::Blocked || question.is_some();
    let Some(record) = status.filter(active) else {
        clear(channel, nonce);
        return;
    };
    show(
        channel,
        owner,
        location,
        nonce,
        first_screen,
        Some(record),
        question,
    );
}

fn show(
    channel: u64,
    owner: &HostedOwner,
    location: &Option<HostedLocation>,
    nonce: &str,
    first_screen: bool,
    record: Option<&Osc7501Record>,
    question: Option<WindowQuestion>,
) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        if let Some(Some(last)) = windows.active.get_mut(&channel)
            && last.first_screen == first_screen
            && last.nonce == nonce
            && last.owner == *owner
            && last.location == *location
            && last.question == question
            && (question.is_some()
                || (last.record.as_ref() == record
                    && last.record.as_ref().and_then(|r| r.window_stamp())
                        == record.and_then(|r| r.window_stamp())))
        {
            let changed = last.record.as_ref() != record;
            last.record = record.cloned();
            return changed;
        }
        let window = ChoiceWindow {
            first_screen,
            opened: uuid::Uuid::new_v4(),
            nonce: nonce.to_owned(),
            owner: owner.clone(),
            location: location.clone(),
            record: record.cloned(),
            question,
        };
        windows.active.insert(channel, Some(window));
        true
    });
}

pub(in crate::services::chat::watch) fn forget(channel: u64, bot: &str, provider: &str) {
    CHOICE_WINDOWS.send_if_modified(|windows| {
        let ours =
            |owner: &HostedOwner| owner.discord_token_hash == bot && owner.provider == provider;
        if windows
            .reports
            .get(&channel)
            .is_some_and(|r| ours(&r.owner))
        {
            windows.reports.remove(&channel);
        }
        let known = windows.active.get(&channel).and_then(Option::as_ref);
        known.is_none_or(|window| ours(&window.owner)) && windows.active.remove(&channel).is_some()
    });
}

pub async fn admitted_execution(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    window: Option<&ChoiceWindow>,
) -> Option<HostedExecution> {
    if *provider != ProviderKind::Antigravity {
        let (run, _) = unbound::hosted_bound::read_view(shared, provider, channel).await?;
        let wanted = if window.is_some_and(|w| w.first_screen && w.folder_trust()) {
            HostedState::Pending
        } else {
            HostedState::Bound
        };
        return (run.record.state == wanted).then_some(*run.record);
    }
    channel_execution(
        shared.pg_pool.as_ref()?,
        &shared.token_hash,
        provider,
        channel,
    )
    .await
}

pub async fn channel_execution(
    pool: &sqlx::PgPool,
    bot: &str,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<HostedExecution> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
    use crate::services::chat::session_canonical_identity::lookup_hosted;
    let HostedLookup::Found(found) =
        lookup_hosted(pool, bot, provider.as_str(), &channel.to_string()).await
    else {
        return None;
    };
    let HostedRecord::Known(record) = found.record else {
        return None;
    };
    (record.state == HostedState::Bound
        && record.owner.owner_node == crate::config::session_hosts::local_node()?)
    .then_some(*record)
}
