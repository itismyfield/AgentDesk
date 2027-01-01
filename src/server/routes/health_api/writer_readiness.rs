use serde_json::{Value, json};

use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::surface_policy::mode_evidence;
use crate::services::session_host::thread_host::reattach_route_for;
use crate::services::tui_o::cutover::{
    self,
    intake_route::{self, IntakeRoute},
};
use crate::services::tui_o::writer::progress;

fn row(provider: &str, channel: u64, hold_reason: Option<&str>) -> Value {
    let pending = progress::read(channel).unwrap_or_default().notice_pending;
    json!({
        "provider": provider,
        "channel_id": channel.to_string(),
        "accepts": hold_reason.is_none(),
        "hold_reason": hold_reason,
        "notice_pending_count": pending.count,
        "notice_pending_oldest_age_secs": pending.oldest_since.map(|since| since.elapsed().as_secs()),
    })
}

pub(super) fn attach(
    body: &mut Value,
    detailed: bool,
    _agy_readiness: Option<&dyn Fn(u64) -> Result<(), &'static str>>,
) {
    if !detailed {
        return;
    }
    let rows = cutover::boot_ownership()
        .into_iter()
        .filter_map(|(channel, kind, candidate)| {
            let provider = match kind? {
                RuntimeHandoffKind::ClaudeTui => ProviderKind::Claude,
                RuntimeHandoffKind::CodexTui => ProviderKind::Codex,
                _ => return None,
            };
            let [(mode, why), (next_mode, next_why)] = mode_evidence(&provider, channel);
            let provider = provider.as_str();
            let route = intake_route::route(provider, channel);
            let reason = match route {
                IntakeRoute::Gateway => None,
                IntakeRoute::Hold(reason) => Some(reason),
                IntakeRoute::Unselected => Some("channel is not owned by O".into()),
            };
            let mut row = row(provider, channel, reason.as_deref());
            row["mode"] = json!(mode);
            row["mode_reason"] = why.into();
            row["next_mode"] = json!(next_mode);
            row["next_mode_reason"] = next_why.into();
            if let Some(route) = reattach_route_for(channel, provider) {
                let endpoint = route.endpoint;
                let local = crate::config::session_hosts::local_node();
                row["session_host"] = json!({
                    "engine": endpoint.host.label(), "endpoint": endpoint.key,
                    "node": endpoint.execution_node,
                    "local": local.map(|node| node == endpoint.execution_node),
                });
            }
            if let Some(reason) = candidate.and_then(|candidate| candidate.late_adoption_reason()) {
                row["adoption_reason"] = reason.into();
            }
            Some(row)
        })
        .collect::<Vec<_>>();
    #[cfg(unix)]
    let mut rows = rows;
    #[cfg(unix)]
    cutover::with_boot_channels(|boot| {
        if let Some(boot) = boot {
            rows.extend(boot.agy_channels().iter().map(|&channel| {
                let ready = _agy_readiness
                    .ok_or("Discord registry is unavailable")
                    .and_then(|readiness| readiness(channel));
                row("antigravity", channel, ready.err())
            }));
        }
    });
    body["tui_o_writer_readiness"] = rows.into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::cutover::test_override;

    #[cfg(unix)]
    #[tokio::test]
    async fn writer_readiness_reports_terminal_choice_over_boot_host() {
        use crate::services::session_host::registry::session_core_rig_tests::{
            FakeCore, boot_config,
        };
        use crate::services::session_host::{HostKind, thread_host};

        let [hc, rex] = [HostKind::HerdrCore, HostKind::Rex].map(FakeCore::start);
        let at = ("here", "7583291", &ProviderKind::Codex);
        let config = boot_config(at, HostKind::HerdrCore, &[&hc, &rex]);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _boot = test_override::force_channels(&[(7583291, RuntimeHandoffKind::CodexTui)]);
        thread_host::begin_switch(7583291, HostKind::Rex, None);
        let body = super::super::tests::health_body("/health/detail", None).await;
        thread_host::end_switch(7583291, false);
        assert_eq!(
            body["tui_o_writer_readiness"][0]["session_host"],
            json!({"engine":"rex", "endpoint":"core", "node":"here", "local":true})
        );
    }

    #[tokio::test]
    async fn writer_readiness_projects_the_admission_result_per_boot_channel() {
        use super::super::tests::health_body;
        use crate::config::session_hosts::force_for_test;
        use crate::services::session_host::{
            HostKind,
            surface_policy::{Relation, force_relation_for_test},
            thread_host::{self, Mode},
        };
        #[cfg(windows)]
        {
            if !test_override::isolated_binding_case(concat!(
                module_path!(),
                "::writer_readiness_projects_the_admission_result_per_boot_channel"
            )) {
                return;
            }
            crate::services::tui_o::ownership::gate("claude").acquired();
        }
        let channels = [
            (805601, RuntimeHandoffKind::ClaudeTui),
            (805602, RuntimeHandoffKind::CodexTui),
        ];
        let _boot = test_override::force_channels(&channels).with_screen();
        let _unhosted = force_for_test(None, &[]);
        let mut body = json!({});
        #[cfg(not(windows))]
        let _probe = intake_route::test_probe::answer_with(|channel| channel == 805601);
        attach(&mut body, true, None);
        let rows = body["tui_o_writer_readiness"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let (mode, reason) = if cfg!(windows) {
            ("stream", "default")
        } else {
            ("tui", "terminal_setting")
        };
        assert_eq!(
            rows[0],
            json!({"provider":"claude", "channel_id":"805601", "accepts":true, "hold_reason":null,
                "notice_pending_count":0, "notice_pending_oldest_age_secs":null,
                "mode":mode, "mode_reason":reason, "next_mode":mode, "next_mode_reason":reason})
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

        let _hosted = force_for_test(None, &[(805601, "fixture"), (805602, "fixture")]);
        thread_host::saved_mode_for_test(805602, Some(Mode::Stream));
        let facts = |row: &Value| {
            json!(
                ["mode", "mode_reason", "next_mode", "next_mode_reason"]
                    .map(|key| row.get(key).expect("mode evidence field"))
            )
        };
        let report = || {
            let mut body = json!({});
            attach(&mut body, true, None);
            body["tui_o_writer_readiness"].take()
        };
        let chosen = health_body("/health/detail", None).await["tui_o_writer_readiness"].take();
        assert_eq!(
            facts(&chosen[0]),
            json!(["tui", "terminal_setting", "tui", "terminal_setting"])
        );
        assert_eq!(
            facts(&chosen[1]),
            json!(["stream", "channel_choice", "stream", "channel_choice"])
        );
        let repeated = health_body("/health/detail", None).await;
        for (i, row) in chosen.as_array().unwrap().iter().enumerate() {
            assert_eq!(facts(&repeated["tui_o_writer_readiness"][i]), facts(row));
        }
        assert!(
            health_body("/health", None)
                .await
                .get("tui_o_writer_readiness")
                .is_none()
        );

        let host = HostKind::HerdrCore;
        thread_host::note_live(805602, Some((host, Mode::Tui)));
        assert_eq!(
            facts(&report()[1]),
            json!(["tui", "running", "stream", "channel_choice"])
        );
        thread_host::begin_move(805602, host, None, Some(Mode::Stream));
        assert_eq!(
            facts(&report()[1]),
            json!(["stream", "switching", "stream", "channel_choice"])
        );
        thread_host::end_switch(805602, false);
        thread_host::note_live(805602, None);
        let _child = force_relation_for_test(805601, Relation::Child { parent: 805602 });
        assert_eq!(
            facts(&report()[0]),
            json!(["stream", "parent_choice", "stream", "parent_choice"])
        );
        thread_host::begin_move(805602, host, None, Some(Mode::Tui));
        assert_eq!(
            facts(&report()[0]),
            json!(["tui", "parent_switching", "stream", "parent_choice"])
        );
        thread_host::end_switch(805602, false);
        thread_host::saved_mode_for_test(805602, Some(Mode::Tui));
        let terminal = report();
        assert_eq!(
            facts(&terminal[0]),
            json!(["tui", "parent_choice", "tui", "parent_choice"])
        );
        assert_eq!(
            facts(&terminal[1]),
            json!(["tui", "channel_choice", "tui", "channel_choice"])
        );
        thread_host::saved_mode_for_test(805602, Some(Mode::Stream));
        drop(_child);
        let _unresolved = force_relation_for_test(805601, Relation::Unresolved);
        let unread = report();
        assert_eq!(facts(&unread[0]), json!([null, "unknown", null, "unknown"]));
        assert_eq!(facts(&unread[1]), facts(&chosen[1]));
        thread_host::note_live(805601, Some((host, Mode::Stream)));
        assert_eq!(
            facts(&report()[0]),
            json!(["stream", "running", null, "unknown"])
        );
        thread_host::note_live(805601, None);
        thread_host::saved_mode_for_test(805602, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn writer_readiness_reports_current_late_adoption_reason() {
        use crate::services::chat::krx_tui_o_test_host::host_start_support::TestIo;
        use crate::services::tui_o::shadow::{self, ShadowProvider};
        use crate::services::tui_o::writer::{host::HostIo, late_adopt, test_support::Harness};
        use crate::services::tui_prompt_dedupe::binding_events as p5;

        let channels = [(865701, RuntimeHandoffKind::ClaudeTui)];
        let _boot = test_override::force_candidates(&channels);
        let _probe = intake_route::test_probe::answer_with(|_| false);
        let (channel, _, candidate) = cutover::boot_ownership_for(channels[0].0).unwrap();
        let candidate = candidate.unwrap();
        assert!(candidate.defer_for_test(channel));

        let harness = Harness::new();
        let io = TestIo::for_late_adoption(&harness);
        let provider = ShadowProvider::Claude;
        let root = harness._runtime.path();
        let transcript = root.join("bound.jsonl");
        std::fs::write(&transcript, b"").unwrap();
        let source = shadow::binding_reader::source_id_for("s1", &transcript).unwrap();
        let event = p5::BindingEvent {
            seq: 1,
            channel_id: channel,
            provider: "claude".into(),
            tmux_session: "tmux".into(),
            execution_nonce: None,
            old: None,
            new: p5::BindingTarget::Source(source),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        let dir = root.join(p5::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let mut line = serde_json::to_vec(&event).unwrap();
        line.push(b'\n');
        std::fs::write(dir.join(format!("{channel}.log")), line).unwrap();
        p5::set_test_root(Some(root));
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
        attach(&mut detail, true, None);
        assert_eq!(
            detail["tui_o_writer_readiness"][0]["adoption_reason"],
            "no unique transcript bound since the floor"
        );
        let mut public = json!({});
        attach(&mut public, false, None);
        assert!(public.get("tui_o_writer_readiness").is_none());

        {
            let _replacement = test_override::force_candidates(&channels);
            attach(&mut detail, true, None);
            assert!(
                detail["tui_o_writer_readiness"][0]
                    .get("adoption_reason")
                    .is_none()
            );
        }
        assert!(candidate.confirm_store_for_test());
        attach(&mut detail, true, None);
        assert!(
            detail["tui_o_writer_readiness"][0]
                .get("adoption_reason")
                .is_none()
        );
    }
}
