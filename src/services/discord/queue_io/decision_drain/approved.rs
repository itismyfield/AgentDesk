use std::future::Future;

use crate::db::decisions::DecisionProvenance;
use crate::services::tui_input::human_frame;

tokio::task_local! {
    static APPROVED: Option<DecisionProvenance>;
}

pub fn carrying<F: Future>(
    event: Option<DecisionProvenance>,
    start: F,
) -> impl Future<Output = F::Output> {
    APPROVED.scope(event, Box::pin(start))
}

fn approving<T>(text: &str, read: impl FnOnce(&DecisionProvenance) -> Option<T>) -> Option<T> {
    let read = |event: &DecisionProvenance| read(event).filter(|_| event.approves(text));
    APPROVED
        .try_with(|event| event.as_ref().and_then(read))
        .ok()
        .flatten()
}

pub fn is_approved(text: &str) -> bool {
    approving(text, |_| Some(())).is_some()
}

pub fn approved_origin(text: &str) -> Option<String> {
    approving(text, |event| Some(event.origin().to_string()))
}

pub fn turn_input(text: &str) -> String {
    if is_approved(text) {
        text.to_owned()
    } else {
        crate::ui::ai_screen::sanitize_user_input(text)
    }
}

pub fn preserved_frame(author_name: &str, input: &str) -> Option<String> {
    approving(input, |event| {
        if event.external_work() {
            return Some(input.to_owned());
        }
        human_frame::preserved_decision_body(event, author_name, input)
    })
}
