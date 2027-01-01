#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEPLOY_SH="${AGENTDESK_TEST_DEPLOY_SH:-$ROOT/scripts/deploy-release.sh}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/peer-transfer-test.XXXXXX")"
trap 'rm -r "$WORK"' EXIT
export WORK DEPLOY_SH
export TMPDIR="$WORK"
export PATH="$WORK/tools:$PATH"
mkdir -p "$WORK/tools" "$WORK/leader/bin" "$WORK/peer/bin" "$WORK/repo"
export TRACE="$WORK/trace" PEER_ROOT="$WORK/peer"
export EXPECTED_SHA=0123456789abcdef0123456789abcdef01234567
export FIXTURE_BUNDLE_ID=org.example.agentdesk FIXTURE_CODESIGN_IDENTITY='Developer ID Application: Fixture Identity'
export AGENTDESK_BUNDLE_ID="$FIXTURE_BUNDLE_ID" AGENTDESK_CODESIGN_IDENTITY="$FIXTURE_CODESIGN_IDENTITY" AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=0

extract_function() {
    awk -v start="^$1[(][)] [{]$" '
        $0 ~ start { printing=1 }
        printing { print }
        printing && /^}$/ { exit }
    ' "$DEPLOY_SH" "${DEPLOY_SH%/*}/lib/deploy_peers.sh" "${DEPLOY_SH%/*}/lib/deploy_lock.sh" "${DEPLOY_SH%/*}/lib/deploy_source.sh" \
        "${DEPLOY_SH%/*}/lib/deploy_sign_config.sh" "${DEPLOY_SH%/*}/lib/deploy_assets.sh"
}
fail() { echo "FAIL: $*" >&2; exit 1; }
for fn in _peer_binary_platform _peer_binary_platform_difference _peer_binary_signature _verify_peer_binary \
    _select_release_source _select_runner_binary _build_release_locally _prepare_peer_binary _select_peer_binary _cleanup_peer_binary _cleanup_peer_binary_on_peer \
    _deploy_peer_env_prelude _deploy_builder_host _deploy_to_one_peer _spawn_detached_helper \
    _emit_terminal_deploy_marker _check_release_signing_identifier _ship_release_dsym; do
    body="$(extract_function "$fn")"
    [ -z "$body" ] || eval "$body"
    printf '%s\n' "$body" >>"$WORK/functions.sh"
done

cat >"$WORK/tools/uname" <<'STUB'
#!/usr/bin/env bash
case "${1:-}" in -m) echo "${FAKE_ARCH:-arm64}";; *) echo Darwin;; esac
STUB
cat >"$WORK/tools/hostname" <<'STUB'
#!/usr/bin/env bash
[ "$#" -eq 1 ] && [ "$1" = -s ] || exit 2
echo hostname >>"$TRACE"
echo "${FIXTURE_HOSTNAME:-fixture-receiver}"
STUB
cat >"$WORK/tools/rustc" <<'STUB'
#!/usr/bin/env bash
echo "rustc ${FAKE_RUSTC:-1.92.0}"
echo "host: aarch64-apple-darwin"
STUB
cat >"$WORK/tools/sw_vers" <<'STUB'
#!/usr/bin/env bash
echo "${FAKE_MACOS:-15.6}"
STUB
cat >"$WORK/tools/xcrun" <<'STUB'
#!/usr/bin/env bash
echo 15.5
STUB
cat >"$WORK/tools/codesign" <<'STUB'
#!/usr/bin/env bash
case "${1:-}" in
    --verify) [ "${FAKE_SIGNATURE:-ok}" != bad ] ;;
    -v) [ "$#" -eq 3 ] && [ "$2" = --strict ] && [ -f "$3" ] ;;
    -dvv|-dvvv*)
        printf 'Identifier=%s\nAuthority=%s\nflags=0x10000(runtime)\n' \
            "$FIXTURE_BUNDLE_ID" "$FIXTURE_CODESIGN_IDENTITY" >&2
        case "$1" in
            -dvvv*) printf '%s\n%s\nCMSDigest=%*s\n' 'CandidateCDHash sha256=0123456789abcdef' 'CDHash=0123456789abcdef' "${FIXTURE_SIGNATURE_WIDTH:-7}" fixture >&2 ;;
        esac
        ;;
    *) exit 2 ;;
esac
STUB
printf '%s\n' '#!/bin/sh' 'echo "CPU usage: ${FAKE_IDLE:-45}% idle"' >"$WORK/tools/top"
printf '%s\n' '#!/bin/sh' 'echo "System-wide memory free percentage: ${FAKE_FREE:-46}%"' >"$WORK/tools/memory_pressure"
cat >"$WORK/tools/cargo" <<'STUB'
#!/usr/bin/env bash
echo "${BUILD_NODE:-build}" >>"$TRACE"
cp "$WORK/good-binary" "$WORK/built"
chmod +x "$WORK/built"
STUB
cat >"$WORK/tools/gh" <<'STUB'
#!/usr/bin/env python3
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

args = sys.argv[1:]
work = Path(os.environ["WORK"])
trace = Path(os.environ["TRACE"])
sha = os.environ["EXPECTED_SHA"]
mode = os.environ.get("RUNNER_FIXTURE", "none")
def arg(name):
    return args[args.index(name) + 1]
if arg("--repo") != "github.com/itismyfield/AgentDesk":
    sys.exit(2)
if args[:2] == ["run", "list"]:
    if (arg("--workflow"), arg("--branch"), arg("--commit"), arg("--event")) != ("release.yml", "main", sha, "workflow_dispatch"):
        sys.exit(2)
    run = dict(databaseId=7, headSha=sha, headBranch="main", event="workflow_dispatch", displayTitle="Deploy macOS arm64",
               status="completed", conclusion="success")
    changes = {"pending": {"status": "in_progress", "conclusion": ""}, "failed": {"conclusion": "failure"},
               "pr": {"event": "pull_request"}, "branch": {"headBranch": "topic"}, "head": {"headSha": "0" * 40},
               "ordinary": {"displayTitle": "Release"}}
    print(json.dumps([] if mode == "none" else [dict(run, **changes.get(mode, {}))]))
