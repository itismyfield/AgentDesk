#!/usr/bin/env bash
# #6092: a landed deploy must not be failed by degradation it cannot cause or clear.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
. "$REPO_ROOT/scripts/_defaults.sh"

FAILURES=0
pass() { echo "  ✓ $1"; }
fail() { echo "  ✗ $1" >&2; FAILURES=$((FAILURES + 1)); }

# $1 reasons JSON array, $2 fully_recovered, $3.. extra top-level JSON pairs
body() {
    local reasons="$1" recovered="$2"
    shift 2
    printf '{"db":true,"dashboard":true,"server_up":true,"status":"degraded",'
    printf '"ok":false,"fully_recovered":%s,"degraded_reasons":%s%s}' \
        "$recovered" "$reasons" "${1:+,$1}"
}

ready() { health_json_is_ready "$1" 1 1 1 1 >/dev/null 2>&1; }

expect_ready() {
    if ready "$2"; then pass "$1"; else fail "$1 — a landed deploy would be failed"; fi
}
expect_blocked() {
    if ready "$2"; then fail "$1 — a broken node would be reported as a good deploy"; else pass "$1"; fi
}

echo "§1 the measured incident: two relay reasons and a queue depth together"

SHARED_FIXTURE_CHANNEL_ID=9000000000000000001
printf -v INCIDENT '["relay_verdict_transport_unknown_claude_%s","relay_verdict_unknown_codex_9000000000000000002","provider:codex:pending_queue_depth:4"]' \
    "$SHARED_FIXTURE_CHANNEL_ID"
expect_ready "the reconstructed 2026-09-22 payload verifies instead of polling to the deadline" \
    "$(body "$INCIDENT" true)"

echo "§2 membership, not homogeneity: mixing two accepted classes stays accepted"

for mix in \
    '["relay_verdict_unknown_codex_c1","provider:codex:pending_queue_depth:1"]' \
    '["relay_verdict_expired_claude_c1","relay_verdict_degraded_codex_c2"]' \
    '["relay_verdict_unknown_codex_c1","provider:codex:reconcile_in_progress"]' \
    '["provider:codex:pending_queue_depth:0","provider:claude:reconcile_in_progress"]'; do
    expect_ready "accepted mix: $mix" "$(body "$mix" true)"
done

echo "§3 reordering or combining accepted reasons never turns them into a refusal"

a='["relay_verdict_unknown_codex_c1","provider:codex:pending_queue_depth:4"]'
b='["provider:codex:pending_queue_depth:4","relay_verdict_unknown_codex_c1"]'
if ready "$(body "$a" true)" && ready "$(body "$b" true)"; then
    pass "reason order does not change the verdict"
else
    fail "reason order changes the verdict"
fi

echo "§4 any depth is a backlog, never evidence that a promotion failed"

for depth in 0 4 97 100000; do
    expect_ready "pending_queue_depth:$depth does not block a deploy" \
        "$(body "[\"provider:codex:pending_queue_depth:$depth\"]" true)"
done

echo "§5 a structural reason blocks even when mixed with accepted ones"

for blocker in db_unavailable doctor_missing latest_postgres_migration_missing \
    manifest_missing registry_unavailable repo_head_missing repo_dirty_missing \
    runtime_root_unavailable provider:codex:reconcile_stalled; do
    expect_blocked "$blocker blocks alongside an accepted reason" \
        "$(body "[\"relay_verdict_unknown_codex_c1\",\"$blocker\"]" true)"
done

echo "§6 an unrecognised reason fails closed, so a newly added one cannot slip through"

expect_ready "a missing O binding retains ownership without blocking deploy" \
    "$(body '["tui_o:binding_missing:43"]' true)"
expect_blocked "a registered O channel missing from selection still blocks" \
    "$(body '["tui_o:selection_missing:43"]' true)"
expect_blocked "a selection alarm blocks alongside a missing binding" \
    "$(body '["tui_o:binding_missing:43","tui_o:selection_missing:42"]' true)"
for reason in tui_o:binding_missing:x tui_o:binding_missing:43:extra; do
    expect_blocked "malformed missing binding reason blocks: $reason" \
        "$(body "[\"$reason\"]" true)"
done

expect_blocked "an unknown reason blocks" \
    "$(body '["relay_verdict_unknown_codex_c1","a_reason_this_script_has_never_seen"]' true)"

echo "§7 fully_recovered=false no longer waves reasons through unread"

