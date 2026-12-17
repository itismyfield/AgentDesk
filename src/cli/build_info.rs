//! `agentdesk build-info`: build switches the deploy scripts read from the binary they are
//! about to install or roll back from, never from Rust source text.

/// Bumped when a field changes meaning; scripts read any other schema as unknown values.
const BUILD_INFO_SCHEMA: u64 = 1;

pub(crate) fn build_info_json() -> serde_json::Value {
    let info = serde_json::json!({
        "schema": BUILD_INFO_SCHEMA,
        "version": env!("CARGO_PKG_VERSION"),
        // CONSUMED-BY: scripts/deploy-release.sh (`_binary_build_flag … o_tui_writer`).
        // Every build runs the O writer for its boot-selected channels.
        "o_tui_writer": true,
        // CONSUMED-BY: scripts/deploy-release.sh (`_binary_would_revert_o_child_store`).
        // Every build writes and restores thread child stores; the store admits what this reports.
        "o_store_thread_children": true,
        // CONSUMED-BY: scripts/deploy-release.sh (`_binary_build_flag … o_ledger_operator_resume`).
        // Every build includes the ledger reader and the guarded writer consumer.
        "o_ledger_operator_resume": true,
        // CONSUMED-BY: scripts/deploy-release.sh (`_binary_build_flag … o_ledger_input_notice`).
        // Every build reads and writes the notice ledger format.
        "o_ledger_input_notice": true,
        // CONSUMED-BY: scripts/deploy-release.sh (`_binary_build_flag … o_ledger_scheduled_input_notice`).
        // Every build replays a scheduled fire's notice evidence, which keeps its `isMeta` row.
        "o_ledger_scheduled_input_notice": true,
        // CONSUMED-BY: scripts/deploy-release.sh (`_rollback_would_revert_o_spool`).
        "o_spool_write_version": crate::services::tui_o::shadow::IDENTITY_VERSION,
        "o_spool_readable_versions":
            crate::services::tui_o::store::spool::READABLE_IDENTITY_VERSIONS,
    });
    #[cfg(unix)]
    let info = {
        let mut info = info;
        let relay = crate::services::agy_acp::relay::FORMAT_VERSION;
        info["agy_acp_recorded_reader"] = serde_json::json!({
            "relay_formats": [[relay, relay, relay]],
            "journal_versions": crate::services::tui_o::store::agy_delivery::READABLE_VERSIONS,
            "marker_versions": [adk_discord::services::discord::inflight::inflight_state_version()],
            "steering": true,
        });
        info
    };
    info
}

pub(crate) fn handle_build_info() {
    println!("{}", build_info_json());
}

#[cfg(test)]
mod tests {
    use super::build_info_json;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: crate::cli::args::Commands,
    }

    #[test]
    fn build_info_reports_the_compiled_switches() {
        let info = build_info_json();
        assert_eq!(info["schema"], 1);
        #[cfg(unix)]
        assert_eq!(
            info["agy_acp_recorded_reader"],
            serde_json::json!({
                "relay_formats": [[1, 1, 1]], "journal_versions": [1, 2, 3, 4, 5],
                "marker_versions": [9], "steering": true,
            })
        );
        #[cfg(not(unix))]
        assert!(info.get("agy_acp_recorded_reader").is_none());
        assert_eq!(
            info["o_spool_write_version"],
            crate::services::tui_o::shadow::IDENTITY_VERSION
        );
        assert_eq!(
            info["o_spool_readable_versions"],
            serde_json::json!(crate::services::tui_o::store::spool::READABLE_IDENTITY_VERSIONS)
        );
        assert_eq!(info["o_tui_writer"], true);
        assert_eq!(info["o_store_thread_children"], true);
        assert_eq!(info["o_ledger_operator_resume"], true);
        assert_eq!(info["o_ledger_input_notice"], true);
        assert_eq!(info["o_ledger_scheduled_input_notice"], true);
    }

    #[test]
    fn build_info_is_a_subcommand() {
        let cli = Cli::try_parse_from(["agentdesk", "build-info"]).expect("parse build-info");
        assert!(matches!(cli.command, crate::cli::args::Commands::BuildInfo));
    }
}