elif args[:3] == ["run", "download", "7"] and arg("--name") == "deploy-aarch64-apple-darwin":
    with trace.open("a") as f:
        print("download", file=f)
    if mode == "download-failed":
        sys.exit(1)
    dst = Path(arg("--dir"))
    image = dst / "agentdesk"
    image.write_text('#!/bin/sh\necho runner-probe >>"$TRACE"\ntest "$1" = build-info && test "$RUNNER_FIXTURE" != bad-info\n')
    source = "f" * 40 if mode == "wrong-commit" else sha
    target = "x86_64-apple-darwin" if mode == "wrong-target" else "aarch64-apple-darwin"
    subprocess.run([sys.executable, str(work / "repo/scripts/release_source.py"), "seal", image, source, target], check=True)
    (dst / "release-source.json").write_text(json.dumps(dict(repo_head=sha, repo_dirty="false",
        build_profile="release-fast" if mode == "wrong-profile" else "release")))
    symbols = dst / "agentdesk.dSYM"
    if mode != "no-symbols":
        symbols.mkdir()
        (symbols / "Info.plist").write_text("runner-symbols")
    if mode == "linked-symbols":
        (symbols / "outside").symlink_to(work)
    if mode == "tampered":
        with image.open("a") as f:
            print("exit 0", file=f)
    if mode == "linked":
        shutil.move(image, work / "outside-binary")
        image.symlink_to(work / "outside-binary")
else:
    sys.exit(2)
STUB
cat >"$WORK/tools/ssh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
remote="${*: -1}"
remote="${remote#bash -lc }"
remote="$(eval "printf '%s' $remote")"
case "$remote" in
    *'git merge'*)
        echo presync >>"$TRACE"
        guard='if ! grep -Fq "echo '
        if [[ "$remote" == *"$guard"* ]]; then
            mkdir -p "$WORK/presynced/scripts"
            if [ "${OLD_PEER_CHECKOUT:-0}" = 1 ]; then
                printf '#!/usr/bin/env bash\n' >"$WORK/presynced/scripts/deploy-release.sh"
            else
                cp "$DEPLOY_SH" "$WORK/presynced/scripts/deploy-release.sh"
            fi
            cd "$WORK/presynced"
            exec bash -c "$guard${remote##*"$guard"}"
        fi
        exit 0
        ;;
    *_extract_yaml_server_port_shell*) printf '%s\n' "$PEER_ROOT" 18742; exit 0 ;;
esac
export FAKE_ARCH="${PEER_ARCH:-arm64}" FAKE_RUSTC="${PEER_RUSTC:-1.92.0}" FAKE_MACOS="${PEER_MACOS:-15.6}"
export FAKE_SIGNATURE="${PEER_SIGNATURE:-ok}"
case "$remote" in
    *'bash scripts/deploy-release.sh'*)
        [ "${LAUNCH_FAIL:-0}" != 1 ] || exit 255
        if [ -n "${EXPECTED_PEER_FALLBACK:-}" ] \
            && [[ "$remote" != *" AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=$EXPECTED_PEER_FALLBACK "* ]]; then
            exit 2
        fi
        export FAKE_MACOS="${PEER_RUNTIME_MACOS:-$FAKE_MACOS}" BUILD_NODE=build
        ;;
    *_cleanup_peer_binary*) echo remote-cleanup >>"$TRACE" ;;
esac
# Keep PATH stubs active; a login shell would replace PATH with host tools.
bash -c "$remote"
STUB
cat >"$WORK/tools/scp" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo transfer >>"$TRACE"
while [ "${1:-}" = -o ]; do shift 2; done
source=$1 destination=${2#peer:}
if [ "${TRANSFER_FAIL:-0}" = 1 ]; then
    printf partial >"$destination"
    exit 1
fi
cp "$source" "$destination"
case "$destination" in
    */dashboard.zip)
        case "${CORRUPT:-}" in
            dashboard-hash) printf extra >>"$destination" ;;
            dashboard-missing) rm "$destination" ;;
        esac ;;
    */manifest.json)
        case "${CORRUPT:-}" in
            format|source|profile|signature-meta|witness-mismatch)
                python3 - "$destination" "$CORRUPT" <<'PY'
import json
import sys
from pathlib import Path
p = Path(sys.argv[1])
m = json.loads(p.read_text())
if sys.argv[2] == 'witness-mismatch':
    m['running_source']['sha256'] = '0' * 64
else:
    field, value = {'format': ('format', 0), 'source': ('source_sha', 'old'),
                    'profile': ('profile', 'release-fast'),
                    'signature-meta': ('signature', 'old-signature')}[sys.argv[2]]
    m[field] = value
p.write_text(json.dumps(m))
PY
                ;;
        esac ;;
    */agentdesk)
        case "${CORRUPT:-}" in
            hash) python3 - "$destination" <<'PY'
import sys
from pathlib import Path
p = Path(sys.argv[1])
p.write_bytes(p.read_bytes().replace(b'fixture', b'fixturz'))
PY
                ;;
            size) printf extra >>"$destination" ;;
            execute) chmod -x "$destination" ;;
            runtime) sed 's/exit 0/exit 8/' "$destination" >"$destination.new"; mv "$destination.new" "$destination" ;;
        esac ;;
esac
STUB
chmod +x "$WORK/tools/"*
cat >"$WORK/good-binary" <<'BIN'
#!/usr/bin/env bash
[ "${1:-}" = build-info ] || exit 9
printf '{"fixture": true, "schema": 1, "o_ledger_operator_resume": false, "o_tui_writer": false}\n'
exit 0
BIN
chmod +x "$WORK/good-binary"

