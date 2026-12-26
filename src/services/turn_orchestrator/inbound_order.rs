#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnAdmissionOrder {
    #[default]
    Immediate,
    BehindQueue,
}