expect_blocked "a blocking reason is not rescued by fully_recovered=false" \
    "$(body '["provider:codex:reconcile_stalled"]' false)"
expect_blocked "an unknown reason is not rescued by fully_recovered=false" \
    "$(body '["a_reason_this_script_has_never_seen"]' false)"

echo "§8 reconcile is accepted only while the caller allows it"

RECONCILE="$(body '["provider:codex:reconcile_in_progress"]' true)"
if health_json_is_ready "$RECONCILE" 1 1 1 1 >/dev/null 2>&1; then
    pass "allow_reconcile_degraded=1 accepts reconcile_in_progress"
else
    fail "allow_reconcile_degraded=1 rejected reconcile_in_progress"
fi
if health_json_is_ready "$RECONCILE" 1 0 1 1 >/dev/null 2>&1; then
    fail "allow_reconcile_degraded=0 accepted reconcile_in_progress anyway"
else
    pass "allow_reconcile_degraded=0 still refuses it"
fi

echo "§9 class preconditions survive the move to one matcher"

expect_blocked "gateway_standby without cluster_standby is not a free pass" \
    "$(body '["gateway_standby"]' true)"
STANDBY='{"db":true,"dashboard":true,"server_up":true,"cluster_standby":true,"status":"degraded","ok":false,"degraded_reasons":["gateway_standby","provider:codex:gateway_standby"]}'
expect_ready "a settled standby peer still verifies" "$STANDBY"

echo "§9b standby tokens join the set only once the body proves it is a standby"

sb() { printf '{"db":true,"dashboard":true,"server_up":true,"cluster_standby":true,"status":"degraded","ok":false,"degraded_reasons":%s}' "$1"; }
expect_ready "standby mixes gateway with a relay verdict" \
    "$(sb '["gateway_standby","relay_verdict_unknown_codex_c1"]')"
expect_ready "standby mixes a provider gateway token with a queue depth" \
    "$(sb '["provider:codex:gateway_standby","provider:codex:pending_queue_depth:4"]')"
expect_blocked "the same mix without cluster_standby is refused" \
    "$(body '["gateway_standby","relay_verdict_unknown_codex_c1"]' true)"
expect_blocked "a standby claiming healthy is contradictory" \
    '{"db":true,"dashboard":true,"server_up":true,"cluster_standby":true,"status":"healthy","ok":true,"degraded_reasons":[]}'
expect_ready "a healthy standby the server marks as its configured runner role" \
    '{"db":true,"dashboard":true,"server_up":true,"cluster_standby":true,"standby_expected":true,"status":"healthy","ok":true,"degraded_reasons":[],"role_expected_reasons":["provider:codex:gateway_standby"]}'

echo "§9c a queue depth stops counting only for a deploy verdict"

QUEUE="$(body '["provider:codex:pending_queue_depth:4"]' true)"
if health_json_is_ready "$QUEUE" 1 1 1 1 >/dev/null 2>&1; then
    pass "the deploy verdict accepts a backlog"
else
    fail "the deploy verdict refused a backlog"
fi
if health_json_is_ready "$QUEUE" 1 1 1 >/dev/null 2>&1; then
    fail "a non-deploy caller accepted it — the deploy policy leaked into the shared predicate"
else
    pass "a non-deploy caller still refuses it"
fi
DEFERRED_BACKLOG="$(body '["provider:codex:deferred_hooks_backlog:1"]' true)"
if health_json_is_ready "$DEFERRED_BACKLOG" 1 1 1 1 >/dev/null 2>&1; then
    pass "the deploy verdict accepts its deferred hook backlog"
else
    fail "the deploy verdict refused its deferred hook backlog"
fi
if health_json_is_ready "$DEFERRED_BACKLOG" 1 1 1 >/dev/null 2>&1; then
    fail "a non-deploy caller accepted deferred hook backlog"
else
    pass "a non-deploy caller still refuses deferred hook backlog"
fi
ZERO_DEFERRED_BACKLOG="$(body '["provider:codex:deferred_hooks_backlog:0"]' true)"
if health_json_is_ready "$ZERO_DEFERRED_BACKLOG" 1 1 1 1 >/dev/null 2>&1; then
    fail "a zero deferred hook count was accepted as backlog"
else
    pass "a zero deferred hook count is not treated as backlog"
fi
if health_json_is_ready "$(body '["relay_verdict_unknown_codex_c1"]' true)" 1 0 0 >/dev/null 2>&1; then
    pass "a relay verdict stays acceptable to every caller, as it was before"
