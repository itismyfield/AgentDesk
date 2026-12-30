#!/usr/bin/env bash
set -euo pipefail

SOURCE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-acp-agents.XXXXXX")"
trap 'rm -r "$WORK"' EXIT

. "$SOURCE_ROOT/scripts/lib/deploy_source.sh"
. "$SOURCE_ROOT/scripts/lib/deploy_assets.sh"
REPO="$SOURCE_ROOT"
ADK_REL="$WORK/release"
LINK="$ADK_REL/acp-agents/node_modules"

fail() {
    echo "FAIL: $1" >&2
    exit 1
}

pinned_adapters_initialize_without_replacing_last_good_install() {
    _stage_release_acp_agents || fail "the pinned adapters did not initialize"
    [ ! -e "$LINK" ] || fail "adapters were linked before the release was activated"
    _link_release_acp_agents
    local good entry
    good="$(readlink "$LINK")"
    for entry in claude-agent-acp codex-acp; do
        [ -x "$LINK/.bin/$entry" ] || fail "$entry is not where the release looks for it"
    done

    REPO="$WORK/next"
    mkdir -p "$REPO/sidecars"
    cp -R "$SOURCE_ROOT/sidecars/acp-agents" "$REPO/sidecars/acp-agents"
    echo >>"$REPO/sidecars/acp-agents/package-lock.json"
    npm() {
        mkdir -p node_modules/.bin
        cp "$(command -v false)" node_modules/.bin/claude-agent-acp
    }
    if (set -e; _stage_release_acp_agents) 2>/dev/null; then
        fail "a set that cannot initialize was accepted"
    fi
    [ "$(readlink "$LINK")" = "$good" ] || fail "a failed install replaced the last good one"
    "$REPO/sidecars/acp-agents/verify.mjs" "${good%/node_modules}" || fail "the last good set broke"
    [ "$(ls "$ADK_REL/acp-agents/sets" | wc -l)" -eq 1 ] || fail "a failed install left files behind"
    REPO="$SOURCE_ROOT"
    mv "$LINK/.bin/codex-acp" "$WORK/broken"
    if _stage_release_acp_agents 2>/dev/null; then
        fail "a broken cache and a failed replacement were accepted"
    fi
    [ "$(readlink "$LINK")" = "$good" ] || fail "failed repair switched the live link"
    unset -f npm
    _stage_release_acp_agents || fail "a broken cache could not be repaired"
    [ "$(readlink "$LINK")" = "$good" ] || fail "repair switched the link before activation"
    _link_release_acp_agents
    [ "$(readlink "$LINK")" != "$good" ] || fail "repair reused the broken set"
    "$REPO/sidecars/acp-agents/verify.mjs" "$ADK_REL/acp-agents" || fail "repaired adapters did not initialize"
}

node --test "$SOURCE_ROOT/sidecars/acp-agents/tests/verify.test.js"
pinned_adapters_initialize_without_replacing_last_good_install
echo "PASS: pinned_adapters_initialize_without_replacing_last_good_install"
if [[ "$OSTYPE" == linux* ]]; then
    cd "$SOURCE_ROOT"
    WSL_ACP_SMOKE=1 python3 -m unittest tests.test_package_release.ReleasePackagingTests.test_wsl_follow_initializes_pinned_adapters
fi
