use std::path::Path;

use crate::domain::message_split::{byte_index_at_discord_message_units, discord_message_units};
use crate::domain::provider::{ProviderKind, descriptor_by_canonical_id};
use crate::domain::tool_summary::CardText::{
    Permission as PermissionText, Question as QuestionText,
};
use crate::domain::tool_text::CardChanges;
use crate::services::agent_protocol::choice::{QUESTION_CHARS, QUESTION_UNITS};
use crate::services::chat::a2ui::TEXT_LIMIT;
use crate::services::chat::models::bounded_cache_file::read_regular_file_bounded;
use crate::services::chat::watch::activity::choice_window::{
    CHOICE_WINDOWS, ChoiceWindow, QuestionInput::Text, TRUST,
};
use crate::services::claude_tui::hook_server::{
    ChoiceRequest, KeptChoice, choice_request, keep_choice_request,
};
use crate::services::session_host::HostKey;
use crate::services::session_host::model::{BlockedKind, Osc7501State};
use crate::services::session_host::registry::CoreExecution;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const ATTACHMENT_FAILED: &str = "전체 명령을 첨부하지 못해 거절만 가능해요.";

pub(crate) const INCOMPLETE: &str = "카드가 보낸 내용과 일치하는지 확인할 수 없어 거절만 가능해요.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Answer {
    Trust,
    AllowOnce,
    Deny,
    Option(usize, String),
    Select(Vec<String>),
    Write,
}

impl Answer {
    pub(crate) fn key(&self) -> Option<HostKey> {
        match self {
            Self::Trust => Some(HostKey::Enter),
            Self::AllowOnce | Self::Select(_) | Self::Write => None,
            Self::Deny => Some(HostKey::Escape),
            Self::Option(number, _) => HostKey::digit(*number),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Prompt {
    #[serde(default)]
    pub(crate) first_screen: bool,
    #[serde(default)]
    pub(crate) missing_start: bool,
    #[serde(default)]
    pub(crate) nonblocking: bool,
    pub(crate) title: String,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) whole: Option<String>,
    pub(crate) note: Option<String>,
    pub(crate) file: Option<String>,
    pub(crate) waiting: Option<String>,
    pub(crate) request: Option<(u64, String)>,
    pub(crate) reported_at: Option<i64>,
    pub(crate) kept: Option<KeptChoice>,
    pub(crate) choices: Vec<Answer>,
    #[serde(default)]
    pub(crate) names: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) down: bool,
    #[serde(default)]
    pub(crate) next: Option<Box<Prompt>>,
}

impl Prompt {
    pub(crate) fn name<'a>(&'a self, value: &'a str) -> &'a str {
        self.names.get(value).map_or(value, String::as_str)
    }

    pub(crate) fn ask_question(
        &mut self,
        window: &ChoiceWindow,
        (title, options, multiple, written): (String, Vec<(String, String)>, bool, bool),
    ) -> bool {
        let mut labels = Vec::new();
        let mut terminal_only = false;
        let mut text = format!("{title}\n");
        for (at, (label, about)) in options.into_iter().enumerate() {
            let (name, detail) = if ProviderKind::stream_only_canonical_id(&window.owner.provider)
                && !about.trim().is_empty()
            {
                self.names
                    .insert(label.clone(), QuestionText.short(&about).0);
                (about.as_str(), "")
            } else {
                (label.as_str(), about.as_str())
            };
            let number = at + 1;
            text.push_str(&ChoiceRequest::option_line(number, name, detail));
            if multiple {
                labels.push(label);
            } else if !window.takes_button(&label, &about) {
                terminal_only = true;
            } else {
                self.choices.push(Answer::Option(number, label));
            }
        }
        if multiple {
            self.choices.push(Answer::Select(labels));
        }
        let write_only = written && self.choices.is_empty();
        if written {
            self.choices.push(Answer::Write);
        }
        let mut changes = CardChanges::default();
        let shown = QuestionText.render(&text, &mut changes);
        let record = window.record.as_ref();
        let terminal = record.is_some() || window.location.is_some();
        let incomplete = terminal && text.chars().count() > QUESTION_CHARS
            || discord_message_units(&shown) > QUESTION_UNITS;
        let instruction = if multiple && record.is_some() {
            "여기선 여러 선택지를 보낼 수 없어요. 터미널에서 답해 주세요."
        } else if incomplete {
            "질문을 그대로 표시할 수 없어요. 터미널에서만 답해 주세요."
        } else {
            if write_only {
                "계속하려면 버튼을 눌러 답을 적어 주세요."
            } else if multiple {
                "계속하려면 메뉴에서 해당하는 항목을 모두 골라 주세요."
            } else if self.choices.is_empty() {
                "터미널에서 직접 골라 주세요."
            } else if terminal_only {
                "계속하려면 아래 버튼에서 하나를 골라 주세요. 버튼이 없는 항목은 결제나 계정 확인이 필요할 수 있어 터미널에서만 골라 주세요."
            } else {
                "계속하려면 아래 버튼에서 하나를 골라 주세요."
            }
        };
        let complete = !(multiple && record.is_some() || incomplete);
        if !complete {
            self.choices.clear();
        }
        let end = format!("\n{}{instruction}", changes.summary());
        let cut = preview(&shown, QUESTION_UNITS);
        self.whole = (cut != shown).then(|| format!("{shown}{end}"));
        self.text = format!("{cut}{end}");
        complete
    }