else
    fail "a relay verdict became blocking for non-deploy callers"
fi

echo "§9d the other flags keep their meaning"

NO_DASH='{"db":true,"dashboard":false,"server_up":true,"status":"degraded","ok":false,"fully_recovered":true,"degraded_reasons":["relay_verdict_unknown_codex_c1"]}'
if health_json_is_ready "$NO_DASH" 1 1 1 1 >/dev/null 2>&1; then
    fail "require_dashboard=1 accepted a body with dashboard=false"
else
    pass "require_dashboard=1 still refuses dashboard=false"
fi
if health_json_is_ready "$NO_DASH" 0 1 1 1 >/dev/null 2>&1; then
    pass "require_dashboard=0 still ignores the dashboard"
else
    fail "require_dashboard=0 refused a body it used to accept"
fi
UNHEALTHY='{"ok":false,"status":"unhealthy","version":"x","db":true,"dashboard":true,"server_up":true,"fully_recovered":false,"cluster_standby":false,"degraded":true,"startup_status":"doctor_skipped","startup_degraded":false,"startup_degraded_reasons":[],"latest_startup_doctor":{"available":true,"doctor_status":"skipped","skipped":true,"skipped_reason":"no_provider_runtimes_registered"}}'
if health_json_is_ready "$UNHEALTHY" 1 1 1 1 >/dev/null 2>&1; then
    pass "allow_no_provider_runtimes=1 still rescues the unhealthy leader-only node"
else
    fail "allow_no_provider_runtimes=1 stopped rescuing it"
fi
if health_json_is_ready "$UNHEALTHY" 1 1 0 1 >/dev/null 2>&1; then
    fail "allow_no_provider_runtimes=0 rescued it anyway"
else
    pass "allow_no_provider_runtimes=0 still refuses it"
fi

echo "§9e a profile that declares no dashboard is not held to one; anything else still is"

# $1 the dashboard_required pair (empty omits the field), $2 extra degraded reasons
runner() {
    local pair="${1:+$1,}" extra="${2:+,$2}"
    printf '{"ok":false,"status":"degraded","server_up":true,"db":true,"dashboard":false,%s' "$pair"
    printf '"cluster_standby":false,"runtime_profile":"runner","fully_recovered":true,'
    printf '"degraded_reasons":["provider:claude:tui_output_requires_gateway","provider:codex:tui_output_requires_gateway"%s],' "$extra"
    printf '"tui_output_gateway_channels":["claude:worker:complete:20","codex:worker:complete:3"]}'
}
RUNNER="$(runner '"dashboard_required":false' '')"
RUNNER_REQUIRED="$(runner '"dashboard_required":true' '')"
RUNNER_UNDECLARED="$(runner '' '')"
RUNNER_UNKNOWN_REASON="$(runner '"dashboard_required":false' '"provider:claude:something_else"')"
expect_ready "a runner reporting dashboard_required=false verifies without a dashboard" "$RUNNER"
expect_blocked "dashboard_required=true still requires the dashboard" "$RUNNER_REQUIRED"
expect_blocked "a body without dashboard_required still requires the dashboard" "$RUNNER_UNDECLARED"
expect_blocked "a non-boolean dashboard_required does not waive it" \
    "$(runner '"dashboard_required":"false"' '')"
expect_blocked "the waiver does not admit an unverified reason" "$RUNNER_UNKNOWN_REASON"

echo "§10 the blocking reasons are named, so a timeout says what it waited on"

named=$(_health_json_deploy_blocking_reasons \
    "$(body '["relay_verdict_unknown_codex_c1","db_unavailable","provider:codex:pending_queue_depth:4"]' true)" \
    "$(_health_json_deploy_nonblocking_ere 1 1 0)")
if [ "$named" = "db_unavailable" ]; then
    pass "only the blocking reason is named ($named)"
else
    fail "expected 'db_unavailable', got '$named'"
fi

echo "§10b a list the matcher cannot read is blocking, not an absence of blockers"

for recovered in true false; do
    expect_blocked "an empty reason element blocks with fully_recovered=$recovered" \
        "$(body '["relay_verdict_unknown_codex_c1",""]' "$recovered")"
done
named=$(_health_json_deploy_blocking_reasons \
    "$(body '["relay_verdict_unknown_codex_c1",""]' false)" \
    "$(_health_json_deploy_nonblocking_ere 1 1 0)")
