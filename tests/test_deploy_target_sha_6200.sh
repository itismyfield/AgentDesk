#!/usr/bin/env bash
# Pinned deploy target (AGENTDESK_DEPLOY_TARGET_SHA): leader identity/ancestry/CI gates and
# peer ff-only-to-target pre-sync, against throwaway git repos with ssh and gh stubbed.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# Overridable so a mutation run can point the same assertions at a patched copy.
DEPLOY_SH="${AGENTDESK_TEST_DEPLOY_SH:-$REPO_ROOT/scripts/deploy-release.sh}"
TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-deploy-target-sha-test.XXXXXX")
trap 'rm -rf "$TMP_ROOT"' EXIT

# Hermetic git: no operator config, hooks or signing can leak into the fixtures.
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
unset AGENTDESK_DEPLOY_SKIP_FRESHNESS AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS \
    AGENTDESK_DEPLOY_BINARY AGENTDESK_DEPLOY_ALLOW_NON_MAIN AGENTDESK_DEPLOY_ALLOW_DIRTY \
    AGENTDESK_DEPLOY_TARGET_SHA AGENTDESK_PEER_REPO_DIR

extract_function() {
    local function_name="$1"
    awk -v start="^${function_name}[(][)] [{]$" '
        $0 ~ start { printing = 1 }
        printing { print }
        printing && /^}$/ { exit }
    ' "${DEPLOY_SH%/*}/lib/deploy_source.sh" "${DEPLOY_SH%/*}/lib/deploy_peers.sh"
}

# The top-level validation block, from its assignment to the closing `fi`.
extract_target_validation() {
    awk '
        /^DEPLOY_TARGET_SHA="\$\{AGENTDESK_DEPLOY_TARGET_SHA:-\}"$/ { printing = 1 }
        printing { print }
        printing && /^fi$/ { exit }
    ' "$DEPLOY_SH"
}

for fn in _remote_freshness_required _fetch_deploy_source_sha _verify_deploy_target_sha _verify_deploy_target_ci_green _check_repo_source_identity \
    _check_repo_remote_freshness _deploy_peer_env_prelude _prepare_peer_binary _deploy_to_one_peer; do
    body="$(extract_function "$fn")"
    if [ -z "$body" ]; then
        printf 'FAIL: could not extract %s from %s\n' "$fn" "$DEPLOY_SH" >&2
        exit 1
    fi
    eval "$body"
done
validation_block="$(extract_target_validation)"
if [ -z "$validation_block" ]; then
    printf 'FAIL: could not extract the AGENTDESK_DEPLOY_TARGET_SHA validation block from %s\n' "$DEPLOY_SH" >&2
    exit 1
fi

failures=0
fail_test() {
    printf 'FAIL: %s\n' "$1" >&2
    failures=$((failures + 1))
}

# --- fixtures: origin main A -> B -> C; leader and peer are clones -----------
ORIGIN="$TMP_ROOT/origin.git"
SEED="$TMP_ROOT/seed"
LEADER="$TMP_ROOT/leader"
PEER="$TMP_ROOT/peer"
git init --quiet --bare -b main "$ORIGIN"
git init --quiet -b main "$SEED"
for name in A B C; do
    printf '%s\n' "$name" >"$SEED/$name"
    git -C "$SEED" add "$name"
    git -C "$SEED" commit --quiet -m "$name"
done
SHA_C="$(git -C "$SEED" rev-parse HEAD)"
SHA_B="$(git -C "$SEED" rev-parse HEAD~1)"
SHA_A="$(git -C "$SEED" rev-parse HEAD~2)"
git -C "$SEED" push --quiet "$ORIGIN" main
git clone --quiet "$ORIGIN" "$LEADER"
git clone --quiet "$ORIGIN" "$PEER"
# A commit that exists on the leader but was never merged to origin/main.
git -C "$LEADER" checkout --quiet -b side "$SHA_B"
printf 'side\n' >"$LEADER/side"
git -C "$LEADER" add side
git -C "$LEADER" commit --quiet -m side
SHA_SIDE="$(git -C "$LEADER" rev-parse HEAD)"
git -C "$LEADER" checkout --quiet main

# shellcheck disable=SC2034  # Read by the production functions loaded through eval.
REPO="$LEADER"
# shellcheck disable=SC2034  # Read by the production functions loaded through eval.
DEPLOY_SSH_CONNECT_TIMEOUT=1
# shellcheck disable=SC2034  # Read by the production functions loaded through eval.
DEPLOY_PEER_INVOCATION=0

# gh stub: accepts only the exact CI Main query for DEPLOY_TARGET_SHA and answers it
# from GH_STUB_CONCLUSIONS (main runs of that commit); GH_STUB_FAIL=1 simulates a gh failure.
GH_CALLS_FILE="$TMP_ROOT/gh-calls"
GH_STUB_CONCLUSIONS="success"
GH_STUB_FAIL=0
# shellcheck disable=SC2329  # Invoked by the production function loaded through eval.
gh() {
    printf '%s\n' "$*" >>"$GH_CALLS_FILE"
    local expected=(run list --workflow ci-main.yml --commit "$DEPLOY_TARGET_SHA" --branch main
        --limit 20 --json conclusion --jq '.[].conclusion')
    if [ "$*" != "${expected[*]}" ]; then
        echo "gh stub: unexpected argv: $*" >&2
        return 1
    fi
    [ "$GH_STUB_FAIL" != "1" ] || { echo "gh: not authenticated" >&2; return 1; }
    printf '%s\n' "$GH_STUB_CONCLUSIONS"
}

leader_at() {
    git -C "$LEADER" checkout --quiet main
    git -C "$LEADER" reset --quiet --hard "$1"
}

