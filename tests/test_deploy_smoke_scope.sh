#!/usr/bin/env bash
# Exercise the production coordinator with fake probes; never deploy or send.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
. "$root/scripts/e2e/post_deploy_smoke.sh"
export ADK_REL="$scratch/runtime"
export POST_DEPLOY_SMOKE_STAMP=fixture
POST_DEPLOY_SMOKE_EVIDENCE="$scratch/evidence"
export REL_PORT=1
relay_calls=0
durable_calls=0
turn_calls=0
api_calls=0
probe_fail=0
_post_deploy_smoke_wedge_reset() { :; }
_post_deploy_smoke_note() { printf '%s\n' "$*" >> "$POST_DEPLOY_SMOKE_EVIDENCE"; }
_post_deploy_smoke_wait_for_startup_recovery() { :; }
_post_deploy_smoke_check_wedges() { :; }
_post_deploy_smoke_check_fail_closed_warn_rate() { :; }
_post_deploy_smoke_probe_apis() {
    api_calls=$((api_calls + 1))
    export POST_DEPLOY_SMOKE_READY=true
    return "$probe_fail"
}
_post_deploy_smoke_check_relay_round_trip() { relay_calls=$((relay_calls + 1)); }
_post_deploy_smoke_check_durable_record() { durable_calls=$((durable_calls + 1)); }
_post_deploy_smoke_check_turn_scenarios() { turn_calls=$((turn_calls + 1)); }
export POST_DEPLOY_SMOKE_SCOPE=api
_run_post_deploy_functional_smoke
test "$api_calls:$relay_calls:$durable_calls:$turn_calls" = 1:0:0:0
test "$POST_DEPLOY_SMOKE_DURABLE_COVERAGE" = 'not evaluated: operator selected API smoke scope'
test "$POST_DEPLOY_SMOKE_TURN_COVERAGE" = 'not evaluated: operator selected API smoke scope'
probe_fail=1
if _run_post_deploy_functional_smoke; then
    echo 'API failure was hidden' >&2
    exit 1
fi
test "$api_calls:$relay_calls:$durable_calls:$turn_calls" = 2:0:0:0
probe_fail=0
export POST_DEPLOY_SMOKE_SCOPE=full
_run_post_deploy_functional_smoke
test "$api_calls:$relay_calls:$durable_calls:$turn_calls" = 3:1:1:1
unset POST_DEPLOY_SMOKE_SCOPE
_run_post_deploy_functional_smoke
test "$api_calls:$relay_calls:$durable_calls:$turn_calls" = 4:2:2:2
echo 'PASS: API scope preserves API failures and full/default retain external probes'

POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY="$scratch/health.json"
account_body="$scratch/accounts.json"
printf '%s\n' '{"code":"not_installed"}' > "$account_body"
printf '%s\n' '{"providers":[{"name":"codex"}]}' > "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY"
_post_deploy_smoke_optional_accounts_absent /api/claude-accounts 503 "$account_body"
if _post_deploy_smoke_optional_accounts_absent /api/sessions 503 "$account_body"; then exit 1; fi
if _post_deploy_smoke_optional_accounts_absent /api/claude-accounts 502 "$account_body"; then exit 1; fi
printf '%s\n' '{"code":"probe_failed"}' > "$account_body"
if _post_deploy_smoke_optional_accounts_absent /api/claude-accounts 503 "$account_body"; then exit 1; fi
printf '%s\n' '{"code":"not_installed"}' > "$account_body"
for health in '{"providers":[{"name":"claude"}]}' '{"providers":[{"name":"CLAUDE"}]}' '{}' '{"providers":[{}]}'; do
    printf '%s\n' "$health" > "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY"
    if _post_deploy_smoke_optional_accounts_absent /api/claude-accounts 503 "$account_body"; then exit 1; fi
done
echo 'PASS: absent optional Claude accounts do not hide configured providers or other API failures'

test "${#POST_DEPLOY_SMOKE_FAILURES[@]}" -eq 0
_notify_channel() { printf '%s\n' "$1" > "$scratch/alert"; }
REPO="$root" POST_DEPLOY_SMOKE_CREATE_ISSUE=off _report_post_deploy_smoke_failure
test -s "$scratch/alert"
draft="$ADK_REL/logs/post-deploy-smoke-issue-draft-fixture.md"
grep -Fxq '## 완료 기준' "$draft"
sed -n '/^<details>$/,/^<\/details>$/p' "$draft" | grep 'Commit:' >/dev/null
test "$(tail -1 "$draft")" = '</details>'
echo 'PASS: nounset handles an empty findings array'
