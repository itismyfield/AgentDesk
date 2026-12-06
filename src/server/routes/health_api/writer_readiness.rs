use serde_json::{Value, json};

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::cutover::{
    self,
    intake_route::{self, IntakeRoute},
};
use crate::services::tui_o::writer::progress;

pub(super) fn attach(body: &mut Value, detailed: bool) {
    if !detailed {
        return;
    }
    body["tui_o_writer_readiness"] = cutover::boot_ownership()
        .into_iter()
        .filter_map(|(channel, kind, candidate)| {
            let provider = match kind? {
                RuntimeHandoffKind::ClaudeTui => "claude",
                RuntimeHandoffKind::CodexTui => "codex",
                _ => return None,
            };
            let route = intake_route::route(provider, channel);
            let accepts = route == IntakeRoute::Gateway;
            let reason = match route {
                IntakeRoute::Gateway => None,
                IntakeRoute::Hold(reason) => Some(reason),
                IntakeRoute::Unselected => Some("channel is not owned by O".into()),
            };
            let pending = progress::read(channel).unwrap_or_default().notice_pending;
            let oldest_age_secs = pending.oldest_since.map(|since| since.elapsed().as_secs());
            let mut row = json!({
                "provider": provider,
                "channel_id": channel.to_string(),
                "accepts": accepts,
                "hold_reason": reason,
                "notice_pending_count": pending.count,
                "notice_pending_oldest_age_secs": oldest_age_secs,
            });
            if provider == "claude"
                && let Some(reason) =
                    candidate.and_then(|candidate| candidate.late_adoption_reason())
            {
                row["adoption_reason"] = reason.into();
            }
            Some(row)
        })
        .collect::<Vec<_>>()
        .into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::cutover::test_override;

    #[test]
    fn writer_readiness_projects_the_admission_result_per_boot_channel() {
        let channels = [
            (805601, RuntimeHandoffKind::ClaudeTui),
            (805602, RuntimeHandoffKind::CodexTui),
        ];
        let boot = test_override::force_channels(&channels);
        let mut body = json!({});
        // Both the ready and unready answers must come through the existing admission guard.
        let probe = intake_route::test_probe::answer_with(|channel| channel == 805601);
        attach(&mut body, true);
        drop((probe, boot));
        let rows = body["tui_o_writer_readiness"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            json!({"provider":"claude", "channel_id":"805601", "accepts":true, "hold_reason":null,
                "notice_pending_count":0, "notice_pending_oldest_age_secs":null})
        );
        assert_eq!(rows[1]["provider"], "codex");
        assert_eq!(rows[1]["channel_id"], "805602");
        assert_eq!(rows[1]["accepts"], false);
        assert!(
            rows[1]["hold_reason"]
                .as_str()
                .unwrap()
                .contains("writer ready")
        );
    }

    #[test]
    fn writer_readiness_omits_unconfigured_channels_and_public_projection() {
        let boot = test_override::force_channels(&[]);
        let mut body = json!({});
        attach(&mut body, true);
        assert_eq!(body["tui_o_writer_readiness"], json!([]));
        let mut public = json!({});
        attach(&mut public, false);
        assert!(public.get("tui_o_writer_readiness").is_none());
        drop(boot);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn writer_readiness_reports_current_late_adoption_reason() {
        use crate::services::discord::krx_tui_o_test_host::host_start_support::TestIo;
        use crate::services::tui_o::shadow::ShadowProvider;
        use crate::services::tui_o::writer::{host::HostIo, late_adopt, test_support::Harness};

        let channels = [(865701, RuntimeHandoffKind::ClaudeTui)];
        let _boot = test_override::force_candidates(&channels);
        let _probe = intake_route::test_probe::answer_with(|_| false);
        let (channel, _, candidate) = cutover::boot_ownership().pop().unwrap();
        let candidate = candidate.unwrap();
        assert!(candidate.defer_for_test(channel));

        let harness = Harness::new();
        let io = TestIo::for_late_adoption(&harness);
        let provider = ShadowProvider::Claude;
        let log = io.bindings(channel, provider);
        harness.gate.acquired();
        {
            let mut attempt = std::pin::pin!(late_adopt::activate(
                &*io,
                channel,
                provider,
                &harness.store,
                &*log,
                &candidate,
                &harness.gate,
            ));
            assert!(futures::poll!(&mut attempt).is_pending());
        }

        let mut detail = json!({});
        attach(&mut detail, true);
        assert_eq!(
            detail["tui_o_writer_readiness"][0]["adoption_reason"],
            "no unique transcript bound since the floor"
        );
        let mut public = json!({});
        attach(&mut public, false);
        assert!(public.get("tui_o_writer_readiness").is_none());

        {
            let _replacement = test_override::force_candidates(&channels);
            attach(&mut detail, true);
            assert!(
                detail["tui_o_writer_readiness"][0]
                    .get("adoption_reason")
                    .is_none()
            );
        }
        assert!(candidate.confirm_store_for_test());
        attach(&mut detail, true);
        assert!(
            detail["tui_o_writer_readiness"][0]
                .get("adoption_reason")
                .is_none()
        );
    }
}