# (label, expect rc 0|nonzero, expected output fragment, command...)
run_gate() {
    local label="$1" expect="$2" needle="$3"
    shift 3
    local rc=0 out
    out="$( ( "$@" ) 2>&1 )" || rc=$?
    if [ "$expect" = "0" ] && [ "$rc" -ne 0 ]; then
        fail_test "$label: expected pass, got rc=$rc: $out"
    elif [ "$expect" != "0" ] && [ "$rc" -eq 0 ]; then
        fail_test "$label: expected refusal, got pass: $out"
    elif [ -n "$needle" ] && ! grep -qF -- "$needle" <<<"$out"; then
        fail_test "$label: output lacks '$needle': $out"
    fi
}

# --- 1. malformed target values are refused up front ------------------------
for bad in "${SHA_B:0:12}" "$(printf '%s' "$SHA_B" | tr 'a-f' 'A-F')" "${SHA_B}0" "main" "g${SHA_B:1}"; do
    rc=0
    out="$(AGENTDESK_DEPLOY_TARGET_SHA="$bad" bash -c "$validation_block" 2>&1)" || rc=$?
    if [ "$rc" -ne 2 ] || ! grep -qF 'must be a full 40-character' <<<"$out"; then
        fail_test "malformed target '$bad' must exit 2 with a format error; got rc=$rc: $out"
    fi
done
for good in "" "$SHA_B"; do
    rc=0
    out="$(AGENTDESK_DEPLOY_TARGET_SHA="$good" bash -c "$validation_block" 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] || fail_test "target '$good' must pass format validation; got rc=$rc: $out"
done

# --- 2. local gates with a pinned target ------------------------------------
leader_at "$SHA_B"
DEPLOY_TARGET_SHA="$SHA_B"
run_gate "source identity: HEAD == target, ancestor of origin/main" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_source_identity
run_gate "remote freshness: HEAD == target behind origin/main" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_remote_freshness

grep -qF -- "--commit $SHA_B" "$GH_CALLS_FILE" \
    || fail_test "the CI Main query must name the pinned target commit; got: $(cat "$GH_CALLS_FILE" 2>/dev/null)"

# CI Main must have succeeded on the target; cancelled/failed/absent/unqueryable is refused.
GH_STUB_CONCLUSIONS="$(printf 'cancelled\nsuccess')"
run_gate "remote freshness: target with a successful re-run among cancelled ones" 0 "CI Main: success" \
    _check_repo_remote_freshness
for conclusions in "cancelled" "failure" "" "$(printf 'cancelled\nfailure')"; do
    GH_STUB_CONCLUSIONS="$conclusions"
    run_gate "remote freshness: target CI Main '${conclusions//$'\n'/,}' is not green" 1 "has no successful CI Main run" \
        _check_repo_remote_freshness
done
GH_STUB_RUNS="$TMP_ROOT/gh-runs"
cat >"$GH_STUB_RUNS" <<EOF
ci-main-build.yml $SHA_A main success
ci-main-build.yml $SHA_B main success
ci-main.yml $SHA_B main failure
ci-main.yml $SHA_B red/test success
ci-main-build.yml $SHA_C main success
ci-main.yml $SHA_C main success
EOF
candidate_gate() {
    # shellcheck disable=SC2329
    gh() {
        local workflow="" commit="" branch=""
        while [ "$#" -gt 0 ]; do
            case "$1" in
                --workflow) workflow="$2" ;;
                --commit) commit="$2" ;;
                --branch) branch="$2" ;;
            esac
            shift
        done
        awk -v w="$workflow" -v c="$commit" -v b="$branch" \
            '(w == "" || $1 == w) && $2 == c && (b == "" || $3 == b) { print $4 }' "$GH_STUB_RUNS"
    }
    _check_repo_remote_freshness
}
for candidate in "$SHA_A 1 has no successful CI Main run" "$SHA_B 1 has no successful CI Main run" \
    "$SHA_C 0 CI Main: success"; do
    read -r DEPLOY_TARGET_SHA expected_rc expected_text <<<"$candidate"
    leader_at "$DEPLOY_TARGET_SHA"
    run_gate "candidate $DEPLOY_TARGET_SHA with separate build and full runs" "$expected_rc" "$expected_text" \
        candidate_gate
done
leader_at "$SHA_B"
DEPLOY_TARGET_SHA="$SHA_B"
GH_STUB_CONCLUSIONS="success"
GH_STUB_FAIL=1
run_gate "remote freshness: CI Main status cannot be queried" 1 "could not query CI Main" \
    _check_repo_remote_freshness
GH_STUB_FAIL=0
GH_STUB_CONCLUSIONS="failure"
rm -f "$GH_CALLS_FILE"
DEPLOY_PEER_INVOCATION=1
run_gate "remote freshness on a peer: the leader already vetted CI" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_remote_freshness
# shellcheck disable=SC2034  # Read by the production functions loaded through eval.
DEPLOY_PEER_INVOCATION=0
[ ! -s "$GH_CALLS_FILE" ] || fail_test "a peer invocation must not re-query CI Main"
GH_STUB_CONCLUSIONS="success"

DEPLOY_TARGET_SHA="$SHA_A"
run_gate "source identity: HEAD is not the target" 1 "does not match AGENTDESK_DEPLOY_TARGET_SHA" \
    _check_repo_source_identity
run_gate "remote freshness: HEAD is not the target" 1 "does not match AGENTDESK_DEPLOY_TARGET_SHA" \
    _check_repo_remote_freshness

leader_at "$SHA_SIDE"
DEPLOY_TARGET_SHA="$SHA_SIDE"
run_gate "source identity: target is not an ancestor of origin/main" 1 "is not an ancestor of origin/main" \
    _check_repo_source_identity
run_gate "remote freshness: target is not an ancestor of origin/main" 1 "is not an ancestor of origin/main" \
    _check_repo_remote_freshness