if [ "$named" = "unreadable_degraded_reasons" ]; then
    pass "an unreadable list is named as the blocker ($named)"
else
    fail "an unreadable list produced '$named', so fully_recovered=false would wave it through"
fi

echo "§10c the timeout diagnostic uses the policy the verdict used"

verdict_ere() {
    local b="$1" standby=0
    _health_json_field_is_true "$b" "cluster_standby" && standby=1
    _health_json_deploy_nonblocking_ere 1 1 "$standby"
}
accepted=$(_health_json_deploy_blocking_reasons "$QUEUE" "$(verdict_ere "$QUEUE")")
if [ -z "$accepted" ]; then
    pass "a backlog the health axis accepted is not named as deploy-blocking"
else
    fail "the diagnostic named '$accepted', which the verdict had accepted"
fi
STANDBY_BODY="$(sb '["provider:codex:gateway_standby"]')"
accepted=$(_health_json_deploy_blocking_reasons "$STANDBY_BODY" "$(verdict_ere "$STANDBY_BODY")")
if [ -z "$accepted" ]; then
    pass "a proven standby's gateway token is not named as deploy-blocking"
else
    fail "the diagnostic named '$accepted' on a standby the verdict accepted"
fi

echo "§10d policy comes from the body, so no call site can rebuild a partial one"

# Behaviour, not formatting: the wrapper is the only way to build the set, and
# it reads the structural proof itself.
standby_ere=$(_health_json_deploy_nonblocking_ere_for_body "$(sb '["gateway_standby"]')" 1 1)
plain_ere=$(_health_json_deploy_nonblocking_ere_for_body "$(body '["gateway_standby"]' true)" 1 1)
if grep -q "gateway_standby" <<<"$standby_ere"; then
    pass "a proven standby body admits the gateway tokens"
else
    fail "a proven standby body did not admit them"
fi
if grep -q "gateway_standby" <<<"$plain_ere"; then
    fail "a body without cluster_standby admitted the gateway tokens anyway"
else
    pass "a body without cluster_standby does not"
fi
if grep -q "pending_queue_depth" <<<"$(_health_json_deploy_nonblocking_ere_for_body "$QUEUE" 1 1)"; then
    pass "the deploy authorization admits a backlog"
else
    fail "the deploy authorization did not admit a backlog"
fi
if grep -q "pending_queue_depth" <<<"$(_health_json_deploy_nonblocking_ere_for_body "$QUEUE" 1 0)"; then
    fail "a backlog was admitted without the deploy authorization"
else
    pass "without the deploy authorization it is not admitted"
fi
if grep -q "reconcile_in_progress" <<<"$(_health_json_deploy_nonblocking_ere_for_body "$QUEUE" 0 1)"; then
    fail "reconcile was admitted without its own authorization"
else
    pass "reconcile still needs its own authorization"
fi
# Nothing may build the set except through the wrapper, or a call site could
# supply its own structural proof and drift from the body.
PEER_VERDICT_SH="$REPO_ROOT/scripts/lib/deploy_peer_verdict.sh"
for f in "$REPO_ROOT/scripts/deploy-release.sh" "$REPO_ROOT/scripts/deploy.sh" "$REPO_ROOT/scripts/lib/"deploy_*.sh \
    "$REPO_ROOT/scripts/_defaults.sh"; do
    [ -e "$f" ] || continue
    builders=$(grep -n "_health_json_deploy_nonblocking_ere " "$f" \
        | grep -v "_health_json_deploy_nonblocking_ere_for_body" || true)
    if [ "$(basename "$f")" = "_defaults.sh" ]; then
        # Exactly one: the wrapper's own call.
        if [ "$(grep -c . <<<"${builders:-}")" = "1" ] && [ -n "$builders" ]; then
            pass "_defaults.sh builds the set in exactly one place"
        else
            fail "_defaults.sh builds the set in $(grep -c . <<<"${builders:-}") places, not one"
        fi
    elif [ -z "$builders" ]; then
        pass "$(basename "$f") only ever derives the set from a body"
    else
        fail "$(basename "$f") builds the accepted set itself: $builders"
    fi
done

echo "§10e a status outside the contract blocks, and a healthy body explains nothing"

for recovered in true false; do
    expect_blocked "an unrecognised status blocks with fully_recovered=$recovered" \
        "{\"db\":true,\"dashboard\":true,\"server_up\":true,\"status\":\"something_new\",\"fully_recovered\":$recovered,\"degraded_reasons\":[\"relay_verdict_unknown_codex_c1\"]}"
