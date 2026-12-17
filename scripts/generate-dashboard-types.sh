set -eu
cd "$(dirname "$0")/.."
python3 scripts/check_dashboard_response_contract.py --write
ADK_WRITE_DASHBOARD_TYPES=1 cargo test -p agentdesk -p adk-runtime -p adk-engine --lib dashboard_response_types_match_committed
