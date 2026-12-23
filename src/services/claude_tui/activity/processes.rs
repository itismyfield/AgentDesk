#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Descendants {
    Present,
    NoneObserved,
    Unknown,
}