# --- 2b. freshness escape hatches keep the pin; only the CI query is skipped --
rc=0
out="$(AGENTDESK_DEPLOY_TARGET_SHA="$SHA_B" AGENTDESK_DEPLOY_BINARY=/tmp/prebuilt bash -c "$validation_block" 2>&1)" || rc=$?
if [ "$rc" -ne 2 ] || ! grep -qF 'cannot be combined with AGENTDESK_DEPLOY_BINARY' <<<"$out"; then
    fail_test "a pinned target with a prebuilt binary must exit 2; got rc=$rc: $out"
fi
rc=0
out="$(AGENTDESK_DEPLOY_BINARY=/tmp/prebuilt bash -c "$validation_block" 2>&1)" || rc=$?
[ "$rc" -eq 0 ] || fail_test "a prebuilt binary without a target must pass validation; got rc=$rc: $out"

leader_at "$SHA_C"
DEPLOY_TARGET_SHA="$SHA_B"
for hatch in AGENTDESK_DEPLOY_SKIP_FRESHNESS AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS; do
    export "$hatch=1"
    run_gate "$hatch: HEAD is not the target" 1 "does not match AGENTDESK_DEPLOY_TARGET_SHA" \
        _check_repo_source_identity
    unset "$hatch"
done
leader_at "$SHA_SIDE"
DEPLOY_TARGET_SHA="$SHA_SIDE"
export AGENTDESK_DEPLOY_SKIP_FRESHNESS=1
run_gate "SKIP_FRESHNESS: target is not an ancestor of origin/main" 1 "is not an ancestor of origin/main" \
    _check_repo_source_identity
leader_at "$SHA_B"
DEPLOY_TARGET_SHA="$SHA_B"
GH_STUB_CONCLUSIONS="failure"
rm -f "$GH_CALLS_FILE"
run_gate "SKIP_FRESHNESS: pinned HEAD passes without CI" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_source_identity
run_gate "SKIP_FRESHNESS: remote freshness is skipped" 0 "" _check_repo_remote_freshness
unset AGENTDESK_DEPLOY_SKIP_FRESHNESS
[ ! -s "$GH_CALLS_FILE" ] || fail_test "a freshness escape hatch skips only the CI Main query; gh was called"
GH_STUB_CONCLUSIONS="success"

# --- 3. no target: the origin/main tip rule is unchanged ---------------------
DEPLOY_TARGET_SHA=""
leader_at "$SHA_B"
run_gate "default source identity: HEAD behind origin/main" 1 "does not match origin/main" \
    _check_repo_source_identity
run_gate "default remote freshness: HEAD behind origin/main" 1 "is behind origin/main by 1 commit(s)" \
    _check_repo_remote_freshness
leader_at "$SHA_C"
run_gate "default source identity: HEAD == origin/main" 0 "" _check_repo_source_identity
run_gate "default remote freshness: HEAD == origin/main" 0 "" _check_repo_remote_freshness
rm -f "$GH_CALLS_FILE"
leader_at "$SHA_B"
run_gate "default remote freshness never queries CI" 1 "" _check_repo_remote_freshness
[ ! -s "$GH_CALLS_FILE" ] || fail_test "an unset target must not query CI Main"
# Legacy escape hatches and branch rules behave as before when no target is set.
export AGENTDESK_DEPLOY_SKIP_FRESHNESS=1
run_gate "default SKIP_FRESHNESS: stale HEAD passes source identity" 0 "" _check_repo_source_identity
run_gate "default SKIP_FRESHNESS: stale HEAD passes remote freshness" 0 "" _check_repo_remote_freshness
unset AGENTDESK_DEPLOY_SKIP_FRESHNESS
export AGENTDESK_DEPLOY_BINARY=/tmp/prebuilt
run_gate "default prebuilt binary: stale HEAD passes source identity" 0 "" _check_repo_source_identity
unset AGENTDESK_DEPLOY_BINARY
git -C "$LEADER" checkout --quiet side
run_gate "default: non-main branch is refused" 1 "Refusing release deploy from non-main branch: side" \
    _check_repo_source_identity
export AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1
run_gate "default ALLOW_NON_MAIN: non-main branch passes" 0 "" _check_repo_source_identity
unset AGENTDESK_DEPLOY_ALLOW_NON_MAIN
git -C "$LEADER" checkout --quiet main

TRACKING_REF=refs/remotes/origin/main
git -C "$LEADER" update-ref "$TRACKING_REF" "$SHA_B"
: >"$LEADER/.git/$TRACKING_REF.lock"
leader_at "$SHA_C"
for DEPLOY_TARGET_SHA in "" "$SHA_C"; do
    run_gate "locked tracking ref, target '${DEPLOY_TARGET_SHA}': source identity" 0 "origin/main=${SHA_C:0:12}" \
        _check_repo_source_identity
    run_gate "locked tracking ref, target '${DEPLOY_TARGET_SHA}': remote freshness" 0 "" \
        _check_repo_remote_freshness
done
DEPLOY_TARGET_SHA=""
leader_at "$SHA_B"
run_gate "locked tracking ref: stale HEAD fails source identity" 1 "does not match origin/main" \
    _check_repo_source_identity
run_gate "locked tracking ref: stale HEAD fails remote freshness" 1 "is behind origin/main by 1 commit(s)" \
    _check_repo_remote_freshness
export AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1
run_gate "SKIP_REMOTE_FRESHNESS: source identity reads the tracking ref" 0 "origin/main=${SHA_B:0:12}" \
    _check_repo_source_identity
unset AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS
rm -f "$LEADER/.git/$TRACKING_REF.lock"
leader_at "$SHA_C"
run_gate "unlocked tracking ref: source identity" 0 "" _check_repo_source_identity
run_gate "unlocked tracking ref: remote freshness" 0 "" _check_repo_remote_freshness
[ "$(git -C "$LEADER" rev-parse "$TRACKING_REF")" = "$SHA_B" ] \
    || fail_test "deploy freshness checks must not move $TRACKING_REF"
git -C "$LEADER" update-ref "$TRACKING_REF" "$SHA_C"

