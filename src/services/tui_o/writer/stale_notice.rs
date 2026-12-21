use super::deliver::ChannelWriter;
use super::pieces::PieceWork;
use super::{AlarmSink, DeliveryLease, DiscordPort};
use crate::services::tui_o::shadow::ShadowProvider;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(super) async fn deliver_stale_notice(&mut self, provider: ShadowProvider) -> bool {
        let channel = self.channel();
        if self
            .store()
            .ledger()
            .stale_notice(channel, provider)
            .is_none()
        {
            return true;
        }
        if self.is_stopped() || self.stopping() || self.settle_open().await.is_err() {
            return false;
        }
        let Some((key, count)) = self.store().ledger().stale_notice(channel, provider) else {
            return true;
        };
        let piece = PieceWork {
            tool_card_members: Vec::new(),
            unit_key: key,
            index: 0,
            payload: format!("응답 복구 중 이미 끝난 턴의 진행 표시 {count}건을 생략했습니다."),
            output_origin: None,
            notice_origin: None,
            reply: None,
        };
        self.send_piece(&piece, None, None, None, None).await;
        self.store()
            .ledger()
            .stale_notice(channel, provider)
            .is_none()
    }
}