    pub(crate) fn following(&self) -> Option<Self> {
        let mut next = *self.next.clone()?;
        (next.request, next.kept) = (self.request.clone(), self.kept.clone());
        Some(next)
    }

    pub(crate) fn delivery_failed(&mut self, message: &str) {
        self.file = None;
        self.choices.retain(|a| *a == Answer::Deny);
        self.note = Some(message.into());
    }

    pub(crate) fn previous_failure(&self, stored: &Self) -> Option<&'static str> {
        if self.text != stored.text || self.request.as_ref()?.1 != stored.request.as_ref()?.1 {
            return None;
        }
        match stored.note.as_deref()? {
            ATTACHMENT_FAILED => Some(ATTACHMENT_FAILED),
            INCOMPLETE => Some(INCOMPLETE),
            _ => None,
        }
    }

    pub(crate) fn show_permission(&mut self, intro: String, detail: String) {
        let result = released_answer(&format!("<@{}>", u64::MAX), "이번 한 번 허용");
        let reserved = format!(
            "### {}\n{intro}```\n\n```\n{result}<@{}>",
            self.title,
            u64::MAX
        );
        let room = TEXT_LIMIT
            .saturating_sub(discord_message_units(&reserved))
            .saturating_sub(discord_message_units(&refusal_line(9_999_999_999)));
        let display = if discord_message_units(&detail) > room {
            let preview = preview(&detail, room.saturating_sub(64).min(900));
            self.whole = Some(format!("{intro}```\n{detail}\n```"));
            self.file = Some(detail);
            preview
        } else {
            detail
        };
        self.text = format!("{intro}```\n{display}\n```");
    }
}

pub(crate) fn refusal_line(at: i64) -> String {
    let at = at.to_string();
    ["<t:", &at, ":T>까지 누르지 않으면 자동으로 거절해요."].concat()
}

pub(crate) fn preview(text: &str, limit: usize) -> String {
    let end = byte_index_at_discord_message_units(text, limit);
    if end == text.len() {
        text.to_owned()
    } else {
        format!("{}…", &text[..end])
    }
}

pub(crate) fn reason_text(reason: &str, private: bool, changes: &mut CardChanges) -> String {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("shell")
        && (lower.contains("pars") || lower.contains("interpret"))
        && (lower.contains("delet") || lower.contains("remov") || lower.contains("rm "))
    {
        "셸이 명령을 어떻게 읽을지 확실하지 않아 위험한 삭제가 있는지 확인할 수 없어요.".into()
    } else if private {
        "실행 컴퓨터의 창에서 이유를 확인해 주세요.".into()
    } else {
        preview(&collapsed(&PermissionText.render(reason, changes)), 400)
    }
}

pub(crate) fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn released_answer(who: &str, choice: &str) -> String {
    format!("{who}의 ‘{choice}’ 답을 보냈지만 결과를 확인하지 못했어요. 창이 닫혔어요.")
}

pub(crate) fn asked_in(window: &ChoiceWindow, asked: &ChoiceRequest) -> bool {
    let (Some(record), ChoiceRequest::Question { title, options, .. }) = (&window.record, asked)
    else {
        return false;
    };
    let labels: Vec<_> = options.iter().map(|(label, _)| label.as_str()).collect();
    let answer = format!("answer: {title} ({})", labels.join(" · "));
    record.kind == Some(BlockedKind::Question) && record.says(&collapsed(&answer))
}

