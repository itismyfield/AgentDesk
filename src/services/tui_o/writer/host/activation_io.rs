use crate::services::tui_o::writer::activation::ActivationFacts;

pub struct FencedFacts {
    pub hold: crate::db::o_channel_activation::IntakeFence,
    pub facts: ActivationFacts,
    pub queued_bodies: i64,
}
