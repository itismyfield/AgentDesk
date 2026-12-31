use super::*;
use crate::services::provider::runtime::ProviderRuntimeExt;
pub(super) fn configured_writer_deriver<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
    writer: &mut ChannelWriter<P, L, A>,
    provider: ShadowProvider,
) -> UnitDeriver {
    let profile = writer.codex_profile_for_sessions();
    let check = writer.codex_subscription_check();
    configured_deriver(writer.channel(), provider, writer.store().ledger())
        .with_codex_quota_profile(profile, check)
}

pub(in crate::services::tui_o::writer) fn configured_deriver(
    channel: u64,
    provider: ShadowProvider,
    ledger: &crate::services::tui_o::store::ledger::LedgerState,
) -> UnitDeriver {
    use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
    let inputs = super::super::pieces::ToolCardInputs {
        known: ledger.non_card_tool_keys(),
        recorded_cards: std::collections::BTreeSet::new(),
        switch: ToolCardSwitch::Tool.level_for_channel(channel),
    };
    let summary = super::super::pieces::SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.summary_text_and_piece_hashes().collect(),
        context_window: (provider == ShadowProvider::Claude)
            .then(|| crate::domain::provider::ProviderKind::Claude.resolve_context_window(None))
            .flatten(),
    };
    UnitDeriver::new(channel, provider)
        .with_input_notices(super::super::input_notices::Projection::for_provider(
            channel, provider,
        ))
        .with_tool_cards(inputs)
        .with_thinking_switch(ToolCardSwitch::Thinking.for_channel(channel))
        .restore_tool_cards(ledger)
        .with_turn_summary(summary)
        .with_tool_images(ledger.committed_tool_results(channel, provider))
}