# --- 4. the target reaches peers ---------------------------------------------
DEPLOY_PEER_ENV_CHECK="$(AGENTDESK_DEPLOY_TARGET_SHA="$SHA_B" _deploy_peer_env_prelude)"
case "$DEPLOY_PEER_ENV_CHECK" in
    *"AGENTDESK_DEPLOY_TARGET_SHA=$SHA_B"*) : ;;
    *) fail_test "peer env prelude must forward AGENTDESK_DEPLOY_TARGET_SHA; got '$DEPLOY_PEER_ENV_CHECK'" ;;
esac
DEPLOY_PEER_ENV_CHECK="$(_deploy_peer_env_prelude)"
case "$DEPLOY_PEER_ENV_CHECK" in
    *AGENTDESK_DEPLOY_TARGET_SHA*) fail_test "an unset target must not appear in the peer prelude; got '$DEPLOY_PEER_ENV_CHECK'" ;;
esac
if ! grep -qF "export AGENTDESK_DEPLOY_TARGET_SHA=" "${DEPLOY_SH%/*}/lib/deploy_lock.sh"; then
    fail_test "the detached helper must export AGENTDESK_DEPLOY_TARGET_SHA so the relaunched deploy keeps the pin"
fi

# --- 5. peer pre-sync ---------------------------------------------------------
# ssh stub: the first call (pre-sync) runs locally against the peer clone; every
# later call fails so _deploy_to_one_peer stops before any deploy is launched.
SSH_CALLS_FILE="$TMP_ROOT/ssh-calls"
PRESYNC_CMD_FILE="$TMP_ROOT/presync-cmd"
# shellcheck disable=SC2329  # Invoked by the production function loaded through eval.
ssh() {
    local calls remote
    calls="$(cat "$SSH_CALLS_FILE" 2>/dev/null || echo 0)"
    echo $((calls + 1)) >"$SSH_CALLS_FILE"
    [ "$calls" -eq 0 ] || return 1
    remote="${*: -1}"
    remote="${remote#bash -lc }"
    eval "printf '%s' $remote" >"$PRESYNC_CMD_FILE"
    bash -c "$(cat "$PRESYNC_CMD_FILE")"
}
export AGENTDESK_PEER_REPO_DIR="$PEER"
git -C "$PEER" update-ref "$TRACKING_REF" "$SHA_A"
: >"$PEER/.git/$TRACKING_REF.lock"

peer_at() {
    git -C "$PEER" checkout --quiet main
    git -C "$PEER" reset --quiet --hard "$1"
}

# (label, expect presync ok|refused, output fragment)
run_peer() {
    local label="$1" expect="$2" needle="$3" out rc=0
    rm -f "$SSH_CALLS_FILE" "$PRESYNC_CMD_FILE"
    out="$(_deploy_to_one_peer peer-stub 2>&1)" || rc=$?
    [ "$rc" -ne 0 ] || fail_test "$label: the ssh stub fails after pre-sync, so the peer leg must not succeed: $out"
    if [ "$expect" = "ok" ] && grep -qF "Pre-sync failed" <<<"$out"; then
        fail_test "$label: expected the pre-sync to pass: $out"
    elif [ "$expect" = "refused" ] && ! grep -qF "Pre-sync failed" <<<"$out"; then
        fail_test "$label: expected the pre-sync to be refused: $out"
    fi
    if [ -n "$needle" ] && ! grep -qF -- "$needle" <<<"$out"; then
        fail_test "$label: output lacks '$needle': $out"
    fi
}

leader_at "$SHA_B"
DEPLOY_TARGET_SHA="$SHA_B"
peer_at "$SHA_A"
REPO="$PEER" DEPLOY_TARGET_SHA="$SHA_A" DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 \
    run_gate "peer source identity refuses missing pre-sync proof" 1 "is not an ancestor of origin/main" \
    _check_repo_source_identity
unset AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK
run_peer "older target cannot promise an install-only peer" refused "DEPLOY_FAILED_PEER"

export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=1
peer_at "$SHA_A"
run_peer "peer behind the target fast-forwards to it" ok ""
[ "$(git -C "$PEER" rev-parse HEAD)" = "$SHA_B" ] \
    || fail_test "peer must stop at the target $SHA_B, not the origin/main tip; got $(git -C "$PEER" rev-parse HEAD)"
[ "$(git -C "$PEER" rev-parse "$TRACKING_REF")" = "$SHA_A" ] || fail_test "pinned pre-sync moved the tracking ref"
peer_at "$SHA_B"
REPO="$PEER" DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 \
    run_gate "peer source identity uses pre-sync instead of stale tracking ref" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_source_identity
REPO="$PEER" DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_SKIP_FRESHNESS=1 \
    run_gate "SKIP_FRESHNESS: peer source identity uses pre-sync instead of stale tracking ref" 0 "Deploy target pinned: $SHA_B" \
    _check_repo_source_identity
peer_side="$(git -C "$PEER" commit-tree "$SHA_B^{tree}" -p "$SHA_B" -m 'unmerged peer fixture')"
peer_at "$peer_side"
REPO="$PEER" DEPLOY_TARGET_SHA="$peer_side" DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 \
    run_gate "peer source identity refuses unmerged target" 1 "is not an ancestor of origin/main" \
    _check_repo_source_identity

peer_at "$SHA_B"
run_peer "peer already at the target" ok ""
[ "$(git -C "$PEER" rev-parse HEAD)" = "$SHA_B" ] || fail_test "a peer at the target must stay there"

peer_at "$SHA_C"
run_peer "peer main already ahead of the target" refused "refusing to rewind"
[ "$(git -C "$PEER" rev-parse HEAD)" = "$SHA_C" ] \
    || fail_test "a peer ahead of the target must never be rewound; got $(git -C "$PEER" rev-parse HEAD)"

