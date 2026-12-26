/// Whether a turn claim may take an idle slot ahead of queued work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnAdmissionOrder {
    /// Recovery, reaper and healing claims, plus the headless entry point that
    /// still carries API/routine/voice intake with them (#5983). Never held.
    #[default]
    Immediate,
    /// Discord text intake: refused while older inbound work is still queued.
    BehindQueue,
}