done

HEALTHY_WITH_STALE='{"db":true,"dashboard":true,"server_up":true,"status":"healthy","ok":true,"degraded_reasons":["some_stale_reason"]}'
expect_ready "a healthy body is ready whatever stale reasons it carries" "$HEALTHY_WITH_STALE"
# The diagnostic must not classify reasons the health axis never refused.
diag=$(grep -n -B4 '_health_json_deploy_blocking_reasons' "$PEER_VERDICT_SH" || true)
if grep -q 'health_ready' <<<"$diag" && grep -q 'degraded' <<<"$diag"; then
    pass "the timeout diagnostic runs only when the health axis refused a degraded body"
else
    fail "the timeout diagnostic runs unconditionally, so a marker or head timeout names health reasons"
fi

echo "§10f a TUI O channel released to Legacy is not a deploy blocker; a halted one is"

printf -v RELEASED '["tui_o:released:%s","tui_o:released:7"]' \
    "$SHARED_FIXTURE_CHANNEL_ID"

# Keep incident-derived fixtures free of live channel IDs.
if jq -es '
    def ids($prefix): map(select(startswith($prefix)) | ltrimstr($prefix));
    "9000000000000000001" as $shared
    | (.[0] | ids("relay_verdict_transport_unknown_claude_")) == [$shared]
      and (.[0] | ids("relay_verdict_unknown_codex_")) == ["9000000000000000002"]
      and (.[1] | ids("tui_o:released:") | sort) == ["7", $shared]
' >/dev/null 2>&1 <<< "$INCIDENT"$'\n'"$RELEASED"; then
    pass "relay and O release fixtures use the specified synthetic channel IDs"
else
    fail "relay and O release fixtures must use the specified synthetic channel IDs"
fi

expect_ready "released channels alone verify" \
    "$(body "$RELEASED" true)"
expect_ready "a released channel mixes with an accepted reason" \
    "$(body '["relay_verdict_unknown_codex_c1","tui_o:released:7"]' true)"
expect_blocked "a halted channel blocks alongside released ones" \
    "$(body '["tui_o:released:7","tui_o:halted:8"]' true)"
expect_blocked "a halted channel blocks on its own" "$(body '["tui_o:halted:8"]' true)"
expect_blocked "a released reason without a channel id is not accepted" \
    "$(body '["tui_o:released:"]' true)"
named=$(_health_json_deploy_blocking_reasons \
    "$(body '["tui_o:released:7","tui_o:halted:8"]' true)" \
    "$(_health_json_deploy_nonblocking_ere 1 1 0)")
if [ "$named" = "tui_o:halted:8" ]; then
    pass "only the halted channel is named ($named)"
else
    fail "expected 'tui_o:halted:8', got '$named'"
fi

echo "§11 the jq and no-jq paths agree on every shape above"

if ! command -v jq >/dev/null 2>&1; then
    fail "jq is absent, so this comparison would prove nothing"
else
    for shape in "$INCIDENT" '["relay_verdict_unknown_codex_c1","db_unavailable"]' \
        '["a_reason_this_script_has_never_seen"]' '["provider:codex:pending_queue_depth:4"]' \
        '["provider:codex:deferred_hooks_backlog:1"]' \
        '["provider:codex:deferred_hooks_backlog:0"]' \
        '["relay_verdict_unknown_codex_c1","provider:codex:reconcile_in_progress"]' \
        '["relay_verdict_unknown_codex_c1",""]' '["provider:a,b:pending_queue_depth:4"]' \
        '["tui_o:released:7"]' '["tui_o:released:7","tui_o:halted:8"]'; do
        b="$(body "$shape" true)"
        with_jq=0; ready "$b" || with_jq=1
        # Force the fallback by making the detector answer no, not by breaking PATH.
        without_jq=0
        (
            _health_json_has_jq() { return 1; }
            health_json_is_ready "$b" 1 1 1 1 >/dev/null 2>&1
        ) || without_jq=1
        if [ "$with_jq" = "$without_jq" ]; then
            pass "jq and fallback agree on $shape (both $([ "$with_jq" = 0 ] && echo ready || echo blocked))"
        else
            fail "jq said $with_jq but the fallback said $without_jq for $shape"
        fi
    done
