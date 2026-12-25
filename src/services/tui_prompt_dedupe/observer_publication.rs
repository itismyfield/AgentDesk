use super::TuiRuntimeBinding;

static PUBLISHED: std::sync::OnceLock<fn(String, TuiRuntimeBinding)> = std::sync::OnceLock::new();

pub fn install(published: fn(String, TuiRuntimeBinding)) {
    let _ = PUBLISHED.set(published);
}

pub(super) fn binding_published(tmux: String, binding: TuiRuntimeBinding) {
    if let Some(published) = PUBLISHED.get() {
        published(tmux, binding);
    }
}