# The peer driver evaluates the production binary-selection/build/staging blocks.
python3 - "$DEPLOY_SH" "$ROOT/scripts/e2e/post_deploy_smoke.sh" "$WORK" <<'PY'
import sys
from pathlib import Path
source = Path(sys.argv[1]).read_text()
smoke_source = Path(sys.argv[2]).read_text()
work = Path(sys.argv[3])
assert source.count('\n_select_release_source\n') == 1
build = source.split('\n_select_release_source\n', 1)[1]
assert build.count('# The binary itself reports its O ledger reader;') == 1
build = '_select_release_source\n' + build.split('# The binary itself reports its O ledger reader;', 1)[0]
(work / 'build-block').write_text(build)
stage_start = 'STAGED_BINARY="$(_staged_deploy_binary_path)"'
stage = stage_start + source.split(stage_start, 1)[1]
(work / 'stage-block').write_text(stage.split('_cleanup_peer_binary', 1)[0])
(work / 'leader-stage-block').write_text(stage.split('_clean_release_build_cache_after_staging', 1)[0])
promote_start = 'rm -f "$REL_BINARY.source.json"'
promote = promote_start + source.split(promote_start, 1)[1]
(work / 'leader-promote-block').write_text(promote.split('# NOTE: the immutable re-lock', 1)[0])
smoke = smoke_source.split('# >>> BEGIN smoke-disposition region', 1)[1].split('\n', 1)[1]
(work / 'smoke-block').write_text(smoke.split('# <<< END smoke-disposition region', 1)[0])
# Retain the entry point and dispatch, but end before any actual local staging.
assert source.count('\n_stage_release_prompts\n') == 1
prefix = source.split('\n_stage_release_prompts\n', 1)[0]
entry = 'if _self_hosted_release_session; then'
dry = 'if [ "$DEPLOY_TEST_MODE" = "1" ]; then'
lib = Path(sys.argv[1]).parent / 'lib'
preflight = (lib / 'deploy_source.sh').read_text()
assert prefix.count(entry) == preflight.count(dry) == 1
prefix = prefix.replace(entry, '. "$WORK/entry-stubs.sh"\n' + entry)
# Within this isolated prefix, fake work replaces activation and all resource probes.
(work / 'deploy_source.sh').write_text(preflight.replace(dry, 'if false; then'))
(work / 'entry.sh').write_text(prefix + '''
if [ "${FIXTURE_CLUSTER_ENTRY:-0}" = 1 ]; then
    _send_shared_config_to_peer() { echo config-sync >>"$TRACE"; }
    STAGING_PHASE_STARTED="$SECONDS"
    . "$WORK/leader-stage-block"
    _doctor_migration_snapshot() { echo ' pending=[] '; }
    _migration_floor_may_advance() { return 1; }
    _prepare_release_migrations "$@"
    if [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
        cp "$STAGED_BINARY" "$ADK_REL/bin/installed-fixture"
    fi
    echo leader-ready >>"$TRACE"
    _finish_cluster_stage
fi
_clean_release_build_cache_after_staging
echo stage >>"$TRACE"
echo restart >>"$TRACE"
''')
PY
mkdir -p "$WORK/repo/scripts"
cat >"$WORK/repo/scripts/build_token.py" <<'PY'
import os
from pathlib import Path
import subprocess
import sys

from release_source import record, write

if sys.argv[1] == '--validate-deploy-lock-timeout':
    print(sys.argv[2])
    sys.exit(0)
if sys.argv[1] == '--release-source':
    Path(sys.argv[2]).parent.mkdir(parents=True, exist_ok=True)
rc = subprocess.call(sys.argv[sys.argv.index('--') + 1:])
if rc == 0 and sys.argv[1] == '--release-source':
    binary, metadata, target = sys.argv[2:5]
    write(Path(metadata), record(Path(binary), os.environ['EXPECTED_SHA'], target))
sys.exit(rc)
PY
cp "$ROOT/scripts/release_source.py" "$WORK/repo/scripts/"
mkdir -p "$WORK/repo/scripts/lib" "$WORK/repo/skills" "$WORK/repo/dashboard"
cp "${DEPLOY_SH%/*}/lib/"*.sh "$WORK/repo/scripts/lib/"
DASHBOARD_SOURCE="$WORK/repo/dashboard/dist"
mkdir -p "$DASHBOARD_SOURCE/assets"
echo received >"$DASHBOARD_SOURCE/index.html"
echo bundle >"$DASHBOARD_SOURCE/assets/main.js"
echo "$EXPECTED_SHA" >"$DASHBOARD_SOURCE/.build-commit"
cp "$WORK/deploy_source.sh" "$WORK/repo/scripts/lib/"
bash "$ROOT/tests/fixtures/copy_deploy_smoke.sh" "$WORK/repo/scripts"
cp "$WORK/entry.sh" "$WORK/repo/scripts/entry.sh"
cat >"$WORK/entry-stubs.sh" <<'STUB'
. "$ROOT/scripts/_defaults.sh"
DEPLOY_RUN_STARTED="$SECONDS"
_acquire_release_deploy_lock() { echo lock >>"$TRACE"; }
_finalize_detached_helper() { :; }
tmux() {
    [ "$1" = new-session ] || return 2
    printf '%s\n' "${*: -1}" >"$WORK/entry-helper-path"
    echo helper >>"$TRACE"
}
_resolve_release_server_port() { echo 1; }
wait_for_release_runtime_boot() { :; }
curl() { return 1; }
_check_repo_remote_freshness() { :; }
_migration_floor_may_advance() { return 1; }
setup_sccache_env() { return 1; }
_ensure_dashboard_dependencies() { echo dependencies >>"$TRACE"; }
_resolve_default_release_binary() {
    [ "$PWD" = "$REPO" ] || return 1
    echo "$WORK/built"
}
_cleanup_owned_pg_tunnel_preflight() { :; }
_rollback_pg_tunnel_migration() { :; }
_preflight_builder_pids() { :; }
_preflight_mem_pressure_level() { echo 1; }
_preflight_high_cpu_processes() { :; }
_preflight_deploy_target_pids() { :; }
sign_binary_with_fallback() { echo leader-sign >>"$TRACE"; }
xattr() { :; }
_wait_for_peer_deploy_verdict() { echo peer-health >>"$TRACE"; }
git() {
    case "$3" in
        rev-parse) echo "$EXPECTED_SHA" ;;
        merge-base|status) return 0 ;;
        *) return 2 ;;
    esac
}
npm() {
    if [ "$1" = run ] && [ "$2" = lint ]; then
        echo dashboard-lint >>"$TRACE"
        return 0
    fi
    echo dashboard-build >>"$TRACE"
    return 19
}
STUB
export ROOT
cat >"$WORK/defaults.sh" <<'STUB'
_preflight_resource_contention() { :; }
STUB
cp "$WORK/defaults.sh" "$WORK/repo/scripts/_defaults.sh"
cat >"$WORK/repo/scripts/deploy-release.sh" <<'DRIVER'
#!/usr/bin/env bash
set -euo pipefail
. "$WORK/functions.sh"
REPO="$WORK/repo" ADK_REL="$PEER_ROOT" SCRIPT_DIR="$WORK/repo/scripts"
DEPLOY_PEER_INVOCATION=1 DEPLOY_TARGET_SHA="$EXPECTED_SHA" DEPLOY_BUILD_PROFILE=release
DEPLOY_LOCK_TIMEOUT_SECS=1 DEPLOY_BUILT_SOURCE_SHA="" DEPLOY_RUN_STARTED="$SECONDS"
SOURCE_RECORD=""
. "$WORK/defaults.sh"
setup_sccache_env() { return 1; }
trap '_emit_terminal_deploy_marker "$?"; _cleanup_peer_binary' EXIT
_ensure_dashboard_dependencies() { :; }
_check_repo_remote_freshness() { :; }
_external_artifact_would_skip_o_writer() { return 1; }
_resolve_default_release_binary() { echo "$WORK/built"; }
_schema_order_peers() { :; }
_staged_deploy_binary_path() { echo "$PEER_ROOT/bin/staged"; }
sign_binary_with_fallback() { echo sign >>"$TRACE"; }
xattr() { :; }
git() { echo "${PEER_RUNTIME_HEAD:-$EXPECTED_SHA}"; }
. "$WORK/build-block"
if [ "$PEER_BINARY_ACCEPTED" = 1 ]; then
    . "$SCRIPT_DIR/lib/deploy_assets.sh"
    _preflight_resource_contention() { return 1; }
    npm() { exit 1; }
    _stage_release_dashboard
    _swap_release_dashboard