pub(crate) fn permission_window(channel: u64, live: &ChoiceWindow) -> Option<(Uuid, i64)> {
    let (_, id, request) = &live.question.as_ref()?.request;
    let windows = CHOICE_WINDOWS.borrow();
    let window = windows.active.get(&channel)?.as_ref()?;
    let record = window.record.as_ref()?;
    let same = match request {
        ChoiceRequest::Survey(questions) => questions.iter().any(|q| asked_in(window, q)),
        ChoiceRequest::Approval { .. } if record.kind != Some(BlockedKind::Permission) => false,
        ChoiceRequest::Approval {
            detail, private, ..
        } => {
            if let Some(source) = &record.status_id {
                source == id
            } else {
                let (tool, command) = detail.split_once('\n')?;
                !private && record.says(&format!("approve {tool}: {command}"))
            }
        }
        _ => false,
    };
    (same
        && live.location.is_some()
        && window.nonce == live.nonce
        && window.owner == live.owner
        && window.location == live.location
        && !window.first_screen)
        .then_some((window.opened, record.window_stamp()?))
}

pub(crate) fn repository_scope(dir: &Path) -> Option<String> {
    let pointer = |path: &Path| {
        let text = String::from_utf8(read_regular_file_bounded(path, 4096)?).ok()?;
        Some(text.trim_end_matches(['\r', '\n']).to_owned())
    };
    let dir = dir.canonicalize().ok()?;
    let work = dir
        .ancestors()
        .find(|p| p.join(".git").symlink_metadata().is_ok())?;
    let marker = work.join(".git");
    let common = if marker.symlink_metadata().ok()?.is_dir() {
        marker
    } else {
        let link = pointer(&marker)?;
        let admin = work
            .join(link.strip_prefix("gitdir: ")?)
            .canonicalize()
            .ok()?;
        let resolve = |name| admin.join(pointer(&admin.join(name))?).canonicalize().ok();
        let common = resolve("commondir")?;
        if admin.parent()? != common.join("worktrees") || resolve("gitdir")? != marker {
            return None;
        }
        common
    };
    if common.file_name()? != ".git"
        || !common.join("objects").is_dir()
        || !common.join("HEAD").is_file()
    {
        return None;
    }
    let path = common.parent()?.to_str()?;
    (!path.chars().any(char::is_control)).then(|| path.to_owned())
}

pub(crate) fn permission_prompt(
    window: &ChoiceWindow,
    core: &CoreExecution,
    project: bool,
) -> Option<Prompt> {
    let record = window.record.as_ref()?;
    if !window.folder_trust()
        || record.says("multiple prompts")
        || !ProviderKind::supports_tui_hosting_canonical_id(&window.owner.provider)
    {
        return None;
    }
    let choice_prompt = descriptor_by_canonical_id(&window.owner.provider)
        .map(|entry| entry.choice_prompt)
        .unwrap_or_default();
    let mut prompt = describe(window, project)?;
    prompt.request = Some((record.window_stamp()? as u64, String::new()));
    let dir = core.working_dir()?;
    let path = dir.to_str()?;
    let node = &window.owner.owner_node;
    if !dir.is_absolute()
        || node.is_empty()
        || !PermissionText.short(node).1
        || path.chars().chain(node.chars()).any(char::is_control)
    {
        return None;
    }
    let mut changes = CardChanges::default();
    let path = PermissionText.render(path, &mut changes);
    let scope = if choice_prompt.folder_trust_covers_repository
        && let Some(repo) = repository_scope(&dir)
    {
        let repo = PermissionText.render(&repo, &mut changes);
        format!("신뢰 범위는 이 저장소 전체예요.\n```\n{repo}\n```\n")
    } else if choice_prompt.folder_trust_covers_repository {
        "저장소와 홈 폴더가 함께 포함될 수 있어요. ".into()
    } else {
        String::new()
    };
    prompt.text = format!(
        "{TRUST} 폴더 설정과 훅이 명령을 실행할 수 있어요.\n컴퓨터 {node}\n```\n{path}\n```\n{scope}{}터미널 목록에서 직접 확인할 수도 있어요.",
        changes.summary()
    );
    if !changes.unchanged_except_home() || discord_message_units(&prompt.text) > 3800 {
        return None;
    }
    prompt.down = choice_prompt.folder_trust_confirm_down;
    prompt.choices = vec![Answer::Trust, Answer::Deny];
    Some(prompt)
}

