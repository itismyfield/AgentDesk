#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NoticeOwner {
    Other,
    Unowned,
    Busy,
    Pending,
    Injected,
}

pub(in crate::services::tui_o::writer) type Lookup<O> = std::sync::Arc<
    dyn Fn(&O, &str, &str, Option<&str>) -> Result<NoticeOwner, String> + Send + Sync,
>;