fi
. "$WORK/stage-block"
REL_BINARY="$PEER_ROOT/bin/agentdesk"
. "$WORK/leader-promote-block"
echo activate >>"$TRACE"
_run_post_deploy_functional_smoke() { echo peer-smoke >>"$TRACE"; }
POST_DEPLOY_SMOKE_WEDGE_COVERAGE=clean POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE=clean
POST_DEPLOY_SMOKE_DURABLE_COVERAGE=clean POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE=clean
POST_DEPLOY_SMOKE_EVIDENCE=fixture
. "$WORK/smoke-block"
DRIVER
chmod +x "$WORK/repo/scripts/deploy-release.sh"
cp -R "$WORK/repo" "$WORK/detached-repo"
cp "$WORK/entry.sh" "$WORK/detached-repo/scripts/deploy-release.sh"
cat >"$WORK/leader-driver.sh" <<'DRIVER'
#!/usr/bin/env bash
set -euo pipefail
. "$WORK/functions.sh"
REPO="$WORK/repo" ADK_REL="$WORK/leader" SCRIPT_DIR="$WORK/repo/scripts"
DEPLOY_PEER_INVOCATION=0 DEPLOY_TARGET_SHA="$EXPECTED_SHA" DEPLOY_BUILD_PROFILE=release
DEPLOY_LOCK_TIMEOUT_SECS=1 DEPLOY_BUILT_SOURCE_SHA="" DEPLOY_RUN_STARTED="$SECONDS"
SOURCE_RECORD=""
. "$WORK/defaults.sh"
setup_sccache_env() { return 1; }
DEPLOY_SSH_CONNECT_TIMEOUT=1
export BUILD_NODE=leader-build
unset DEPLOY_BINARY_PLATFORM DEPLOY_PEER_BINARY_SOURCE
_ensure_dashboard_dependencies() { :; }
_check_repo_remote_freshness() { :; }
_external_artifact_would_skip_o_writer() { return 1; }
_resolve_default_release_binary() { echo "$WORK/built"; }
_schema_order_peers() { echo peer; }
_staged_deploy_binary_path() { echo "$ADK_REL/bin/staged"; }
sign_binary_with_fallback() { echo leader-sign >>"$TRACE"; }
xattr() { :; }
git() { if [ "$3" != status ]; then echo "$EXPECTED_SHA"; fi; }
_extract_yaml_server_port_shell() { :; }
_send_shared_config_to_peer() { echo config-sync >>"$TRACE"; }
_wait_for_peer_deploy_verdict() { echo peer-health >>"$TRACE"; }
. "$WORK/build-block"
STAGING_PHASE_STARTED="$SECONDS"
. "$WORK/leader-stage-block"
if [ "$1" = leader-live ]; then
    REL_BINARY="$ADK_REL/bin/agentdesk"
    . "$WORK/leader-promote-block"
fi
echo leader-ready >>"$TRACE"
if [[ "$1" == runner-* ]]; then REL_BINARY="$ADK_REL/bin/agentdesk"; _ship_release_dsym; exit 0; fi
_deploy_to_one_peer peer
DRIVER

# shellcheck disable=SC2329
_extract_yaml_server_port_shell() { :; }
# shellcheck disable=SC2329
_send_shared_config_to_peer() { :; }
# shellcheck disable=SC2329
_wait_for_peer_deploy_verdict() {
    [ "$1" = peer ] && [ "$4" = 18742 ] && [ "$5" = "$EXPECTED_SHA" ] || return 1
    echo peer-health >>"$TRACE"
}
# shellcheck disable=SC2329
git() { echo "$EXPECTED_SHA"; }

# shellcheck disable=SC2034  # Fixtures are consumed by the extracted production functions.
run_case() (
    local scenario=$1
    export PEER_ARCH=arm64 PEER_RUSTC=1.92.0 PEER_MACOS=15.6 PEER_SIGNATURE=ok
    export TRANSFER_FAIL=0 CORRUPT="" LAUNCH_FAIL=0
    unset PEER_RUNTIME_MACOS PEER_RUNTIME_HEAD EXPECTED_PEER_FALLBACK
    unset AGENTDESK_DEPLOY_BINARY AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR
    case "$scenario" in
        success|stages|concurrency|detach|leader-staged|leader-live|unavailable) ;;
        codesign-verbosity) export FIXTURE_SIGNATURE_WIDTH=524288 ;;
        default-success) export EXPECTED_PEER_FALLBACK=0 ;;
        fallback-value-not-one) export CORRUPT=hash EXPECTED_PEER_FALLBACK=true ;;
        no-fallback) export CORRUPT=hash ;;
        no-fallback-old-checkout) export OLD_PEER_CHECKOUT=1 ;;
        no-fallback-unavailable) ;;
        launch-fail) export LAUNCH_FAIL=1 ;;
        peer-platform) export PEER_RUNTIME_MACOS=14.0 ;;
        head-target) export PEER_RUNTIME_HEAD=old-head ;;
        dashboard-hash|dashboard-missing|hash|size|execute|runtime|format|source|profile|signature-meta|witness-mismatch) export CORRUPT="$scenario" ;;
        optimized-hash) export CORRUPT=hash PYTHONOPTIMIZE=1 ;;
        arch) export PEER_ARCH=x86_64 ;;
        toolchain) export PEER_RUSTC=1.91.0 ;;
        os) export PEER_MACOS=14.0 ;;
        signature) export PEER_SIGNATURE=bad ;;
        transfer) export TRANSFER_FAIL=1 ;;
        *) fail "unknown case $scenario" ;;
    esac
    case "$scenario" in
        default-success|no-fallback*) unset AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK ;;
        fallback-value-not-one) export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=true ;;
        *) export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=1 ;;
    esac
    export AGENTDESK_DEPLOY_TEST_MODE=1
    : >"$TRACE"
    cp "$WORK/good-binary" "$WORK/leader/bin/signed"
    REPO="$WORK/repo" ADK_REL="$WORK/leader" SCRIPT_DIR="$WORK/repo/scripts"
    DEPLOY_PEER_BINARY_SOURCE="$ADK_REL/bin/signed"
    python3 "$SCRIPT_DIR/release_source.py" seal "$DEPLOY_PEER_BINARY_SOURCE" \
        "$EXPECTED_SHA" aarch64-apple-darwin
    DEPLOY_BUILT_SOURCE_SHA="$EXPECTED_SHA" DEPLOY_TARGET_SHA="$EXPECTED_SHA"
    DEPLOY_BUILD_PROFILE=release DEPLOY_SSH_CONNECT_TIMEOUT=1
    if [ "$scenario" = codesign-verbosity ]; then
        local details verbosity
        details="$(codesign -dvv "$DEPLOY_PEER_BINARY_SOURCE" 2>&1)"
        ! grep -q '^CDHash=' <<< "$details" || fail "codesign -dvv unexpectedly emitted CDHash"
        for verbosity in -dvvv -dvvvv; do
            details="$(codesign "$verbosity" "$DEPLOY_PEER_BINARY_SOURCE" 2>&1)"
            grep -q '^CDHash=.' <<< "$details" || fail "codesign $verbosity omitted CDHash"
        done
    fi
    if declare -F _peer_binary_platform >/dev/null; then
        DEPLOY_BINARY_PLATFORM="$(_peer_binary_platform)"
    fi
    export AGENTDESK_PEER_REPO_DIR="$WORK/repo"
    if [ "$scenario" = concurrency ]; then
        _prepare_peer_binary peer "cd $WORK/repo" "$PEER_ROOT" "$EXPECTED_SHA" >"$WORK/$scenario.log" 2>&1
        eval "$PEER_BINARY_ENV"
        local first="$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR"
        _prepare_peer_binary peer "cd $WORK/repo" "$PEER_ROOT" "$EXPECTED_SHA" >>"$WORK/$scenario.log" 2>&1
        eval "$PEER_BINARY_ENV"
        local second="$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR"
        [ "$first" != "$second" ] || fail "transfers shared a directory"
        _verify_peer_binary "$first" "$EXPECTED_SHA"
        _verify_peer_binary "$second" "$EXPECTED_SHA"
        ADK_REL="$PEER_ROOT" AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR="$first"
        _cleanup_peer_binary
        [ -f "$second/agentdesk" ] || fail "cleanup removed another transfer"
        AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR="$second"
        _cleanup_peer_binary
        echo "PASS $scenario"
        exit 0
    fi
    if [ "$scenario" = detach ]; then
        mkdir -p "$WORK/helper"
        cat >"$WORK/helper/deploy-release.sh" <<'PROBE'