leader_at "$SHA_C"
peer_at "$SHA_A"
rm -f "$SSH_CALLS_FILE"
rc=0
out="$(_deploy_to_one_peer peer-stub 2>&1)" || rc=$?
if [ "$rc" -eq 0 ] || ! grep -qF "is not AGENTDESK_DEPLOY_TARGET_SHA" <<<"$out"; then
    fail_test "a leader HEAD that is not the target must refuse the peer leg; got rc=$rc: $out"
fi
[ ! -s "$SSH_CALLS_FILE" ] || fail_test "a leader/target mismatch must be refused before any ssh call"

# With fallback enabled and no target, the pre-sync command still advances to the tip.
# shellcheck disable=SC2034  # Read by the production functions loaded through eval.
DEPLOY_TARGET_SHA=""
leader_at "$SHA_C"
peer_at "$SHA_A"
run_peer "default pre-sync advances to origin/main" ok ""
[ "$(git -C "$PEER" rev-parse HEAD)" = "$SHA_C" ] || fail_test "default pre-sync must fast-forward the peer to origin/main"
[ "$(git -C "$PEER" rev-parse "$TRACKING_REF")" = "$SHA_A" ] || fail_test "default pre-sync moved the tracking ref"
REPO="$PEER" DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 \
    run_gate "floating peer source identity uses pre-sync" 0 "origin/main=${SHA_C:0:12}" \
    _check_repo_source_identity
rm -f "$PEER/.git/$TRACKING_REF.lock"