pub(crate) fn describe(window: &ChoiceWindow, project: bool) -> Option<Prompt> {
    use BlockedKind::*;
    if window.first_screen && window.record.is_none() {
        let text = "시작하지 못함 · Claude 시작 신호가 오지 않았어요. 실행 컴퓨터의 Claude 창에서 화면에 나온 로그인, 폴더 신뢰 또는 첫 안내 절차를 마쳐 주세요. 신호가 오면 작업을 이어 가요.";
        return project.then(|| Prompt {
            first_screen: true,
            missing_start: true,
            title: "Claude 시작 대기".into(),
            text: text.into(),
            waiting: Some(text.into()),
            ..Default::default()
        });
    }
    let record = window.record.as_ref();
    let message = record.map_or("", |r| r.message());
    let choice = window.question.as_ref().map(|q| &q.request);
    let kind = match choice {
        None if ProviderKind::stream_only_canonical_id(&window.owner.provider)
            && record.is_some_and(|r| r.kind == Some(Permission)) =>
        {
            return None;
        }
        Some((_, _, ChoiceRequest::Approval { .. })) => Some(Permission),
        Some(_) => Some(Question),
        None => record.and_then(|r| r.kind),
    };
    let choice_prompt = descriptor_by_canonical_id(&window.owner.provider)
        .map(|entry| entry.choice_prompt)
        .unwrap_or_default();
    let (kind_name, why, action) = match kind {
        _ if !choice_prompt.supports_hosted_session_choices
            && !project
            && choice.is_none()
            && kind != Some(Permission) =>
        {
            return None;
        }
        Some(Question) => (
            "질문",
            "선택지를 확인하지 못했어요.",
            "질문을 확인하고 답해 주세요.",
        ),
        Some(Permission) if window.folder_trust() => (
            "권한 요청",
            "폴더 설정과 훅이 명령을 실행할 수 있어요.",
            TRUST,
        ),
        Some(Permission) => (
            "권한 요청",
            "요청 이유와 선택지를 확인하지 못했어요.",
            "요청한 권한을 확인하고 직접 선택해 주세요. 작업은 `!stop`으로 멈출 수 있어요.",
        ),
        None if window.claude_dialog() => (
            "확인 요청",
            "화면에서 선택지를 확인할 수 없어요.",
            "직접 골라 주세요.",
        ),
        _ if !project && !window.first_screen => return None,
        Some(Auth) => ("로그인 요청", "계정 인증이 필요해요.", "로그인해 주세요."),
        None => (
            if window.first_screen {
                "초기 설정"
            } else {
                "확인 요청"
            },
            "어떤 확인이 필요한지 전달받지 못했어요.",
            "안내를 확인해 주세요.",
        ),
    };
    let provider = ProviderKind::canonical_short_name(&window.owner.provider).unwrap_or("agy");
    let mut prompt = Prompt {
        first_screen: window.first_screen,
        nonblocking: window.reads_screen()
            || record.is_some_and(|r| r.state != Osc7501State::Blocked),
        title: format!("{provider} {kind_name}"),
        reported_at: record
            .filter(|_| !window.answers_with(Text))
            .and_then(|r| r.window_stamp()),
        ..Default::default()
    };
    let request = choice.cloned().map(|(seq, id, ask)| (seq, id, ask, None));
    let hook = || {
        choice_request(&window.nonce, |asked| {
            choice_prompt.supports_hook_choice_requests && asked_in(window, asked)
        })
    };
    let Some((seq, id, asked, agent)) = request.or_else(hook).filter(|_| !window.first_screen)
    else {
        let mut changes = CardChanges::default();
        let terminal = if window.first_screen {
            format!("터미널 목록에서 이 대화의 {provider} 창을 열고")
        } else {
            "터미널에서".into()
        };
        let detail = if kind == Some(Auth)
            || window.folder_trust()
            || window.claude_dialog()
            || message.trim().is_empty()
        {
            String::new()
        } else {
            let status = match message
                .strip_prefix("approve ")
                .and_then(|m| m.split_once(": "))
            {
                Some(("Bash" | "execute", _)) | None => message,
                Some((tool, _)) => tool,
            };
            let display = if kind == Some(Question) {
                QuestionText
            } else {
                PermissionText
            };
            let shown = display.render(status, &mut changes);
            format!("\n```\n{}\n```", preview(&shown, 2400))
        };
        prompt.text = format!(
            "{kind_name} 단계에서 멈췄어요. {why}{detail}\n{}{terminal} {action}",
            changes.summary()
        );
        prompt.waiting = project.then(|| prompt.text.clone());
        return Some(prompt);
    };
    if let Some(agent) = agent {
        let agent = collapsed(&PermissionText.short(&agent).0);
        let who = format!("Claude의 하위 에이전트 {agent}");
        prompt.title = format!("{} · {kind_name}", who.trim_end());
    }
    prompt.request = Some((seq, id.clone()));
    match asked {
        ChoiceRequest::Permission(..) => return None,
        ChoiceRequest::Approval {
            detail,
            description,
            reason,
            directory,
            private,
            allow,
            ..
        } => {
            let mut changes = CardChanges::default();
            let detail = PermissionText.render(&detail, &mut changes);
            let mut intro = String::new();
            if let Some(what) = description.filter(|s| !s.trim().is_empty()) {
                let what = preview(&collapsed(&PermissionText.render(&what, &mut changes)), 300);
                intro.push_str(&format!("하려던 일 · {what}\n"));
            }
            if let Some(dir) = directory.filter(|s| !s.trim().is_empty()) {
                let dir = preview(&PermissionText.render(&dir, &mut changes), 300);
                intro.push_str(&format!("작업 폴더 · {dir}\n"));
            }
            if let Some(reason) = reason.as_deref().filter(|s| !s.trim().is_empty()) {
                let why = reason_text(reason, private, &mut changes);
                intro.push_str(&format!("묻는 이유 · {why}\n"));
            }
            intro.push_str(&changes.summary());
            if allow.is_some() {
                prompt.choices.push(Answer::AllowOnce);
                if private {
                    prompt.note = Some("세부 내용은 실행 컴퓨터의 창에서 볼 수 있어요.".into());
                }
            } else {
                prompt.note = Some(
                    "전체 명령이나 한 번만 허용할 선택지를 확인할 수 없어 거절만 가능해요.".into(),
                );
            }
            prompt.choices.push(Answer::Deny);
            prompt.show_permission(intro, detail);
        }
        ChoiceRequest::Question {
            title,
            options,
            multiple,
            written,
        } => {
            let question = (title, options, multiple, written);
            if prompt.ask_question(window, question) {
                prompt.kept = keep_choice_request(&window.nonce, &id);
            }
        }
        ChoiceRequest::Survey(questions) => {
            let total = questions.len();
            let mut next = None;
            for (at, question) in questions.into_iter().enumerate().rev() {
                let ChoiceRequest::Question {
                    title,
                    options,
                    multiple,
                    written,
                } = question
                else {
                    return None;
                };
                let mut asked = Prompt {
                    request: None,
                    next,
                    ..prompt.clone()
                };
                if total > 1 {
                    asked.title = format!("{} · {}/{total}", prompt.title, at + 1);
                }
                if !asked.ask_question(window, (title, options, multiple, written)) {
                    return None;
                }
                next = Some(Box::new(asked));
            }
            prompt.next = next;
            prompt.kept = keep_choice_request(&window.nonce, &id);
            prompt = prompt.following()?;
        }
    }
    Some(prompt)
}

pub(crate) fn tool_permission(window: &ChoiceWindow) -> bool {
    !window.first_screen
        && match &window.question {
            Some(asked) => matches!(asked.request.2, ChoiceRequest::Approval { .. }),
            None => {
                !window.folder_trust()
                    && !window.claude_dialog()
                    && window
                        .record
                        .as_ref()
                        .is_some_and(|record| record.kind == Some(BlockedKind::Permission))
            }
        }
}

pub(crate) fn tool_question(window: &ChoiceWindow, prompt: &Prompt) -> bool {
    let question = match &window.question {
        Some(asked) => {
            matches!(
                asked.request.2,
                ChoiceRequest::Question { .. } | ChoiceRequest::Survey(_)
            ) && !window.reads_screen()
        }
        None => prompt.request.is_some(),
    };
    question
        && !window.first_screen
        && window
            .record
            .as_ref()
            .is_none_or(|record| record.kind != Some(BlockedKind::Permission))
}