#!/usr/bin/env bash
printf '%s\n' "${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}" "${AGENTDESK_DEPLOY_ALL_NODES:-}" \
    "${AGENTDESK_DEPLOY_BUILD_ANYWHERE:-}" >"$WORK/helper-result"
PROBE
        chmod +x "$WORK/helper/deploy-release.sh"
        # shellcheck disable=SC2329
        tmux() { printf '%s\n' "${*: -1}" >"$WORK/helper-path"; }
        SCRIPT_DIR="$WORK/helper" REPORT_CHANNEL_ID=1 REPORT_PROVIDER=fixture
        DEPLOY_DELAY_SECS=0 DEPLOY_TEST_MODE=0 POST_DEPLOY_SMOKE_SCOPE=full
        DEPLOY_LOCK_FILE="$WORK/lock" DEPLOY_LOCK_TIMEOUT_SECS=1
        DEPLOY_PEER_VERDICT_TIMEOUT_SECS=1 DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS=1
        BUNDLE_ID=fixture PLIST_REL=fixture
        DEPLOY_ALL_NODES=1
        AGENTDESK_DEPLOY_BUILD_ANYWHERE=1
        AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR="$PEER_ROOT/bin/.peer-transfer.123456"
        AGENTDESK_DEPLOY_SHARED_CONFIG="$PEER_ROOT/runtime/shared-config.yaml"
        _spawn_detached_helper >"$WORK/$scenario.log" 2>&1
        grep -qFx "export AGENTDESK_DEPLOY_SHARED_CONFIG=$(printf '%q' "$AGENTDESK_DEPLOY_SHARED_CONFIG")" \
            "$(cat "$WORK/helper-path")" || fail "detached helper lost the shared config"
        env -u AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR -u AGENTDESK_DEPLOY_ALL_NODES -u AGENTDESK_DEPLOY_BUILD_ANYWHERE \
            bash "$(cat "$WORK/helper-path")"
        [ "$(sed -n '1p' "$WORK/helper-result")" = "$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR" ] || fail "detached helper lost peer artifact"
        [ "$(sed -n '2p' "$WORK/helper-result")" = 1 ] || fail "detached helper lost cluster deployment scope"
        [ "$(sed -n '3p' "$WORK/helper-result")" = 1 ] || fail "detached helper lost build host override"
        echo "PASS $scenario"
        exit 0
    fi
    local deploy_rc=0
    case "$scenario" in
        leader-staged|leader-live)
            bash "$WORK/leader-driver.sh" "$scenario" >"$WORK/$scenario.log" 2>&1 || deploy_rc=$?
            ;;
        *)
            if [[ "$scenario" == *unavailable ]]; then unset DEPLOY_PEER_BINARY_SOURCE; fi
            echo leader-smoke >>"$TRACE"
            _deploy_to_one_peer peer >"$WORK/$scenario.log" 2>&1 || deploy_rc=$?
            ;;
    esac
    if [[ "$scenario" == no-fallback* || "$scenario" = fallback-value-not-one ]]; then
        local reason='verification failed: SHA256'
        case "$scenario" in
            no-fallback-unavailable) reason='artifact unavailable' ;;
            no-fallback-old-checkout) reason='target checkout does not support binary-only peer deploys' ;;
        esac
        if [ -n "${AGENTDESK_TEST_LOG_DIR:-}" ]; then
            cp "$WORK/$scenario.log" "$AGENTDESK_TEST_LOG_DIR/$scenario.log"
            cp "$TRACE" "$AGENTDESK_TEST_LOG_DIR/$scenario.trace"
        fi
        [ "$deploy_rc" = 1 ] && grep -q "DEPLOY_FAILED_PEER: $reason" "$WORK/$scenario.log" \
            && ! grep -Ex 'build|activate' "$TRACE" \
            || fail "$scenario rc=$deploy_rc: $(cat "$WORK/$scenario.log" "$TRACE")"
        echo "PASS $scenario"
        exit 0
    fi
    if [[ "$scenario" == dashboard-* ]]; then
        local problem='SHA256 mismatch'
        if [ "$scenario" = dashboard-missing ]; then problem='No such file.*dashboard.zip'; fi
        [ "$deploy_rc" != 0 ] && grep -q "dashboard verification failed: .*$problem" "$WORK/$scenario.log" &&
            ! grep -Ex 'build|activate' "$TRACE" || fail "$scenario accepted damaged dashboard"
        echo "PASS $scenario"
        exit 0
    fi
    if [ "$scenario" = launch-fail ]; then
        [ "$deploy_rc" != 0 ] || fail "$scenario reported success"
        grep -qx transfer "$TRACE" || fail "$scenario did not transfer before launch"
        grep -qx remote-cleanup "$TRACE" || fail "$scenario did not clean up remotely"
        [ -z "$(find "$PEER_ROOT/bin" -name '.peer-transfer.*' -print)" ] || fail "$scenario left transfer staging"
        ! grep -Eq '^(activate|peer-health|build)$' "$TRACE" || fail "$scenario continued after failed launch"
        if [ -n "${AGENTDESK_TEST_LOG_DIR:-}" ]; then
            mkdir -p "$AGENTDESK_TEST_LOG_DIR"
            cp "$WORK/$scenario.log" "$AGENTDESK_TEST_LOG_DIR/$scenario.log"
            cp "$TRACE" "$AGENTDESK_TEST_LOG_DIR/$scenario.trace"
        fi
        echo "PASS $scenario"
        exit 0
    fi
    [ "$deploy_rc" = 0 ] || fail "$scenario deploy failed: $(cat "$WORK/$scenario.log")"
    grep -qx activate "$TRACE" || fail "$scenario did not activate"
    grep -qx peer-smoke "$TRACE" || fail "$scenario skipped peer smoke"
    grep -qx peer-health "$TRACE" || fail "$scenario skipped peer health"
    if [[ "$scenario" == success || "$scenario" == default-success || "$scenario" == codesign-verbosity \
        || "$scenario" == stages || "$scenario" == witness-mismatch || "$scenario" == leader-* ]]; then
        diff -r "$DASHBOARD_SOURCE" "$PEER_ROOT/dashboard/dist" || fail "$scenario dashboard differs"
        grep -qx transfer "$TRACE" || fail "$scenario did not transfer"
        ! grep -qx build "$TRACE" || fail "$scenario rebuilt on peer"
        cmp -s "$WORK/good-binary" "$PEER_ROOT/bin/agentdesk" || fail "$scenario activated different bytes"
        grep -q 'peer-binary.*verified' "$WORK/$scenario.log" || fail "$scenario missing verification log"
    else
        [ "$(grep -cx build "$TRACE")" = 1 ] || fail "$scenario did not build exactly once"
        [ "$(grep -c 'peer-binary.*fallback' "$WORK/$scenario.log")" = 1 ] || fail "$scenario missing single fallback log"
    fi
    case "$scenario" in
        arch|toolchain|os) ! grep -qx transfer "$TRACE" || fail "$scenario transferred incompatible binary" ;;
    esac
    case "$scenario" in
        os)
            grep -E 'fallback:.*macos.*15[.]6.*14[.]0' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing differing macos values in fallback"
            ;;
        toolchain)
            grep -E 'fallback:.*rustc.*1[.]92[.]0.*1[.]91[.]0' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing differing rustc values in fallback"
            ;;
        signature)
            grep -E 'fallback:.*signature' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing signature reason in fallback"
            ;;
        peer-platform)
            grep -E 'fallback:.*platform.*manifest=.*macos.*15[.]6.*peer=.*14[.]0' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing manifest/peer platform difference"
            ;;
        head-target)
            grep -E 'fallback:.*head.*old-head.*target=' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing head/target reason"
            ;;
        unavailable)
            grep -E 'fallback:.*artifact unavailable' "$WORK/$scenario.log" >/dev/null || fail "$scenario missing artifact reason"
            ;;
    esac
    if [ "$scenario" = witness-mismatch ]; then
        [ ! -e "$PEER_ROOT/bin/agentdesk.source.json" ] || fail "mismatched witness was promoted"
    else
        source_id="$(python3 "$SCRIPT_DIR/release_source.py" inspect \
            "$PEER_ROOT/bin/agentdesk.source.json" "$PEER_ROOT/bin/agentdesk")"
        [ "$source_id" = "$EXPECTED_SHA aarch64-apple-darwin" ] || fail "installed witness missing or mismatched"
    fi
    python3 - "$TRACE" "$scenario" <<'PY'
