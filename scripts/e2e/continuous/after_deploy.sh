#!/bin/bash
# After a healthy deploy: hand the deployed SHA to the continuous E2E runner and keep its launchd tick loaded.
# Dormant without either machine-local config (continuous or agy cell). Every failure is a printed note, never a deploy failure.
# Usage: after_deploy.sh <repo> <deployed sha> <deploy stamp> [time limit in seconds]
set -u
repo="${1:-}" sha="${2:-}" stamp="${3:-}" limit="${4:-20}"
config="${AGENTDESK_E2E_CONTINUOUS_CONFIG:-$HOME/.adk/e2e-continuous/config.json}"
agy_config="${AGENTDESK_E2E_AGY_CONFIG:-$HOME/.adk/e2e-continuous-agy/config.json}"

# The tick job only wakes the runner; the runner itself decides what is due and within budget.
# Usage: load_tick <label> <config the tick reads>
load_tick() {
    local label="$1" tick_config="$2" plist rendered
    command -v launchctl >/dev/null 2>&1 || return 0
    plist="$HOME/Library/LaunchAgents/$label.plist"
    rendered=$(sed -e "s|__REPO__|$repo|g" -e "s|__HOME__|$HOME|g" -e "s|__CONFIG__|$tick_config|g" \
        "$repo/scripts/launchd/$label.plist") || return 0
    if [ "$rendered" != "$(cat "$plist" 2>/dev/null)" ]; then
        mkdir -p "$(dirname "$plist")" || return 0
        printf '%s\n' "$rendered" > "$plist.new" && mv "$plist.new" "$plist" || return 0
        launchctl bootout "gui/$(id -u)/$label" >/dev/null 2>&1 || true
    fi
    launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1 \
        || launchctl bootstrap "gui/$(id -u)" "$plist" >/dev/null 2>&1 \
        || echo "  continuous E2E tick job could not be loaded: $plist"
}

# The agy cell has its own config and switch; the same file feeds its request queue and its tick job.
agy_request() {
    local result
    if ! result=$(cd "$repo" && python3 -E -s -m scripts.e2e.agy_cell enqueue --config "$agy_config" \
        --request-id "deploy-$stamp" --head "$sha" 2>/dev/null); then
        echo "  agy E-65=FAIL request=deploy-$stamp head=$sha: ${result:-request unavailable}"
        return 0
    fi
    echo "  agy E2E request: $result"
    case "$result" in
        *'"status": "SUBMITTED"'*) load_tick com.agentdesk.e2e-continuous-agy "$agy_config" ;;
    esac
}

companion() {
    local result
    result=$(cd "$repo" && python3 -m scripts.e2e.continuous.release_host --config "$config" \
        after-deploy --request-id "deploy-$stamp" --deploy-sha "$sha" 2>/dev/null) || result='{"status": "REJECTED"}'
    echo "  continuous E2E companion: $result"
    case "$result" in
        *'"status": "SUBMITTED"'*) load_tick com.agentdesk.e2e-continuous "$config" ;;
    esac
}

# Each step runs in its own process group under the time limit, so a stalled step can neither hold
# the deploy nor outlive it with the deploy lock inherited.
bounded() {
    set -m
    "$1" &
    local work=$! watch
    ( sleep "$limit"; kill -KILL -- "-$work" ) >/dev/null 2>&1 &
    watch=$!
    if ! wait "$work" 2>/dev/null; then
        echo "  $2 did not finish within ${limit}s; skipped"
    fi
    kill -KILL -- "-$watch" >/dev/null 2>&1
    wait "$watch" 2>/dev/null
}
if [ -f "$agy_config" ] || [ -n "${AGENTDESK_E2E_AGY_CONFIG:-}" ]; then
    bounded agy_request "agy E-65=FAIL request=deploy-$stamp head=$sha"
fi
[ -f "$config" ] && bounded companion "continuous E2E companion"
exit 0
