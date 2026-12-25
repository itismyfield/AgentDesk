const BUILD_INFO_SCHEMA: u64 = 1;

pub(crate) fn build_info_json() -> serde_json::Value {
    let info = serde_json::json!({
        "schema": BUILD_INFO_SCHEMA,
        "version": env!("CARGO_PKG_VERSION"),
        "o_tui_writer": true,
        "o_store_thread_children": true,
        "o_ledger_operator_resume": true,
        "o_ledger_input_notice": true,
        "o_ledger_scheduled_input_notice": true,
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
                "relay_formats": [[1, 1, 1]], "journal_versions": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
                "steering": true,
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