fi
for want in "0 $RUNNER" "1 $RUNNER_REQUIRED" "1 $RUNNER_UNDECLARED" "1 $RUNNER_UNKNOWN_REASON"; do
    b="${want#* }"
    without_jq=0
    (
        _health_json_has_jq() { return 1; }
        health_json_is_ready "$b" 1 1 1 1 >/dev/null 2>&1
    ) || without_jq=1
    if [ "$without_jq" = "${want%% *}" ]; then
        pass "the fallback gives the §9e verdict ($without_jq) without jq"
    else
        fail "the fallback said $without_jq, §9e expects ${want%% *}: $b"
    fi
done

echo "§12 a mixed node proves standby separately for each provider"

# Reconstructed from the settled failure reasons; no Claude role is asserted.
MIXED_STANDBY=$(cat "$REPO_ROOT/tests/fixtures/health_mixed_standby_7908.json")
for mode in jq fallback; do
    if [ "$mode" = fallback ]; then
        _health_json_has_jq() { return 1; }
    elif ! command -v jq >/dev/null 2>&1; then
        fail "jq is required to exercise both mixed-node readers"
        continue
    fi
    expect_ready "$mode: a Codex standby verifies while the node is not all standby" "$MIXED_STANDBY"
    for proof in '' 'claude:standby:complete:19' 'codex:worker:complete:19' \
        'codex:gateway:complete:19' 'codex:standby:incomplete:19' \
        'codex:standby:complete:0' 'codex:standby:complete:-1' \
        'codex:standby:complete:01' 'codex:standby:complete:19x'; do
        expect_blocked "$mode: standby reason without matching proof ($proof) blocks" \
            "${MIXED_STANDBY/codex:standby:complete:19/$proof}"
    done
    for conflict in 'codex:worker:complete:19' 'codex:standby:incomplete:19' \
        'codex:standby:complete:0'; do
        for proofs in "codex:standby:complete:19\",\"$conflict" \
            "$conflict\",\"codex:standby:complete:19"; do
            expect_blocked "$mode: conflicting proof blocks in either order ($proofs)" \
                "${MIXED_STANDBY/codex:standby:complete:19/$proofs}"
        done
    done
    for blocker in 'provider:claude:gateway_standby' 'gateway_standby' \
        'provider:codex:disconnected' 'provider:codex:reconcile_stalled' \
        'provider:codex:restart_pending' 'some_future_reason'; do
        expect_blocked "$mode: Codex proof does not waive $blocker" \
            "${MIXED_STANDBY/provider:codex:gateway_standby/provider:codex:gateway_standby\",\"$blocker}"
    done
    for axis in server_up db dashboard; do
        expect_blocked "$mode: $axis=false still blocks a proven standby" \
            "${MIXED_STANDBY/\"$axis\": true/\"$axis\": false}"
    done
    expect_blocked "$mode: unhealthy still blocks a proven standby" \
        "${MIXED_STANDBY/\"degraded\"/\"unhealthy\"}"
    mixed_reconcile="${MIXED_STANDBY/provider:codex:gateway_standby/provider:codex:gateway_standby\",\"provider:claude:reconcile_in_progress}"
    expect_ready "$mode: mixed standby respects allowed reconcile" "$mixed_reconcile"
    if health_json_is_ready "$mixed_reconcile" 1 0 1 1 >/dev/null 2>&1; then
        fail "$mode: standby proof waived disallowed reconcile"
    else
        pass "$mode: disallowed reconcile still blocks"
    fi
    if (
        curl() { printf '%s' "$MIXED_STANDBY"; }
        _kickstart_launchd_job_if_needed() { return 0; }
        wait_for_http_service_health fixture 1 1 0 1 1 1 1
    ) >/dev/null 2>&1; then
        pass "$mode: the local deployment wait accepts the mixed standby"
    else
        fail "$mode: the local deployment wait refused the mixed standby"
    fi
    named=$(_health_json_deploy_blocking_reasons "$MIXED_STANDBY" \
        "$(_health_json_deploy_nonblocking_ere_for_body "$MIXED_STANDBY" 1 1)")
    if [ -z "$named" ]; then
        pass "$mode: the timeout diagnostic agrees with the mixed standby verdict"
    else
        fail "$mode: the timeout diagnostic still names $named"
    fi
done

if [ "$FAILURES" -gt 0 ]; then
    echo "$FAILURES failure(s)" >&2
    exit 1
fi
echo "all migration-independent verdict health-axis checks passed"