# --- 6. runtime guide deployment through the release CLI ---------------------
check_runtime_guide_deploy() (
    local template templates=(
        prompts/proactive-memory-guidance.md
        prompts/peer-agent-directory.md
        prompts/base-discord.md
        prompts/context-compression.md
        prompts/shared-agent-rules-index.md
        prompts/adk-api-usage.md
        prompts/review-rules.md
        prompts/lite-channel-rules.md
        prompts/shared-agent-rules.md
        prompts/channel-role-binding.md
        prompts/longterm-memory.md
        prompts/secretary-delegation.md
    )
    local tool=prompts/tool-output-efficiency.md tool_source
    local guide=prompts/agentdesk-runtime-guide.md leader_root="$TMP_ROOT/leader release"
    local peer_root="$TMP_ROOT/peer release" label target peer_source source root out rc expected_sha allow_dirty guide_only
    export GUIDE_PEER_ROOT="$peer_root" GUIDE_PEER_REPO="$PEER" GH_CALLS_FILE
    export GUIDE_BUILD_CALLS="$TMP_ROOT/build-calls" GUIDE_RESTART_CALLS="$TMP_ROOT/restart-calls"
    export GH_STUB_CONCLUSIONS=failure GH_STUB_FAIL=0
    export AGENTDESK_DEPLOY_NO_DETACH=1 AGENTDESK_DEPLOY_ALL_NODES=1 AGENTDESK_DEPLOY_TEST_MODE=0
    export AGENTDESK_ROOT_DIR="$leader_root" AGENTDESK_REPO_DIR="$LEADER"
    unset TMUX AGENTDESK_PEER_REPO_DIR AGENTDESK_DEPLOY_LOCK_HELD AGENTDESK_DEPLOY_LOCK_FILE \
        AGENTDESK_DEPLOY_PEER_INVOCATION
    mkdir -p "$LEADER/skills" "$SEED/prompts"
    ln -s "$(dirname "$DEPLOY_SH")" "$PEER/scripts"
    printf 'old guide\n' >"$SEED/$guide"
    printf 'old tool guidance\n' >"$SEED/$tool"
    for template in "${templates[@]}"; do
        printf 'old\n' >"$SEED/$template"
    done
    git -C "$SEED" add -- prompts
    git -C "$SEED" commit --quiet -m 'previous guide'
    local source_sha guide_sha mixed_sha deleted_sha linked_sha guide_after_code_sha
    source_sha="$(git -C "$SEED" rev-parse HEAD)"
    printf 'guide from the commit\n\nKorean example: 예시' >"$SEED/$guide"
    for template in "${templates[@]}"; do
        printf 'committed %s\n' "$template" >"$SEED/$template"
    done
    git -C "$SEED" add -- "$guide" "${templates[@]}"
    git -C "$SEED" commit --quiet -m guide
    tool_source="$(git -C "$SEED" rev-parse HEAD)"
    printf 'new tool guidance\n' >"$SEED/$tool"
    git -C "$SEED" add -- "$tool"
    git -C "$SEED" commit --quiet -m 'tool guidance'
    guide_sha="$(git -C "$SEED" rev-parse HEAD)"
    expected_sha="$(git -C "$SEED" cat-file blob "$guide_sha:$guide" | shasum -a 256 | awk '{print $1}')"
    git -C "$SEED" rm --quiet "$guide"
    git -C "$SEED" commit --quiet -m deleted
    deleted_sha="$(git -C "$SEED" rev-parse HEAD)"
    mkdir -p "$SEED/prompts"
    ln -s ../code "$SEED/$guide"
    git -C "$SEED" add -- "$guide"
    git -C "$SEED" commit --quiet -m linked
    linked_sha="$(git -C "$SEED" rev-parse HEAD)"
    rm "$SEED/$guide"
    printf 'intermediate guide\n' >"$SEED/$guide"
    printf 'code\n' >"$SEED/code"
    mkdir -p "$SEED/scripts"
    printf 'pinned updater\n' >"$SEED/scripts/wsl-follow-release.sh"
    for template in "${templates[@]}"; do
        printf 'pinned %s\n' "$template" >"$SEED/$template"
    done
    git -C "$SEED" add -- code "$guide" "${templates[@]}" scripts/wsl-follow-release.sh
    git -C "$SEED" commit --quiet -m mixed
    mixed_sha="$(git -C "$SEED" rev-parse HEAD)"
    # The workflow sees a guide-only push, but a release at source_sha is still missing code.
    for template in "$guide" "${templates[@]}"; do
        git -C "$SEED" cat-file blob "$guide_sha:$template" >"$SEED/$template"
    done
    git -C "$SEED" commit --quiet -am 'guide only after undeployed code'
    guide_after_code_sha="$(git -C "$SEED" rev-parse HEAD)"
    git -C "$SEED" push --quiet "$ORIGIN" main
    git -C "$LEADER" fetch --quiet origin main
    for root in "$LEADER" "$PEER"; do
        git -C "$root" update-ref "$TRACKING_REF" "$SHA_C"
        : >"$root/.git/$TRACKING_REF.lock"
    done

    # Use the peer's own root and checkout via its SSH environment.
    ssh() {
        [ "$3" = peer-stub ] || return 255
        if [ "$GUIDE_PEER_DROP_REPLY" = 1 ]; then
            AGENTDESK_ROOT_DIR="$GUIDE_PEER_ROOT" AGENTDESK_REPO_DIR="$GUIDE_PEER_REPO" bash -c "$4" >/dev/null 2>&1 || return "$?"
            return 255
        fi
        AGENTDESK_ROOT_DIR="$GUIDE_PEER_ROOT" AGENTDESK_REPO_DIR="$GUIDE_PEER_REPO" bash -c "$4"
    }
    cargo() { printf '%s\n' "$*" >>"$GUIDE_BUILD_CALLS"; return 97; }
    launchctl() { printf '%s\n' "$*" >>"$GUIDE_RESTART_CALLS"; return 97; }
    curl() { return 7; }
    tmux() {
        [ "$1" = new-session ] || return 97
        env -u AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY bash "${*: -1}" || true
    }
    export -f ssh gh cargo launchctl curl tmux

    darwin_guide_cli() (
        unset AGENTDESK_DEPLOY_DETACHED AGENTDESK_DEPLOY_NO_DETACH
        uname() { echo Darwin; }
        nohup() { return 97; }
        export -f uname nohup
        AGENTDESK_DEPLOY_LOG="$TMP_ROOT/darwin-detach.log" "$DEPLOY_SH" 2>&1
    )

    check_templates() {
        local path
        for path in "${templates[@]}"; do
            git -C "$SEED" cat-file blob "$1:$path" | cmp -s - "$2/$path" \
                || fail_test "$label: $path on $2 differs from $1"
        done
    }

    for label in guide-only tool-only mixed force-full peer-mixed unverified unknown-source deleted linked peer-failure same-sha-retry workflow-mixed darwin-guide darwin-incompatible; do
        target="$guide_sha"
        peer_source="$source_sha"
        allow_dirty=0
        guide_only=0
        export GUIDE_PEER_DROP_REPLY=0 AGENTDESK_DEPLOY_FORCE_FULL=0
        case "$label" in
            guide-only) guide_only=1; peer_source="$SHA_C" ;;
            tool-only) guide_only=1; peer_source="$tool_source" ;;
            mixed) target="$mixed_sha" ;;
            workflow-mixed|darwin-incompatible) guide_only=1; target="$guide_after_code_sha" ;;
            force-full) AGENTDESK_DEPLOY_FORCE_FULL=1 ;;
            peer-mixed) peer_source="$SHA_B" ;;
            unknown-source) peer_source=0000000000000000000000000000000000000000 ;;
            deleted) target="$deleted_sha" ;;
            linked) target="$linked_sha" ;;
            peer-failure) GUIDE_PEER_DROP_REPLY=1 ;;
        esac
        leader_at "$target"
        if [ "$label" = guide-only ]; then
            allow_dirty=1
            printf 'uncommitted bytes\n' >"$LEADER/$guide"
        fi
        rm -f "$GH_CALLS_FILE" "$GUIDE_BUILD_CALLS" "$GUIDE_RESTART_CALLS"
        if [ "$label" != same-sha-retry ]; then
            for root in "$leader_root" "$peer_root"; do
                mkdir -p "$root"/{bin,config,prompts,runtime}
                printf 'peer-stub\n' >"$root/config/deploy-peers.txt"
                printf 'override\n' >"$root/config/${guide##*/}"
                printf 'old guide\n' >"$root/$guide"
                printf 'tool override\n' >"$root/config/${tool##*/}"
                printf 'old tool guidance\n' >"$root/$tool"
                for template in "${templates[@]}"; do
                    printf 'override\n' >"$root/config/${template##*/}"
                    printf 'old\n' >"$root/$template"
                done
                printf 'last binary deploy\n' >"$root/runtime/release-source.json"
                printf 'binary\n' >"$root/bin/agentdesk"
                source="$source_sha"
                [ "$label" != tool-only ] || source="$tool_source"
                [ "$root" != "$peer_root" ] || source="$peer_source"
                python3 "$REPO_ROOT/scripts/release_source.py" seal "$root/bin/agentdesk" "$source" test-target
                cp "$root/bin/agentdesk.source.json" "$root/source.before"
            done
        fi
        if [ "$label" = unverified ]; then
            printf 'mismatched binary\n' >"$peer_root/bin/agentdesk"
        fi
        rc=0
        if [ "$label" = workflow-mixed ]; then
            TMUX=stub AGENTDESK_REPORT_CHANNEL_ID=test AGENTDESK_REPORT_PROVIDER=test \
                AGENTDESK_DEPLOY_DELAY_SECS=0 AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=1 \
                AGENTDESK_DEPLOY_TARGET_SHA="$target" "$DEPLOY_SH" >"$TMP_ROOT/detach-out" 2>&1
            out="$(cat "$leader_root/runtime/self_hosted_deploy/"*.log)"
            grep -qF 'Guide-only target is incompatible' <<<"$out" \
                || fail_test "$label: the detached child lost guide-only mode: $out"
            grep -qF 'applied by a regular deployment' <<<"$out" \
                || fail_test "$label: expected the guide to wait for a regular deployment: $out"
            grep -qF 'DEPLOY FAILED' <<<"$out" \
                || fail_test "$label: expected a failed detached child: $out"
            rc=1
        elif [[ "$label" == darwin-* ]]; then
            out="$(AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=1 AGENTDESK_DEPLOY_TARGET_SHA="$target" darwin_guide_cli)" || rc=$?
            [[ "$out" != *'[detach]'* ]] || fail_test "$label: guide CLI detached: $out"
        else
            out="$(AGENTDESK_DEPLOY_TARGET_SHA="$target" AGENTDESK_DEPLOY_ALLOW_DIRTY="$allow_dirty" \
                AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY="$guide_only" "$DEPLOY_SH" 2>&1)" || rc=$?
        fi
        case "$label" in
            guide-only|tool-only|same-sha-retry|darwin-guide)
                [ "$rc" -eq 0 ] && grep -qxF '═══ Deploy Complete ═══' <<<"$out" \
                    || fail_test "$label: expected release CLI success; rc=$rc: $out"
                [ ! -s "$GH_CALLS_FILE" ] || fail_test "$label: queried CI Main"
                for root in "$leader_root" "$peer_root"; do
                    [ "$(shasum -a 256 "$root/$guide" | awk '{print $1}')" = "$expected_sha" ] \
                        || fail_test "$label: $root guide does not match the commit hash"
                    grep -qxF 'new tool guidance' "$root/$tool" || fail_test "$label: tool template missing on $root"
                    check_templates "$target" "$root"
                done ;;
            *)
                [ "$rc" -ne 0 ] && ! grep -qxF '═══ Deploy Complete ═══' <<<"$out" \
                    || fail_test "$label: unexpectedly succeeded; rc=$rc: $out"
                if [ "$label" = peer-failure ]; then
                    [[ "$out" == *peer-stub*"$target"* ]] && [ ! -s "$GH_CALLS_FILE" ] \
                        || fail_test "$label: expected the failed peer and retry SHA without CI: $out"
                    check_templates "$target" "$peer_root"
                    grep -qxF 'old guide' "$leader_root/$guide" \
                        || fail_test "$label: changed the local guide without a peer verdict"
                    [ "$(shasum -a 256 "$peer_root/$guide" | awk '{print $1}')" = "$expected_sha" ] \
                        || fail_test "$label: did not reproduce the lost reply after peer installation"
                elif [ "$label" = darwin-incompatible ]; then
                    [[ "$rc" = 1 && "$out" == *'Guide-only target is incompatible'* ]] && [ ! -s "$GH_CALLS_FILE" ] \
                        || fail_test "$label: expected synchronous leader refusal; rc=$rc: $out"
                    local peer_rc=0 peer_out
                    peer_out="$(AGENTDESK_ROOT_DIR="$peer_root" AGENTDESK_REPO_DIR="$PEER" \
                        AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=0 AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET="$target" darwin_guide_cli)" || peer_rc=$?
                    [[ "$peer_rc" = 3 && "$peer_out" == *'incompatible with the deployed peer binary'* ]] \
                        || fail_test "$label: expected synchronous peer refusal; rc=$peer_rc: $peer_out"
                elif [ "$label" = workflow-mixed ]; then
                    [ ! -s "$GH_CALLS_FILE" ] || fail_test "$label: entered the binary path"
                else
                    grep -qF -- "--commit $target" "$GH_CALLS_FILE" \
                        || fail_test "$label: expected the existing CI Main gate: $out"
                fi
                if [ "$label" != peer-failure ]; then
                    for root in "$leader_root" "$peer_root"; do
                        grep -qxF 'old guide' "$root/$guide" || fail_test "$label: changed the guide on $root"
                    done
                fi ;;
        esac
        [ ! -s "$GUIDE_BUILD_CALLS" ] && [ ! -s "$GUIDE_RESTART_CALLS" ] \
            || fail_test "$label: build or restart invoked"
        for root in "$leader_root" "$peer_root"; do
            for template in "${templates[@]}"; do
                grep -qxF override "$root/config/${template##*/}" || fail_test "$label: changed override for $template"
                if [ "$rc" -ne 0 ] && { [ "$label" != peer-failure ] || [ "$root" = "$leader_root" ]; }; then
                    grep -qxF old "$root/$template" || fail_test "$label: changed $template on $root"
                fi
            done
            grep -qxF override "$root/config/${guide##*/}" \
                && grep -qxF 'tool override' "$root/config/${tool##*/}" \
                && grep -qxF 'last binary deploy' "$root/runtime/release-source.json" \
                && cmp -s "$root/source.before" "$root/bin/agentdesk.source.json" \
                || fail_test "$label: changed the local override or release provenance on $root"
        done
    done

    # Replay regular activation after the workflow refused to sync onto A.
    # Stub binary activation and SSH transport while executing the release
    # guide publisher, cluster completion, and the peer guide CLI.
    local SCRIPT_DIR="${DEPLOY_SH%/*}" ADK_REL="$leader_root"
    # shellcheck disable=SC2034  # Read by the sourced deployment helpers.
    local DEPLOY_TARGET_SHA="$mixed_sha" DEPLOY_TEST_MODE=0 DEPLOY_ALL_NODES=1
    # shellcheck disable=SC2034  # Read by the sourced deployment helpers.
    local STAGED_SOURCE_ID="$mixed_sha test-target" SCHEMA_PEERS_FIRST_STATE=""
    # shellcheck disable=SC2034  # Read by the production completion block loaded through eval.
    local completion DEPLOY_RUN_STARTED="$SECONDS" pinned_guide_sha
    completion="$(awk '
        /^_finish_cluster_stage / { printing = 1 }
        printing { print }
        printing && /^echo "═══ Deploy Complete ═══"$/ { exit }
    ' "$DEPLOY_SH")"
    [ -n "$completion" ] || fail_test "regular deploy completion boundary missing"
    . "$SCRIPT_DIR/lib/deploy_runtime_guide.sh"
    [ "${RUNTIME_GUIDE_PATHS[*]}" = "$guide $tool ${templates[*]}" ] || fail_test "unexpected runtime template paths"

    activate_release_fixture() (
        local ADK_REL="$1"
        printf 'regular %s\n' "$ADK_REL" >>"$GUIDE_RESTART_CALLS"
        printf 'new binary\n' >"$ADK_REL/bin/agentdesk"
        python3 "$SCRIPT_DIR/release_source.py" seal "$ADK_REL/bin/agentdesk" "$DEPLOY_TARGET_SHA" test-target
        _prepare_release_runtime_guide
        _publish_release_runtime_guide
    )
    _finish_cluster_stage() { activate_release_fixture "$peer_root"; }
    _run_post_deploy_smoke_stage() { :; }
    _resolve_deploy_peers() { printf '%s\n' peer-stub; }

    leader_at "$mixed_sha"
    export GH_STUB_CONCLUSIONS=success
    pinned_guide_sha="$(git -C "$SEED" cat-file blob "$mixed_sha:$guide" | shasum -a 256 | awk '{print $1}')"
    label=pinned-release-with-unreachable-origin
    rm -f "$GH_CALLS_FILE" "$GUIDE_RESTART_CALLS"
    rc=0
    out="$(
        _check_repo_remote_freshness
        activate_release_fixture "$leader_root"
        _refresh_runtime_guide_main() { echo "fixture: final fetch failed" >&2; return 1; }
        eval "$completion" 2>&1
    )" || rc=$?
    [ "$rc" -eq 0 ] && grep -qxF '═══ Deploy Complete ═══' <<<"$out" \
        || fail_test "$label: regular deploy failed: $out"
    [[ "$(cat "$GH_CALLS_FILE")" == "run list --workflow ci-main.yml --commit $mixed_sha "* ]] \
        && [ "$(wc -l <"$GH_CALLS_FILE")" -eq 1 ] \
        || fail_test "$label: expected only the pinned binary's CI Main query"
    [ "$(cat "$GUIDE_RESTART_CALLS")" = "$(printf 'regular %s\n' "$leader_root" "$peer_root")" ] \
        && [ ! -s "$GUIDE_BUILD_CALLS" ] || fail_test "$label: extra restart or build"
    for root in "$leader_root" "$peer_root"; do
        [ "$(shasum -a 256 "$root/$guide" | awk '{print $1}')" = "$pinned_guide_sha" ] \
            || fail_test "$label: $root guide has the wrong hash: $out"
        check_templates "$mixed_sha" "$root"
        grep -qxF 'pinned updater' "$root/scripts/wsl-follow-release.sh" \
            || fail_test "$label: $root updater does not match the binary"
    done

    label=next-deploy-syncs-guide
    leader_at "$guide_after_code_sha"
    rm -f "$GH_CALLS_FILE" "$GUIDE_RESTART_CALLS"
    rc=0
    out="$(AGENTDESK_DEPLOY_TARGET_SHA="$guide_after_code_sha" "$DEPLOY_SH" 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && grep -qxF '═══ Deploy Complete ═══' <<<"$out" \
        || fail_test "$label: expected release CLI success; rc=$rc: $out"
    [ ! -s "$GH_CALLS_FILE" ] && [ ! -s "$GUIDE_RESTART_CALLS" ] && [ ! -s "$GUIDE_BUILD_CALLS" ] \
        || fail_test "$label: CI query, restart or build invoked"
    for root in "$leader_root" "$peer_root"; do
        [ "$(shasum -a 256 "$root/$guide" | awk '{print $1}')" = "$expected_sha" ] \
            || fail_test "$label: $root guide does not match the commit hash"
        check_templates "$guide_after_code_sha" "$root"
    done
    label=floating-guide-with-locked-tracking-ref
    rc=0
    out="$(AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=1 AGENTDESK_DEPLOY_TARGET_SHA="" "$DEPLOY_SH" 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && grep -qxF '═══ Deploy Complete ═══' <<<"$out" \
        || fail_test "$label: expected release CLI success; rc=$rc: $out"
    [ ! -s "$GH_CALLS_FILE" ] && [ ! -s "$GUIDE_RESTART_CALLS" ] && [ ! -s "$GUIDE_BUILD_CALLS" ] \
        || fail_test "$label: CI query, restart or build invoked"
    label=operator-guide-on-peer
    printf 'custom guide\n' >"$peer_root/$guide"
    printf 'old tool guidance\n' >"$leader_root/$tool"
    rc=0
    out="$(AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=1 AGENTDESK_DEPLOY_TARGET_SHA="" "$DEPLOY_SH" 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && grep -qF "Preserved operator asset: $guide" <<<"$out" \
        && grep -qxF 'custom guide' "$peer_root/$guide" && grep -qxF 'new tool guidance' "$leader_root/$tool" \
        && [[ "$out" != *'Retry with'* ]] || fail_test "$label: $out"

    label=broken-ledger-after-health
    printf 'broken' >"$peer_root/runtime/install-assets.json"
    rc=0
    out="$(activate_release_fixture "$peer_root" 2>&1)" || rc=$?
    [ "$rc" -eq 0 ] && grep -qF 'Could not install release assets' <<<"$out" \
        && grep -qxF 'broken' "$peer_root/runtime/install-assets.json" || fail_test "$label: $out"
    for root in "$LEADER" "$PEER"; do
        [ "$(git -C "$root" rev-parse "$TRACKING_REF")" = "$SHA_C" ] || fail_test "guide moved tracking ref in $root"
        rm -f "$root/.git/$TRACKING_REF.lock"
    done
    [ "$failures" -eq 0 ]
)
check_runtime_guide_deploy

if [ "$failures" -ne 0 ]; then
    printf '%s\n' "test_deploy_target_sha_6200: $failures assertion(s) failed" >&2
    exit 1
fi

printf '%s\n' "test_deploy_target_sha_6200: all assertions passed"
