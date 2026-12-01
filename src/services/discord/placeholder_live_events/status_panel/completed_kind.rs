#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletedKind {
    Foreground,
    Background,
}

impl CompletedKind {
    pub(super) fn from_background(background: bool) -> Self {
        if background {
            Self::Background
        } else {
            Self::Foreground
        }
    }
}