import sys
from pathlib import Path
trace = Path(sys.argv[1]).read_text().splitlines()
first = 'leader-ready' if sys.argv[2].startswith('leader-') else 'leader-smoke'
assert trace.index(first) < trace.index('presync') < trace.index('activate') < trace.index('peer-smoke') < trace.index('peer-health'), trace
PY
    [ -z "$(find "$PEER_ROOT/bin" -name '.peer-transfer.*' -print)" ] || fail "$scenario left transfer staging"
    if [ -n "${AGENTDESK_TEST_LOG_DIR:-}" ]; then
        mkdir -p "$AGENTDESK_TEST_LOG_DIR"
        cp "$WORK/$scenario.log" "$AGENTDESK_TEST_LOG_DIR/$scenario.log"
        cp "$TRACE" "$AGENTDESK_TEST_LOG_DIR/$scenario.trace"
    fi
    echo "PASS $scenario"
)

run_entry_case() (
    local scenario=$1 rc=0 expected_rc=1 reason='mem-free' expected_builds=0
    local release="$WORK/leader" repo="$WORK/repo" entry=scripts/entry.sh
    local stdout="$WORK/$scenario.log" helper
    local -a args=()
    if [[ "$scenario" == detached-root-* ]]; then
        release="$WORK/custom release"
        repo="$WORK/detached-repo"
        entry=scripts/deploy-release.sh
    elif [[ "$scenario" == reject-* ]]; then
        release="$WORK/$scenario"
    fi
    local source="$release/bin/agentdesk"
    export AGENTDESK_DEPLOY_TEST_MODE=1 AGENTDESK_DEPLOY_NO_DETACH=1
    export AGENTDESK_DEPLOY_SKIP_FRESHNESS=1
    export AGENTDESK_ROOT_DIR="$release" AGENTDESK_REPO_DIR="$repo"
    export HOME="$WORK/home/$scenario"
    unset FAKE_IDLE FAKE_FREE LANE_HEADROOM_MIN_CPU_IDLE_PCT LANE_HEADROOM_MIN_MEM_FREE_PCT
    unset TMUX TMUX_PANE FIXTURE_HOSTNAME AGENTDESK_DEPLOY_DETACHED_CHILD
    unset AGENTDESK_DEPLOY_PEERS AGENTDESK_DEPLOY_PEERS_FILE
    unset AGENTDESK_CONFIG AGENTDESK_DEPLOY_BINARY AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR AGENTDESK_DEPLOY_TARGET_SHA
    unset AGENTDESK_DEPLOY_PEER_INVOCATION AGENTDESK_DEPLOY_ALL_NODES AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK
    unset AGENTDESK_DEPLOY_BUILD_ANYWHERE AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS
    : >"$TRACE"
    mkdir -p "$HOME" "$release/"{bin,dashboard/dist,runtime,config}
    local builder_file="$release/config/deploy-builder.txt" peers_file="$release/config/deploy-peers.txt"
    rm -f "$builder_file" "$peers_file" "$WORK/entry-helper-path"
    printf '<html></html>\n' >"$release/dashboard/dist/index.html"
    printf '%s\n' "${EXPECTED_SHA//0/1}" >"$release/dashboard/dist/.build-commit"
    cp "$WORK/good-binary" "$source"
    python3 "$WORK/repo/scripts/release_source.py" seal "$source" "$EXPECTED_SHA" aarch64-apple-darwin
    case "$scenario" in
        external-with-peers|external-explicit-cluster)
            export FIXTURE_CLUSTER_ENTRY=1
            export AGENTDESK_DEPLOY_BINARY="$WORK/good-binary"
            printf 'peer\n' >"$peers_file"
            printf 'fixture-builder\n' >"$builder_file"
            if [ "$scenario" = external-explicit-cluster ]; then
                args=(--all-nodes)
                reason='AGENTDESK_DEPLOY_BINARY cannot be tied to the source the peers receive'
            else
                expected_rc=0 reason='phase=release-staging'
            fi
            ;;
        detached-root-*)
            export AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP=1
            export TMUX=fixture AGENTDESK_REPORT_CHANNEL_ID=1 AGENTDESK_REPORT_PROVIDER=fixture
            export AGENTDESK_DEPLOY_DELAY_SECS=0
            printf 'fixture-builder\n' >"$builder_file"
            mkdir -p "$HOME/.adk/release/dashboard"
            cp -R "$release/dashboard/dist" "$HOME/.adk/release/dashboard/"
            if [ "$scenario" = detached-root-mismatch ]; then
                reason='Run deploy-release.sh on fixture-builder to send its binary to this host'
            else
                expected_rc=0 expected_builds=1 reason='Building release binary'
                if [ "$scenario" = detached-root-match ]; then
                    export FIXTURE_HOSTNAME=fixture-builder
                else
                    export AGENTDESK_DEPLOY_BUILD_ANYWHERE=1
                fi
            fi
            ;;
        reject-peers-only|reject-check-role)
            export TMUX=fixture AGENTDESK_REPORT_CHANNEL_ID=1 AGENTDESK_REPORT_PROVIDER=fixture
            args=("--${scenario#reject-}")
            expected_rc=2 reason="${args[0]} is no longer supported"
            ;;
        builder-unconfigured|builder-mismatch|builder-override)
            export AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP=1
            expected_rc=0 expected_builds=1 reason='Building release binary'
            if [ "$scenario" != builder-unconfigured ]; then
                printf '# fixture builder\n\n  fixture-builder  # short hostname\n' >"$builder_file"
            fi
            if [ "$scenario" = builder-mismatch ]; then
                expected_rc=1 expected_builds=0
                reason='Run deploy-release.sh on fixture-builder to send its binary to this host'
            elif [ "$scenario" = builder-override ]; then
                export AGENTDESK_DEPLOY_BUILD_ANYWHERE=1
            fi
            ;;
        cluster-default|cluster-disabled|cluster-no-file|cluster-empty-file)
            export AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP=1 FIXTURE_CLUSTER_ENTRY=1 BUILD_NODE=leader-build
            export AGENTDESK_PEER_REPO_DIR="$WORK/repo"
            case "$scenario" in
                cluster-default|cluster-disabled) printf '# fixture peers\n  peer  # local alias\n' >"$peers_file" ;;
                cluster-empty-file) : >"$peers_file" ;;
            esac
            if [ "$scenario" = cluster-disabled ]; then
                export AGENTDESK_DEPLOY_ALL_NODES=0
            fi
            expected_rc=0
            reason='Building release binary'
            ;;
        low-headroom-install|low-headroom-dashboard|low-headroom-fallback)
            export FAKE_FREE=14 ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS=1
            reason='mem-free'
            printf 'fixture-builder\n' >"$builder_file"
            export AGENTDESK_DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_TARGET_SHA="$EXPECTED_SHA"
            if [ "$scenario" = low-headroom-fallback ]; then
                export CORRUPT=hash AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=1 AGENTDESK_DEPLOY_BUILD_ANYWHERE=1
            fi
            REPO="$repo" SCRIPT_DIR="$repo/scripts" ADK_REL="$release" \
                DEPLOY_PEER_BINARY_SOURCE="$source" DEPLOY_BUILT_SOURCE_SHA="$EXPECTED_SHA" \
                DEPLOY_BUILD_PROFILE=release DEPLOY_SSH_CONNECT_TIMEOUT=1 \
                DEPLOY_BINARY_PLATFORM="$(REPO="$repo" _peer_binary_platform)" \
                _prepare_peer_binary peer "cd $repo" "$release" "$EXPECTED_SHA"
            eval "export $PEER_BINARY_ENV"
            expected_rc=0
            reason='verified; using signed release binary'
            if [ "$scenario" = low-headroom-dashboard ]; then
                export FAKE_IDLE=9
                rm -f "$release/dashboard/dist/.build-commit"
            elif [ "$scenario" = low-headroom-fallback ]; then
                expected_rc=1
                reason='mem-free'
            fi
            ;;
        low-headroom-source) export FAKE_FREE=14 ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS=1 ;;
        peer-leg-no-artifact)
            export AGENTDESK_DEPLOY_PEER_INVOCATION=1
            reason='DEPLOY_FAILED_PEER: no signed binary received'
            ;;
        *) fail "unknown entry case $scenario" ;;
    esac
    (cd "$repo" && bash "$entry" ${args[@]+"${args[@]}"}) >"$stdout" 2>&1 || rc=$?
    if [[ "$scenario" == detached-root-* ]]; then
        [ "$rc" = 0 ] && [ -f "$WORK/entry-helper-path" ] || fail "$scenario did not create a fixture helper"
        helper="$(cat "$WORK/entry-helper-path")"
        env -u TMUX -u AGENTDESK_ROOT_DIR -u AGENTDESK_DEPLOY_BUILD_ANYWHERE bash "$helper" >>"$stdout" 2>&1 || rc=$?
        cat "${helper%.sh}.log" >>"$stdout"
    fi
    if [ -n "${AGENTDESK_TEST_LOG_DIR:-}" ]; then
        mkdir -p "$AGENTDESK_TEST_LOG_DIR"
        cp "$stdout" "$AGENTDESK_TEST_LOG_DIR/$scenario.log"
        cp "$TRACE" "$AGENTDESK_TEST_LOG_DIR/$scenario.trace"
    fi
    [ "$rc" = "$expected_rc" ] && grep -q -- "$reason" "$stdout" \
        || fail "$scenario rc=$rc expected=$expected_rc: $(cat "$stdout" "$TRACE")"
    case "$scenario" in
        external-with-peers)
            cmp -s "$WORK/good-binary" "$release/bin/installed-fixture" || fail "$scenario did not install the external binary"
            grep -qx restart "$TRACE" || fail "$scenario did not reach activation"
            ! grep -Ex 'hostname|presync|transfer' "$TRACE" || fail "$scenario used the builder check or dispatched a peer"
            ;;
        detached-root-match|detached-root-override)
            grep -qx restart "$TRACE" || fail "$scenario did not reach activation"
            ;;
        reject-*)
            [ ! -s "$TRACE" ] && [ ! -d "$release/runtime/self_hosted_deploy" ] \
                || fail "$scenario reached deploy or generated a helper"
            ;;
        cluster-*)
            [ "$(grep -cx leader-build "$TRACE" || true)" = 1 ] || fail "$scenario expected one initiating build"
            grep -qx restart "$TRACE" || fail "$scenario did not complete the initiating deploy"
            if [ "$scenario" = cluster-default ]; then
                grep -q 'Cluster Deploy Complete' "$stdout" || fail "$scenario did not complete the peer leg"
                grep -qx transfer "$TRACE" || fail "$scenario did not transfer the signed binary"
                [ "$(grep -cx activate "$TRACE" || true)" = 1 ] || fail "$scenario did not activate exactly one peer"
                grep -qx peer-health "$TRACE" || fail "$scenario did not verify the peer verdict"
                cmp -s "$WORK/good-binary" "$PEER_ROOT/bin/agentdesk" || fail "$scenario installed different peer bytes"
            else
                ! grep -Ex 'presync|transfer|activate|peer-health' "$TRACE" || fail "$scenario dispatched a peer"
            fi
            ;;
        low-headroom-dashboard)
            grep -qx restart "$TRACE" || fail "$scenario did not reach activation"
            diff -r "$DASHBOARD_SOURCE" "$release/dashboard/dist.new" || fail "$scenario dashboard differs"
            ! grep -qx dependencies "$TRACE" || fail "$scenario reached dependency installation"
            ;;
        low-headroom-install)
            grep -qx restart "$TRACE" || fail "$scenario did not reach activation"
            ! grep -qx dependencies "$TRACE" || fail "$scenario installed dashboard dependencies"
            ! grep -qx hostname "$TRACE" || fail "$scenario checked the build host while installing a binary"
            ;;
        builder-unconfigured|builder-override)
            grep -qx restart "$TRACE" || fail "$scenario did not reach activation"
            ;;
        *) ! grep -Ex 'stage|restart' "$TRACE" || fail "$scenario reached local staging or restart" ;;
    esac
    [ "$(grep -cx build "$TRACE" || true)" = "$expected_builds" ] || fail "$scenario expected $expected_builds source builds"
    ! grep -Exq 'dashboard-(lint|build)' "$TRACE" || fail "$scenario unexpectedly built the dashboard"
    echo "PASS $scenario"
)

