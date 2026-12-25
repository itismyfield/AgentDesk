if run_check cargo "vistool end-to-end on a cargo fixture"; then
# serial-group: cargo-target
AGENTDESK_VISTOOL_E2E=1 "$PYTHON" -m unittest scripts.crate_split.tests.test_vistool.EndToEnd
fi