run_runner_case() (
    export RUNNER_FIXTURE=${1#runner-}
    unset AGENTDESK_DEPLOY_BINARY AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR
    : >"$TRACE"
    mkdir -p "$WORK/leader/bin/agentdesk.dSYM"
    echo old-symbols >"$WORK/leader/bin/agentdesk.dSYM/Info.plist"
    bash "$WORK/leader-driver.sh" "$1" >"$WORK/$1.log" 2>&1 || { cat "$WORK/$1.log"; fail "$1"; }
    grep -qx leader-sign "$TRACE" || fail "$1 did not stage for signing"
    if [ "$RUNNER_FIXTURE" = valid ]; then
        grep -qx runner-probe "$TRACE" || fail "$1 did not verify build-info"
        ! grep -qx leader-build "$TRACE" || fail "$1 built locally"
        grep -q runner-probe "$WORK/leader/bin/staged" || fail "$1 did not stage the verified runner image"
        [ "$(python3 "$ROOT/scripts/release_source.py" inspect "$WORK/leader/bin/staged.source.json" "$WORK/leader/bin/staged")" = "$EXPECTED_SHA aarch64-apple-darwin" ] || fail "$1 lost source proof"
        grep -qx runner-symbols "$WORK/leader/bin/agentdesk.dSYM/Info.plist" || fail "$1 kept older debug symbols"
    else
        grep -qx leader-build "$TRACE" || fail "$1 did not fall back"
        case "$RUNNER_FIXTURE" in
            bad-info) grep -qx runner-probe "$TRACE" || fail "$1 did not check usability" ;;
            *) ! grep -qx runner-probe "$TRACE" || fail "$1 ran unverified bytes" ;;
        esac
        case "$RUNNER_FIXTURE" in
            none|pending|failed|pr|branch|head|ordinary) ! grep -qx download "$TRACE" || fail "$1 downloaded an ineligible run" ;;
        esac
    fi
    echo "PASS $1"
)

run_scenario() {
    case "$1" in
        runner-*) run_runner_case "$1" ;;
        builder-*|cluster-*|external-*|detached-root-*|reject-*|low-headroom-*|peer-leg-no-artifact) run_entry_case "$1" ;;
        *) run_case "$1" ;;
    esac
}

if [ "$#" -gt 0 ]; then
    run_scenario "$1"
else
    count=0
    for scenario in runner-valid runner-wrong-commit runner-wrong-target runner-wrong-profile runner-tampered runner-linked runner-no-symbols runner-linked-symbols runner-bad-info runner-pending runner-none runner-failed runner-pr runner-branch runner-head runner-ordinary runner-download-failed success dashboard-hash dashboard-missing codesign-verbosity hash arch transfer stages size signature execute runtime toolchain os format source profile signature-meta optimized-hash concurrency detach leader-staged leader-live witness-mismatch unavailable launch-fail peer-platform head-target \
        cluster-default cluster-disabled cluster-no-file cluster-empty-file \
        builder-unconfigured builder-mismatch builder-override \
        external-with-peers external-explicit-cluster detached-root-mismatch detached-root-match detached-root-override \
        reject-peers-only reject-check-role \
        low-headroom-install low-headroom-source low-headroom-dashboard low-headroom-fallback no-fallback no-fallback-unavailable no-fallback-old-checkout \
        default-success fallback-value-not-one peer-leg-no-artifact; do
        run_scenario "$scenario"
        count=$((count + 1))
    done
    echo "peer transfer: $count passed, 0 failed, 0 skipped"
fi
