#!/usr/bin/env bash
# shellcheck disable=SC2034
set -euo pipefail
for _adk_deploy_arg in "$@"; do
    case "$_adk_deploy_arg" in
        --peers-only|--check-role)
            printf '✗ %s is no longer supported.\n' "$_adk_deploy_arg" >&2
            exit 2 ;;
    esac
    [ "$_adk_deploy_arg" = --help ] || continue
    cat <<'EOF'
Usage: deploy-release.sh [--all-nodes|--cluster] [--peer <alias>] [--fast] [--strict-prompts]
A populated peers file enables cluster deployment by default when building from source. The initiating node sends the signed binary to peers.
AGENTDESK_DEPLOY_ALL_NODES=0 selects a single-node deploy.
AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=1 explicitly enables peer source builds.
AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=1 requires a two-node guide update.
AGENTDESK_DEPLOY_FORCE_FULL=1 selects a full binary deployment for recovery.
EOF
    exit 0
done
unset _adk_deploy_arg
. "$(dirname "$0")/lib/deploy_allow_degraded.sh"
. "$(dirname "$0")/lib/deploy_preexisting_degraded.sh"
. "$(dirname "$0")/lib/deploy_peer_verdict.sh"
_deploy_allow_degraded_validate "$@" || exit 2
# --strict-prompts: prompt 0건 = inspection unavailable(exit 2); release deploy stops.
# Under a build-token holder, refuse before detach and the deploy lock: waiting for the lock
# would deadlock against a deploy that holds it and waits for the token. Only 73 refuses.
if [ -n "${ADK_BUILD_TOKEN_HOLDER:-}" ]; then
    _adk_nested_rc=0
    python3 "$(dirname "$0")/build_token.py" --refuse-if-nested || _adk_nested_rc=$?
    if [ "$_adk_nested_rc" -eq 73 ]; then
        echo "✗ Refusing release deploy: an ancestor holds the build token; run deploy-release.sh unwrapped" >&2
        exit 73
    fi
fi
# --- macOS: always run detached (decouple from the invoking shell/session) ---
# On macOS the deploy restarts the release dcserver mid-run. When invoked from a
# tmux/agent session's shell, that restart can perturb the caller and, worse,
# tie the deploy's lifetime to a session that is itself being restarted. Re-exec
# under nohup, detached from the controlling terminal and job table, so the
# deploy always runs to completion independently of the caller. Opt out with
# AGENTDESK_DEPLOY_NO_DETACH=1 (e.g. to stream logs in the foreground).
if [[ "$(uname)" == "Darwin" \
      && "${AGENTDESK_DEPLOY_DETACHED:-0}" != "1" \
      && "${AGENTDESK_DEPLOY_NO_DETACH:-0}" != "1" ]]; then
    _adk_deploy_log="${AGENTDESK_DEPLOY_LOG:-$HOME/.adk/release/logs/deploy-release.$$.log}"
    mkdir -p "$(dirname "$_adk_deploy_log")" 2>/dev/null || true
    AGENTDESK_DEPLOY_DETACHED=1 nohup "$0" "$@" >"$_adk_deploy_log" 2>&1 </dev/null &
    _adk_deploy_pid=$!
    disown "$_adk_deploy_pid" 2>/dev/null || true
    echo "▸ [detach] macOS deploy re-launched detached (pid ${_adk_deploy_pid})"
    echo "▸ [detach] log: ${_adk_deploy_log}"
    exit 0
fi

# ENV (operator-overridable; defaults preserve current behavior):
#   AGENTDESK_BUNDLE_ID         codesign --identifier value (default: com.itismyfield.agentdesk)
#   AGENTDESK_DCSERVER_LABEL    release launchd plist Label / file basename.
#                               Read by the Rust dcserver as well — use this to keep
#                               launchd label and plist filename in sync across both sides.
#                               (default: com.agentdesk.release)
#   AGENTDESK_PLIST_REL         Deprecated alias for AGENTDESK_DCSERVER_LABEL; honored as
#                               fallback when AGENTDESK_DCSERVER_LABEL is unset.
#   OBSIDIAN_VAULT_ROOT         Obsidian vault root used for agent prompt staging
#                               (default: $HOME/ObsidianVault; full source path is
#                               $OBSIDIAN_VAULT_ROOT/RemoteVault/adk-config/agents)
#   AGENTDESK_OBSIDIAN_AGENTS_SRC
#                               Full override for the agent prompt source directory.
#                               Takes precedence over OBSIDIAN_VAULT_ROOT when set.
# Additional AGENTDESK_* env vars (codesign, lock, peers, freshness, …) are
# defined inline below — search for "${AGENTDESK_" to enumerate them.
# Source safety overrides:
#   AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1  allow deploying a HEAD that is not
#                                      exactly origin/main.
#   AGENTDESK_DEPLOY_ALLOW_DIRTY=1     allow deploying with local changes.
#   AGENTDESK_DEPLOY_TARGET_SHA=<sha>  deploy this CI-Main-green origin/main ancestor, not the tip.
# Cluster schema order: Postgres is shared and an old binary cannot boot on a
# schema newer than it embeds. Cluster peers install the signed binary for the
# pinned source. A deploy that advances the schema deploys the single
# peer BEFORE this node migrates or restarts, and without --all-nodes it is refused
# when peers exist.
#   AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=1  skip that pin and order (peers
#                                      may be left unable to boot until redeployed).
#   AGENTDESK_DEPLOY_SKIP_FRESHNESS=1  skip both source-identity and remote
#                                      freshness gates for an intentional
#                                      offline/emergency deploy. In this mode,
#                                      dashboard dependencies are reused only
#                                      when their installed lock exactly matches
#                                      package-lock.json; no npm network access
#                                      or destructive clean install is attempted.
#   AGENTDESK_DEPLOY_FAST=1            opt into the release-fast Cargo profile
#                                      for lower-latency dev-loop deploys.
# Resource-contention pre-flight (#4255 — runs on every node before the build):
#   AGENTDESK_DEPLOY_MAX_LOADAVG           1-min load-average ceiling; over it the
#                                          deploy refuses. Default: 1.5 × logical
#                                          CPU count (e.g. 21.0 on a 14-core box).
#                                          The load probe is SKIPPED (fail-open) if
#                                          the CPU count is unreadable and no
#                                          explicit ceiling is set.
#   AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL macOS memory-pressure ceiling
#                                          (kern.memorystatus_vm_pressure_level:
#                                          1=normal 2=warn 4=critical). Refuse when
#                                          the level is >= this. Default: 4.
#   AGENTDESK_DEPLOY_HIGH_CPU_PCT           ps %CPU at/above which a non-deploy
#                                          process (own process group excluded) is
#                                          flagged by pid/name. Default: 90.
#   AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO      a flagged process refuses ON ITS OWN
#                                          (no corroboration) when it is a SUSTAINED
#                                          runaway: cumulative-CPU / elapsed >= this
#                                          ratio (the 07-07 zombie-ugrep shape, a
#                                          single core never moves loadavg on a
#                                          many-core box). Default: 0.8. Otherwise a
#                                          lone hot process is advisory unless
#                                          corroborated by load-over-ceiling or
#                                          memory pressure at/above the block level.
#   AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED    seconds a process must have lived before
#                                          the runaway rule applies — spares a fresh
#                                          legitimate burst (a rust-analyzer reindex
#                                          begun 90 s ago has ratio ~1 but is not a
#                                          zombie). Default: 600.
#   AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=1
#                                          escape hatch — proceed past a failed
#                                          resource pre-flight (findings are still
#                                          printed, downgraded to warnings).
# Post-deploy functional smoke (#4262 — always fail-open after DEPLOY_OK):
#   AGENTDESK_POST_DEPLOY_SMOKE_RELAY_CELL  configured TUI E2E cell for the
#                                          single E-1 relay round-trip
#                                          (default: claude-tui). A Claude
#                                          cell here also runs E-50.
#   AGENTDESK_POST_DEPLOY_SMOKE_CODEX_CELL  Codex E2E cell for E-51 (default:
#                                          codex-tui; unconfigured = skipped).
#   AGENTDESK_POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S
#                                          hard cap for the E-51 turn + !clear
#                                          run (default: 150 s). E-50 is capped
#                                          at 60 s per scenario prompt turn.
#   AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S
#                                          bounded wait for startup recovery to
#                                          report fully_recovered before wedge
#                                          evaluation and relay injection
#                                          (default: 600 seconds; a
#                                          timeout records a not-evaluated
#                                          coverage note, never a FAIL).
#   AGENTDESK_POST_DEPLOY_SMOKE_LOG_LINES   recent dcserver log sample size
#                                          (default: 500 lines).
#   AGENTDESK_POST_DEPLOY_SMOKE_WARN_LIMIT  fail-closed WARN count considered
#                                          abnormal (default: 5 in the bounded
#                                          sample; one WARN never flags).
#   AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE
#                                          default: off. Set to literal
#                                          "confirmed" only when an operator
#                                          accepts live issue creation for a
#                                          confirmed regression. Failures always
#                                          write a local draft regardless.

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=_defaults.sh
. "$SCRIPT_DIR/_defaults.sh"
. "$SCRIPT_DIR/_deploy_policy_generation.sh"
ADK_REL="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"
POST_DEPLOY_SMOKE_SCOPE="${AGENTDESK_POST_DEPLOY_SMOKE_SCOPE:-full}"
case "$POST_DEPLOY_SMOKE_SCOPE" in
    full|api) ;;
    *) echo "AGENTDESK_POST_DEPLOY_SMOKE_SCOPE must be full or api" >&2; exit 2 ;;
esac
POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not run: wedge check did not execute"
# Set before the health gates: their channels are the deploy-nonblocking reader alarms.
POST_DEPLOY_SMOKE_RELAY_CELL="${AGENTDESK_POST_DEPLOY_SMOKE_RELAY_CELL:-claude-tui}"
POST_DEPLOY_SMOKE_CODEX_TURNS_CELL="${AGENTDESK_POST_DEPLOY_SMOKE_CODEX_CELL:-codex-tui}"
# The Rust dcserver reads AGENTDESK_DCSERVER_LABEL for the plist Label; honor it first
# so launchd Label and plist filename never diverge when the operator overrides one side.
PLIST_REL="${AGENTDESK_DCSERVER_LABEL:-${AGENTDESK_PLIST_REL:-com.agentdesk.release}}"
BUNDLE_ID="${AGENTDESK_BUNDLE_ID:-com.itismyfield.agentdesk}"
REL_LAUNCHD_ENV_FILE="$ADK_REL/config/launchd.env"
REPO="${AGENTDESK_REPO_DIR:-}"
if [ -z "$REPO" ]; then
    REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
fi
if [ ! -d "$REPO" ]; then
    echo "✗ Repo not found: $REPO"
    exit 1
fi
REPO="$(cd "$REPO" && pwd)"
REPORT_CHANNEL_ID="${AGENTDESK_REPORT_CHANNEL_ID:-}"
REPORT_PROVIDER="${AGENTDESK_REPORT_PROVIDER:-}"
DEPLOY_DETACHED_CHILD="${AGENTDESK_DEPLOY_DETACHED_CHILD:-0}"
DEPLOY_LOG_PATH="${AGENTDESK_DEPLOY_LOG_PATH:-}"
DEPLOY_TEST_MODE="${AGENTDESK_DEPLOY_TEST_MODE:-0}"
DEPLOY_DELAY_SECS="${AGENTDESK_DEPLOY_DELAY_SECS:-2}"
DEPLOY_HEALTH_RETRIES="${AGENTDESK_DEPLOY_HEALTH_RETRIES:-60}"
DEPLOY_HEALTH_DELAY_SECS="${AGENTDESK_DEPLOY_HEALTH_DELAY_SECS:-2}"
DEPLOY_LOCK_FILE="${AGENTDESK_DEPLOY_LOCK_FILE:-$ADK_REL/runtime/deploy-release.lock}"
DEPLOY_LOCK_TIMEOUT_SECS="$(python3 "$SCRIPT_DIR/build_token.py" --validate-deploy-lock-timeout "${AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS:-1800}")"
DEPLOY_MKDIR_LOCK_DIR=""
CODESIGN_IDENTITY="${AGENTDESK_CODESIGN_IDENTITY:-Developer ID Application: Wonchang Oh (A7LJY7HNGA)}"
ALLOW_ADHOC_RELEASE_SIGN="${AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN:-0}"
CODESIGN_KEYCHAIN_OP_REF="${AGENTDESK_CODESIGN_KEYCHAIN_OP_REF:-}"
CODESIGN_KEYCHAIN_NAME="${AGENTDESK_CODESIGN_KEYCHAIN_NAME:-$HOME/Library/Keychains/login.keychain-db}"
RESOLVED_RELEASE_SIGNING_MODE=""
DASHBOARD_SOURCE=""
STAGED_BINARY=""
SOURCE_RECORD=""
CENSUS_DOWNLOAD_DIR=""
POLICIES_STAGED=""
LAUNCHD_MIGRATED_STAGED=""
RELEASE_ROOT_SCRIPTS_STAGED=""
PG_TUNNEL_PREFLIGHT_PID=""
PG_TUNNEL_PREFLIGHT_CONNINFO_DIR=""
PG_TUNNEL_PREFLIGHT_PASSWORD_FILE=""
MIGRATION_FLOOR_ARMED=0
PG_TUNNEL_ROLLBACK_ARMED=0
PG_TUNNEL_ROLLBACK_DIR=""
PG_TUNNEL_ROLLBACK_JOB_LOADED=0
PG_TUNNEL_ROLLBACK_MANUAL_KIND="none"
PG_TUNNEL_ROLLBACK_MANUAL_CONFIG=""
PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE=""
PG_TUNNEL_ROLLBACK_RESTORE_CONFIG=0
DEPLOY_ALL_NODES="${AGENTDESK_DEPLOY_ALL_NODES:-0}"
DEPLOY_PEERS_OVERRIDE=()
DEPLOY_PEERS_FILE="${AGENTDESK_DEPLOY_PEERS_FILE:-$ADK_REL/config/deploy-peers.txt}"
DEPLOY_PEER_INVOCATION="${AGENTDESK_DEPLOY_PEER_INVOCATION:-0}"
# Schema-order state: running/unresolved keep the staged binary on exit; failed
# after the schema advanced still finishes this node and then exits non-zero.
SCHEMA_PEERS_FIRST_STATE=""
SCHEMA_PEERS_FIRST_FAILED=0
PEER_LEG_LAUNCHED=0
PEER_VERDICT_MARKER="unknown"
DEPLOY_BUILT_SOURCE_SHA=""
DEPLOY_CI_GREEN_SHA=""
DEPLOY_FAST="${AGENTDESK_DEPLOY_FAST:-0}"
# Optional CI-green commit to deploy instead of the origin/main tip. A prebuilt
# binary is refused with it because nothing ties that binary to the target commit.
DEPLOY_TARGET_SHA="${AGENTDESK_DEPLOY_TARGET_SHA:-}"
if [ -n "$DEPLOY_TARGET_SHA" ] && ! [[ "$DEPLOY_TARGET_SHA" =~ ^[0-9a-f]{40}$ ]]; then
    echo "✗ AGENTDESK_DEPLOY_TARGET_SHA must be a full 40-character lowercase hex commit SHA; got '${DEPLOY_TARGET_SHA}'"
    exit 2
elif [ -n "$DEPLOY_TARGET_SHA" ] && [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
    echo "✗ AGENTDESK_DEPLOY_TARGET_SHA cannot be combined with AGENTDESK_DEPLOY_BINARY; build the target from source"
    exit 2
fi
# #4348 Defect 3: bound the peer SSH connection phase so an unreachable mDNS
# alias (e.g. mac-book.local not resolving) fails fast instead of hanging the
# whole cluster deploy. Only the connect is bounded; a reachable peer's long
# remote build is unaffected.
DEPLOY_SSH_CONNECT_TIMEOUT="${AGENTDESK_DEPLOY_SSH_CONNECT_TIMEOUT:-10}"
# Peer build duration is not measured by this script. Keep a conservative
# 30-minute observation window so release builds have room to finish, while a
# lost detached helper still reaches a red verdict. Five seconds limits repeated
# SSH/API pressure without making a completed peer wait long for recognition.
DEPLOY_PEER_VERDICT_TIMEOUT_SECS="${AGENTDESK_DEPLOY_PEER_VERDICT_TIMEOUT_SECS:-1800}"
DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS="${AGENTDESK_DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS:-5}"
# Peer legs wait this long for the runtime to boot before requesting a restart;
# a standby can sit out the 90s gateway yield grace first, so allow twice that.
DEPLOY_PEER_BOOT_WAIT_SECS="${AGENTDESK_DEPLOY_PEER_BOOT_WAIT_SECS:-180}"

# Parse flags non-destructively into shell vars + env so that the lock-acquire
# re-exec (lockf/flock pass-through) and the detached-helper tmux script both
# see the same configuration without us having to reconstruct $@.
DEPLOY_STRICT_PROMPTS=0
PARSED_ARGS=()
_idx=0
_args=("$@")
while [ "$_idx" -lt "${#_args[@]}" ]; do
    case "${_args[$_idx]}" in
        --strict-prompts)
            DEPLOY_STRICT_PROMPTS=1
            PARSED_ARGS+=("${_args[$_idx]}") ;;
        --fast)
            DEPLOY_FAST=1
            export AGENTDESK_DEPLOY_FAST=1
            ;;
        --all-nodes|--cluster)
            DEPLOY_ALL_NODES=1
            export AGENTDESK_DEPLOY_ALL_NODES=1
            ;;
        --peer)
            _idx=$((_idx + 1))
            [ "$_idx" -lt "${#_args[@]}" ] || { echo "✗ --peer requires a value"; exit 2; }
            DEPLOY_PEERS_OVERRIDE+=("${_args[$_idx]}")
            if [ -n "${AGENTDESK_DEPLOY_PEERS:-}" ]; then
                AGENTDESK_DEPLOY_PEERS="${AGENTDESK_DEPLOY_PEERS},${_args[$_idx]}"
            else
                AGENTDESK_DEPLOY_PEERS="${_args[$_idx]}"
            fi
            export AGENTDESK_DEPLOY_PEERS
            ;;
        *)
            PARSED_ARGS+=("${_args[$_idx]}") ;;
    esac
    _idx=$((_idx + 1))
done
unset _idx _args
if [ "${#PARSED_ARGS[@]}" -gt 0 ]; then
    set -- "${PARSED_ARGS[@]}"
else
    set --
fi

case "$DEPLOY_FAST" in
    1|true|TRUE|yes|YES) DEPLOY_FAST=1 ;;
    *) DEPLOY_FAST=0 ;;
esac
DEPLOY_BUILD_PROFILE="release"
if [ "$DEPLOY_FAST" = "1" ]; then
    DEPLOY_BUILD_PROFILE="release-fast"
    export AGENTDESK_DEPLOY_FAST=1
fi

if [ "${AGENTDESK_DEPLOY_LOCK_HELD:-0}" != "1" ]; then
    echo "═══ ADK Deploy → Release ═══"
fi

. "$SCRIPT_DIR/lib/deploy_sign_config.sh"
. "$SCRIPT_DIR/lib/deploy_source.sh"
. "$SCRIPT_DIR/lib/deploy_rollback.sh"
. "$SCRIPT_DIR/lib/deploy_pg_tunnel.sh"
. "$SCRIPT_DIR/lib/deploy_peers.sh"
. "$SCRIPT_DIR/lib/deploy_schema_order.sh"
. "$SCRIPT_DIR/lib/deploy_lock.sh"
. "$SCRIPT_DIR/lib/deploy_assets.sh"
. "$SCRIPT_DIR/lib/deploy_smoke_core.sh"
. "$SCRIPT_DIR/lib/deploy_smoke_e2e.sh"
. "$SCRIPT_DIR/lib/deploy_smoke_result.sh"

_clean_release_build_cache_after_staging() {
    [ "${AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP:-0}" != "1" ] || return 0
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "${PEER_BINARY_ACCEPTED:-0}" != 1 ] || return 0

    local -a clean_cmd
    echo "▸ Cleaning ${DEPLOY_BUILD_PROFILE} build cache after staging binary (under build token)..."
    if [ "$DEPLOY_BUILD_PROFILE" = "release" ]; then
        clean_cmd=(cargo clean --release)
    else
        clean_cmd=(cargo clean --profile "$DEPLOY_BUILD_PROFILE")
    fi
    # Cleanup is optional, so a busy token costs a short wait and a skip, not the deploy.
    if (cd "$REPO" && ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS=60 python3 scripts/build_token.py -- "${clean_cmd[@]}"); then
        echo "  ✓ ${DEPLOY_BUILD_PROFILE} build cache cleaned"
    else
        echo "⚠ cargo clean for ${DEPLOY_BUILD_PROFILE} failed; continuing with staged release artifact"
    fi
}

_cleanup_on_exit() {
    local status=${1:-$?}
    trap - EXIT
    trap '' INT TERM
    _cleanup_owned_pg_tunnel_preflight
    if [ "$status" -ne 0 ]; then
        _rollback_pg_tunnel_migration || true
        _cleanup_owned_pg_tunnel_preflight
    fi
    # #3858: if the binary was promoted (ROLLBACK_ARMED) but the deploy never
    # reached DEPLOY_OK, restore the last-known-good binary and restart BEFORE the
    # staging cleanup below. This catches ANY non-zero exit after promotion — an
    # unguarded post-promotion command under `set -e`, not only the explicit
    # health-check branch — so a crash-on-boot binary can never stay live (#3858).
    if [ "${ROLLBACK_ARMED:-0}" = 1 ] && [ "${DEPLOY_OK:-0}" != 1 ]; then
        _rollback_release_binary
    fi
    # Aborted past the floor without promoting: recover, or preserve what boots.
    if [ "${MIGRATION_FLOOR_ARMED:-0}" = 1 ] && [ "${ROLLBACK_ARMED:-0}" != 1 ] \
        && [ "${DEPLOY_OK:-0}" != 1 ]; then
        _recover_or_preserve_past_migration_floor
    fi
    # A peer leg that may still migrate leaves the schema unknown: keep, but do not
    # install, the binary that can boot on it.
    case "${SCHEMA_PEERS_FIRST_STATE:-}" in
        running|unresolved)
            if [ "${DEPLOY_OK:-0}" != 1 ] && [ "${MIGRATION_FLOOR_ARMED:-0}" != 1 ]; then
                _preserve_staged_binary_for_recovery || true
            fi
            ;;
    esac
    if [ -n "${STAGED_BINARY:-}" ]; then
        rm -f "$STAGED_BINARY" "$STAGED_BINARY.source.json" 2>/dev/null || true
    fi
    [ -z "${SOURCE_RECORD:-}" ] || rm -f "$SOURCE_RECORD" 2>/dev/null || true
    if [ -n "${CENSUS_DOWNLOAD_DIR:-}" ]; then
        python3 -c 'import shutil, sys; shutil.rmtree(sys.argv[1], ignore_errors=True)' "$CENSUS_DOWNLOAD_DIR" || true
    fi
    if [ -n "${POLICIES_STAGED:-}" ] && [ -d "$POLICIES_STAGED" ]; then
        rm -rf "$POLICIES_STAGED" 2>/dev/null || true
    fi
    if [ -n "${LAUNCHD_MIGRATED_STAGED:-}" ] && [ -d "$LAUNCHD_MIGRATED_STAGED" ]; then
        rm -rf "$LAUNCHD_MIGRATED_STAGED" 2>/dev/null || true
    fi
    if [ -n "${RELEASE_ROOT_SCRIPTS_STAGED:-}" ] && [ -d "$RELEASE_ROOT_SCRIPTS_STAGED" ]; then
        rm -rf "$RELEASE_ROOT_SCRIPTS_STAGED" 2>/dev/null || true
    fi
    if [ -n "${DEPLOY_MKDIR_LOCK_DIR:-}" ] && [ -d "$DEPLOY_MKDIR_LOCK_DIR" ]; then
        rm -rf "$DEPLOY_MKDIR_LOCK_DIR" 2>/dev/null || true
    fi
    [ -z "${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}" ] || _cleanup_peer_binary
    _emit_terminal_deploy_marker "$status"
    _finalize_detached_helper "$status"
}

_handle_cleanup_signal() {
    local status=$1
    _cleanup_on_exit "$status"
    exit "$status"
}

trap _cleanup_on_exit EXIT
trap '_handle_cleanup_signal 130' INT
trap '_handle_cleanup_signal 143' TERM

_select_peer_binary() {
    PEER_BINARY_ACCEPTED=0
    local head started="$SECONDS"
    if [ -z "${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}" ]; then
        [ "${DEPLOY_PEER_INVOCATION:-0}" = 1 ] && [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ] || return 0
        PEER_BINARY_FAILURE="no signed binary received"
    elif [ "${DEPLOY_PEER_INVOCATION:-0}" != 1 ]; then
        PEER_BINARY_FAILURE="not a peer invocation"
    else
        head="$(git -C "$REPO" rev-parse HEAD)" || head=""
        if [ -z "$head" ] || [ "$head" != "${DEPLOY_TARGET_SHA:-}" ]; then
            PEER_BINARY_FAILURE="head/target mismatch: head=${head:-unavailable} target=${DEPLOY_TARGET_SHA:-unset}"
        elif _verify_peer_binary "$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR" "$head"; then
            SOURCE_BINARY="$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR/agentdesk"
            PEER_BINARY_ACCEPTED=1
        fi
    fi
    if [ "$PEER_BINARY_ACCEPTED" = 1 ]; then
        echo "✓ [peer-binary] verified; using signed release binary (source=$head)"
    else
        _cleanup_peer_binary
        if [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ]; then
            echo "✗ DEPLOY_FAILED_PEER: $PEER_BINARY_FAILURE" >&2
            return 1
        fi
        echo "▸ [peer-binary] fallback: $PEER_BINARY_FAILURE; building on peer"
    fi
    echo "▸ [timing] phase=peer-verify seconds=$((SECONDS - started)) accepted=$PEER_BINARY_ACCEPTED"
}

if [ -z "${AGENTDESK_DEPLOY_ALL_NODES:-}" ] && [ "$DEPLOY_PEER_INVOCATION" != 1 ] \
    && [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
    configured_peers="$(_read_deploy_peers_file)"
    [ -z "$configured_peers" ] || DEPLOY_ALL_NODES=1
    unset configured_peers
fi

if [ "$DEPLOY_PEER_INVOCATION" = 1 ]; then
    export AGENTDESK_RESTART_REPORT_ORIGIN=
else
    export AGENTDESK_RESTART_REPORT_ORIGIN="${AGENTDESK_RESTART_REPORT_ORIGIN-$(_restart_report_origin "$ADK_REL")}"
fi

if _self_hosted_release_session; then
    _spawn_detached_helper "$@"
    exit 0
fi

_acquire_release_deploy_lock "$@"
DEPLOY_RUN_STARTED="$SECONDS"
. "$SCRIPT_DIR/lib/deploy_runtime_guide.sh" && _dispatch_runtime_guide_deploy || exit 1

_preflight_release
_select_release_source
if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "$PEER_BINARY_ACCEPTED" != 1 ]; then
    if [ "${AGENTDESK_DEPLOY_BUILD_ANYWHERE:-0}" != 1 ] && [ -f "$ADK_REL/config/deploy-builder.txt" ]; then
        deploy_builder="$(sed -nE 's/[[:space:]]*#.*$//; s/^[[:space:]]+//; s/[[:space:]]+$//; /^$/d; p; q' \
            "$ADK_REL/config/deploy-builder.txt")"
        if [ -n "$deploy_builder" ] && [ "$(hostname -s)" != "$deploy_builder" ]; then
            printf '✗ Source builds are restricted to %s. Run deploy-release.sh on %s to send its binary to this host.\n' \
                "$deploy_builder" "$deploy_builder" >&2
            exit 1
        fi
    fi
    _preflight_resource_contention canonical-build-token || exit 1
    SOURCE_BINARY="$(_resolve_default_release_binary "$DEPLOY_BUILD_PROFILE")"
    export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-15G}"
    if setup_sccache_env; then
        echo "▸ sccache cache: $SCCACHE_DIR (size $SCCACHE_CACHE_SIZE)"
    else
        echo "⚠ sccache not found in PATH; continuing without rustc wrapper"
        echo "  Install it first for faster release builds (for example: brew install sccache)"
        echo "  See docs/ci/sccache-setup.md"
        # Explicitly clear any rustc-wrapper coming from .cargo/config.toml so we
        # don't fail the build when the binary is missing.
        export RUSTC_WRAPPER=""
        export CARGO_BUILD_RUSTC_WRAPPER=""
    fi
    # Cap token wait duration by the deploy-lock wait; this is not a shared absolute deadline.
    # An explicit operator override still wins.
    export ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS="${ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS:-$DEPLOY_LOCK_TIMEOUT_SECS}"
    SOURCE_RECORD="$(mktemp "${TMPDIR:-/tmp}/agentdesk-release-source.XXXXXX")"
    RELEASE_RUST_TARGET="$(cd "$REPO" && rustc -vV | sed -n 's/^host: //p')"
    if [ "$DEPLOY_BUILD_PROFILE" = "release" ]; then
        echo "▸ Building release binary..."
        # Recheck under the token: unwrapped/residual builders are still unsafe (#5818).
        (cd "$REPO" && python3 "$SCRIPT_DIR/build_token.py" \
            --release-source "$SOURCE_BINARY" "$SOURCE_RECORD" "$RELEASE_RUST_TARGET" -- bash -c \
            '. "$1"; shift; _preflight_resource_contention || exit 1; exec "$@"' \
            bash "$SCRIPT_DIR/_defaults.sh" cargo build --release --bin agentdesk)
    else
        echo "▸ Building ${DEPLOY_BUILD_PROFILE} binary (opt-in fast deploy profile)..."
        (cd "$REPO" && python3 "$SCRIPT_DIR/build_token.py" \
            --release-source "$SOURCE_BINARY" "$SOURCE_RECORD" "$RELEASE_RUST_TARGET" -- bash -c \
            '. "$1"; shift; _preflight_resource_contention || exit 1; exec "$@"' \
            bash "$SCRIPT_DIR/_defaults.sh" cargo build --profile "$DEPLOY_BUILD_PROFILE" --bin agentdesk)
    fi
    # Cargo tracks embedded migration inputs via build.rs. The freshness gate
    # below is mtime-based, and a successful current-HEAD cargo build can still
    # reuse an existing artifact, so align the mtime after build.
    [ -e "$SOURCE_BINARY" ] && touch "$SOURCE_BINARY"
fi
# The binary itself reports its O ledger reader; refuse before anything is staged.
if _binary_would_revert_o_ledger "$SOURCE_BINARY"; then
    echo "✗ O ledger floor refuses this build's incompatible reader" >&2
    exit 1
fi

if _binary_would_revert_o_child_store "$SOURCE_BINARY"; then
    echo "✗ O child store floor refuses this build's incomplete child-output capability" >&2
    exit 1
fi

_stage_release_dashboard
_stage_release_prompts
_stage_release_assets

# Wait for active turns to finish before stopping the server.
# dcserver SIGTERM preserves turn state (#43e3cacc): tmux sessions stay alive
# and the watcher silent-reattaches after restart. What the drain gate guards
# against is mid-stream output truncation to Discord during the SIGTERM window.
# #899: the default is now AGENTDESK_SKIP_TURN_DRAIN=1 (bypass) — in practice
# every self-hosted promotion carries a live turn (the operator agent's own
# turn), so blocking on drain is a near-permanent false-negative; the brief
# stream hiccup is acceptable and #826/#896 already guarantee recovery via
# watcher silent-reattach + inflight rebind. Set AGENTDESK_SKIP_TURN_DRAIN=0
# to force the classic drain-wait when a clean restart is genuinely required.
# REL_PORT already assigned earlier for the zero-inflight gate.
if ! wait_for_live_turns_to_drain_or_fail "release" "$PLIST_REL" "$REL_PORT" 120 2; then
    exit 1
fi

# Source binary pre-flight — validate BEFORE bootout so a stale or missing
# build aborts without leaving release down.
if [ ! -x "$SOURCE_BINARY" ]; then
    echo "✗ Source binary missing or not executable: $SOURCE_BINARY"
    printf '  Build first: (cd %q && python3 %q -- cargo build --profile %q --bin agentdesk)\n' \
        "$REPO" "$SCRIPT_DIR/build_token.py" "$DEPLOY_BUILD_PROFILE"
    exit 1
fi

# Binary freshness check — reject deploying a binary built before the current HEAD.
# An older binary may miss embedded migrations (sqlx::migrate! is a compile-time
# macro) or code changes, leading to runtime migration-mismatch errors. Opt out
# with AGENTDESK_DEPLOY_SKIP_FRESHNESS=1 when intentional (e.g. bisecting, or
# when AGENTDESK_DEPLOY_BINARY points at a validated artifact from elsewhere).
if [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] && [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "$PEER_BINARY_ACCEPTED" != 1 ]; then
    HEAD_EPOCH=$(git -C "$REPO" log -1 --format=%ct 2>/dev/null || echo 0)
    BIN_EPOCH=$(stat -f %m "$SOURCE_BINARY" 2>/dev/null || stat -c %Y "$SOURCE_BINARY" 2>/dev/null || echo 0)
    if [ "$BIN_EPOCH" -lt "$HEAD_EPOCH" ]; then
        HEAD_SHORT=$(git -C "$REPO" log -1 --format=%h 2>/dev/null || echo "?")
        BIN_MTIME_HUMAN=$(stat -f '%Sm' "$SOURCE_BINARY" 2>/dev/null || stat -c '%y' "$SOURCE_BINARY" 2>/dev/null || echo "?")
        HEAD_HUMAN=$(git -C "$REPO" log -1 --format='%ai' 2>/dev/null || echo "?")
        echo "✗ Binary is older than current HEAD (${HEAD_SHORT}):"
        echo "    binary mtime: ${BIN_MTIME_HUMAN}"
        echo "    HEAD commit:  ${HEAD_HUMAN}"
        printf '  Rebuild: (cd %q && python3 %q -- cargo build --profile %q --bin agentdesk)\n' \
            "$REPO" "$SCRIPT_DIR/build_token.py" "$DEPLOY_BUILD_PROFILE"
        echo "  Or override with"
        echo "  AGENTDESK_DEPLOY_SKIP_FRESHNESS=1 when intentional."
        exit 1
    fi
fi

_assert_release_binary_runtime_surface

if [ -f "$REL_LAUNCHD_ENV_FILE" ]; then
    echo "▸ Applying release launchd env for doctor preflight..."
    _apply_launchd_env_file_to_shell "$REL_LAUNCHD_ENV_FILE"
fi

echo "▸ Preflight PostgreSQL migration integrity via doctor..."
_doctor_postgres_preflight "Doctor preflight"

# Copy and sign the binary before stopping release. This keeps a missing
# certificate or failed codesign from taking down a healthy dcserver.
echo "▸ Staging signed binary from $SOURCE_BINARY..."
STAGED_BINARY="$(_staged_deploy_binary_path)"
cp "$SOURCE_BINARY" "$STAGED_BINARY"
chmod +x "$STAGED_BINARY"
xattr -d com.apple.provenance "$STAGED_BINARY" 2>/dev/null || true
STAGED_SOURCE_ID=""
if [ "${PEER_BINARY_ACCEPTED:-0}" = 1 ]; then
    STAGED_SOURCE_ID="$(python3 "$SCRIPT_DIR/release_source.py" inspect \
        "$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR/manifest.json" "$STAGED_BINARY" --peer)"
elif [ -n "$SOURCE_RECORD" ]; then
    STAGED_SOURCE_ID="$(python3 "$SCRIPT_DIR/release_source.py" inspect "$SOURCE_RECORD" "$STAGED_BINARY")"
fi
sign_binary_with_fallback "$STAGED_BINARY"
if [ -n "$STAGED_SOURCE_ID" ]; then
    python3 "$SCRIPT_DIR/release_source.py" seal "$STAGED_BINARY" \
        "${STAGED_SOURCE_ID%% *}" "${STAGED_SOURCE_ID#* }"
fi
_cleanup_peer_binary
DEPLOY_PEER_BINARY_SOURCE="$STAGED_BINARY"
echo "▸ [timing] phase=release-staging seconds=$((SECONDS - STAGING_PHASE_STARTED))"
ACTIVATION_PHASE_STARTED="$SECONDS"
_clean_release_build_cache_after_staging
_prepare_release_runtime_guide || exit 1

# Fetch optional evidence while the previous runtime is still serving.
if [ -z "${AGENTDESK_CENSUS_EVIDENCE_DIR:-}" ]; then
    if ! CENSUS_DOWNLOAD_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-census.XXXXXX" 2>/dev/null)"; then
        echo "▸ Census attestation skipped: could not create evidence download directory" >&2
    elif census_run="$(python3 -B "$SCRIPT_DIR/package_release.py" download-census "$REPO" "$CENSUS_DOWNLOAD_DIR")"; then
        export AGENTDESK_CENSUS_EVIDENCE_DIR="$CENSUS_DOWNLOAD_DIR"
        export AGENTDESK_CENSUS_CI_RUN_ID="${census_run% *}"
        export AGENTDESK_CENSUS_CI_RUN_ATTEMPT="${census_run#* }"
    fi
fi

# ── Fail-closed PostgreSQL tunnel migration (#4378) ───────────────────────────
# Prove the new remote Unix-socket route on an alternate local port, then replace
# and prove the canonical launchd route before dcserver is stopped. A missing
# machine-local config is a node gate; a present but invalid or unusable config
# aborts without disrupting dcserver.
PG_TUNNEL_LABEL="com.agentdesk.pg-tunnel"
PG_TUNNEL_PLIST_PATH="$HOME/Library/LaunchAgents/$PG_TUNNEL_LABEL.plist"
PG_TUNNEL_BIN="$ADK_REL/bin/pg-tunnel.sh"
PG_TUNNEL_CONFIG="$ADK_REL/config/pg-tunnel.env"
PG_TUNNEL_LAUNCHD_DOMAIN="$(_launchd_domain)"

# Homebrew upgrades drop the forced /opt/homebrew/bin link of keg-only postgresql@17;
# its opt/ path survives version bumps.
PG_PSQL_FALLBACK=/opt/homebrew/opt/postgresql@17/bin/psql

_migrate_pg_tunnel_before_release_stop

LOCK_FILE="$ADK_REL/runtime/dcserver.lock"
OLD_PID=""
if [ -f "$LOCK_FILE" ]; then
    OLD_PID=$(cat "$LOCK_FILE" 2>/dev/null || true)
fi

# Postgres is shared: pin the cluster peers to this build and, when the schema
# advances, deploy the peer before this node migrates or restarts.
_prepare_release_migrations "$@" || exit 1

# Apply the forward-only database boundary before requesting restart_pending.
# The runtime may consume a persisted restart request and exit on its own, so no
# drain marker or self-exit trigger may exist when candidate migration runs. The
# tunnel migration above is a fail-closed, SQL-ready prerequisite; its EXIT trap
# restores the previous tunnel state if that prerequisite itself fails.
# A partial apply advances Postgres even when the command reports failure, so
# arm before the attempt.
if _migration_floor_may_advance; then
    MIGRATION_FLOOR_ARMED=1
fi
echo "▸ Applying release PostgreSQL migrations before restart drain..."
if ! "$STAGED_BINARY" release-migrate-postgres; then
    echo "✗ Release PostgreSQL migration failed before restart was requested; the existing runtime remains active."
    exit 1
fi

# Migration 0100 is now a forward-only binary floor: once it commits, a pre-0100
# binary cannot restart because SQLx rejects a database migration newer than its
# embedded manifest. From this point onward failures must fail forward with the
# staged 0100-aware binary; do not claim that the old runtime can be preserved.
# Fence new relay admissions and let dcserver atomically persist each in-flight
# delivery frontier before launchd is allowed to stop it. The runtime consumes
# restart_pending only after queue/checkpoint state and DrainRestart markers are
# durable; the replacement watcher then resumes from those committed offsets.
# Read once before restart drain can make the old runtime exit; keep the same
# local snapshot for promotion and rollback, so later reader alarms still block.
_capture_deploy_preexisting_reader_alarms
AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS=1
export AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS
# A peer runtime restarted while this leg built (another node's restart can hand
# it the gateway) acknowledges restart_pending only after it boots.
if [ "$DEPLOY_PEER_INVOCATION" = "1" ]; then
    _peer_boot_rc=0
    wait_for_release_runtime_boot "release" "$REL_PORT" "$PLIST_REL" \
        "$DEPLOY_PEER_BOOT_WAIT_SECS" || _peer_boot_rc=$?
    [ "$_peer_boot_rc" != "1" ] || exit 1
fi
wait_for_desktop_handoffs_to_close "$REL_PORT"
# `$ADK_REL` is the sole canonical restart-marker root; `$ADK_REL/runtime` is not one.
if ! request_restart_drain_mode_or_fail \
    "release" "$PLIST_REL" "$REL_PORT" "$ADK_REL" "deploy-release"; then
    exit 1
fi
RESTART_REQUEST_NONCE="${AGENTDESK_RESTART_REQUEST_NONCE:-}"
# >>> BEGIN restart-durability gate (#5254)
if [ "${AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED:-0}" = "1" ]; then
    echo "⚠ [gate] release restart durability gate skipped by operator override AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED=1 (drain: ${AGENTDESK_RESTART_DRAIN_VERDICT})"
elif [ "${AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED:-0}" != "1" ]; then
    if [ -z "$RESTART_REQUEST_NONCE" ]; then
        echo "✗ [gate] release restart request nonce missing" >&2
        clear_restart_drain_mode "$ADK_REL" || true
        exit 1
    fi
    if _release_runtime_is_serving "${REL_PORT:-}"; then
        if ! wait_for_restart_persistence_or_fail \
            "release" "$ADK_REL" "$RESTART_REQUEST_NONCE" 30; then
            exit 1
        fi
    elif _restart_persistence_proof_exists "$ADK_REL" "$RESTART_REQUEST_NONCE"; then
        echo "▸ [gate] release persisted this request's frontier and exited; nothing left to wait for"
    else
        echo "▸ [gate] release is not serving on :${REL_PORT:-} and left no persistence proof — proceeding; a mid-stream turn may truncate (durable relay reattaches turns)"
    fi
else
    echo "⚠ [gate] release restart durability gate=${AGENTDESK_RESTART_DRAIN_VERDICT}"
fi
# <<< END restart-durability gate (#5254)

# Fixed compatibility indexes remain available until the retention sweep can
# prove that no same-nonce canonical pending marker still depends on them.

# Stop release only after migration and the durable persistence acknowledgement.
echo "▸ Stopping release..."
LAUNCHD_DOMAIN="$(_launchd_domain)"
if ! launchctl bootout "$LAUNCHD_DOMAIN/$PLIST_REL"; then
    echo "⚠ Release bootout failed for $LAUNCHD_DOMAIN/$PLIST_REL — checking whether release stopped" >&2
fi
_wait_release_stopped "$LAUNCHD_DOMAIN/$PLIST_REL" "$OLD_PID" 1 || exit 1

_capture_release_log_watermark
_backup_release_generation

# Resolved once before promotion so the new-binary and rollback health gates
# accept the same smoke channels; an unreadable config accepts none.
DEPLOY_CONFIG_PATH="$(_release_config_path)"
DEPLOY_E2E_SMOKE_CHANNEL_IDS=$(_deploy_e2e_smoke_channel_ids "$REPO" \
    "$DEPLOY_CONFIG_PATH" "$POST_DEPLOY_SMOKE_RELAY_CELL" "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL")
echo "▸ Smoke E2E channels whose reader-count or held-start alarm does not block health: ${DEPLOY_E2E_SMOKE_CHANNEL_IDS:-none}"
echo "▸ Promoting staged binary..."
rm -f "$REL_BINARY.source.json"
mv -f "$STAGED_BINARY" "$REL_BINARY"
# #3858: arm the EXIT-trap rollback the instant the binary is live. From here,
# ANY non-zero exit before DEPLOY_OK (set on the success path) restores the
# last-known-good backup and restarts the service — see _rollback_release_binary.
ROLLBACK_ARMED=1
if [ -f "$STAGED_BINARY.source.json" ]; then
    mv -f "$STAGED_BINARY.source.json" "$REL_BINARY.source.json" || rm -f "$STAGED_BINARY.source.json" || true
fi
STAGED_BINARY=""
DEPLOY_PEER_BINARY_SOURCE="$REL_BINARY"
# Swap policies with nothing fallible since promotion, so rollback and fail-forward see one generation.
_swap_policy_generation "$ADK_REL" "$POLICIES_STAGED"
POLICIES_STAGED=""
# NOTE: the immutable re-lock (chflags uchg) is deferred until AFTER the health
# check passes (see below). Locking here would force the rollback path to fight
# the uchg flag on the bad binary, and the lock's only job — blocking unsigned
# overwrites of a serving binary — is not needed for the few seconds of deploy.

if [ "$PLIST_REL" = "com.agentdesk.release" ]; then
    echo "▸ Regenerating release launchd plist..."
    python3 "$SCRIPT_DIR/refresh_release_launchd_plist.py" \
        --binary "$ADK_REL/bin/agentdesk" \
        --home "$HOME" \
        --root-dir "$ADK_REL"
else
    echo "⚠ Skipping launchd plist regeneration for custom label: $PLIST_REL"
fi

_swap_release_dashboard
_install_release_skills
_sync_release_policy_directory
_install_release_assets

# The new binary reads its release-source record at boot, so the record must describe it first.
_write_release_source_manifest
RELEASE_SOURCE_WRITTEN=1

# Start release
echo "▸ Starting release..."
xattr -d com.apple.quarantine "$HOME/Library/LaunchAgents/$PLIST_REL.plist" 2>/dev/null || true
LAUNCHD_DOMAIN="$(_launchd_domain)"
if ! launchctl bootstrap "$LAUNCHD_DOMAIN" "$HOME/Library/LaunchAgents/$PLIST_REL.plist"; then
    echo "⚠ launchd bootstrap failed for $LAUNCHD_DOMAIN/$PLIST_REL — using tmux fallback"
    start_release_tmux_fallback
fi

# Health check (server health + dashboard availability)
REL_PORT="$(_resolve_release_server_port)"
HEALTH_PHASE_STARTED="$SECONDS"
echo "▸ Waiting for release health on :${REL_PORT}..."
REL_HEALTHY=false
# #4348 Defect 1: the trailing `1` opts the DEPLOY readiness gate into treating a
# serving node that is unhealthy SOLELY because no provider runtimes are
# registered (leader-only / no-agent-session node) as deploy-ready. Runtime
# /api/health keeps reporting unhealthy for monitoring; only this gate relaxes.
if _deploy_wait_with_allow_degraded "$PLIST_REL" "$REL_PORT" "$DEPLOY_HEALTH_RETRIES" "$DEPLOY_HEALTH_DELAY_SECS" 1 1 1 1; then
    REL_HEALTHY=true
elif _deploy_keep_new_on_preexisting_degraded "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}" "${DEPLOY_DEGRADED_BEFORE:-}"; then
    REL_HEALTHY=true DEPLOY_KEPT_PREEXISTING_DEGRADED=1
fi

if [ "$REL_HEALTHY" != true ]; then
    echo "✗ Release health check failed after $DEPLOY_HEALTH_RETRIES attempts — check logs: $ADK_REL/logs/"
    # #3858: do NOT roll back inline here. DEPLOY_OK stays unset, so the EXIT trap
    # (_rollback_release_binary, armed at promotion) restores the previous good
    # binary and restarts the service on this exit — the SAME path that covers any
    # other post-promotion failure. Unifying them guarantees a single rollback (no
    # double restore) and identical recovery whether the failure is the health
    # check or an unguarded post-promotion command crash.
    exit 1
fi

# #3858: health passed — the new binary is proven good and serving. Mark the
# deploy successful FIRST so the EXIT-trap rollback is disarmed BEFORE we drop the
# backup below — otherwise a failure between here and the backup removal would try
# to roll back with no .prev, and a hiccup in a non-critical step (lock, manifest)
# must never tear down a healthy, health-confirmed binary.
DEPLOY_OK=1
_publish_release_runtime_guide
echo "▸ [timing] phase=release-health seconds=$((SECONDS - HEALTH_PHASE_STARTED))"
echo "▸ [timing] phase=release-activation seconds=$((SECONDS - ACTIVATION_PHASE_STARTED))"
_finish_release_assets
_report_release_health

# ── Post-deploy functional smoke (#4262) ─────────────────────────────────────
# Named and intentionally local to this stage so the dashboard API contract is
# easy to edit. Every path is a confirmed GET route under src/server/routes/;
# /api/claude-accounts is the functional surface whose 502 exposed #4126.
POST_DEPLOY_SMOKE_CORE_API_ENDPOINTS=(
    "/api/health"
    "/api/health/detail"
    "/api/agents"
    "/api/sessions"
    "/api/claude-accounts"
    "/api/docs"
)
# Paths served only by the admin routers (agents, integrations, ops) that
# compose_api_router skips when modules.admin_api=false, as on a runner.
POST_DEPLOY_SMOKE_ADMIN_API_ENDPOINTS=(
    "/api/agents"
    "/api/claude-accounts"
    "/api/docs"
)
POST_DEPLOY_SMOKE_LOG_LINES="${AGENTDESK_POST_DEPLOY_SMOKE_LOG_LINES:-500}"
POST_DEPLOY_SMOKE_WARN_LIMIT="${AGENTDESK_POST_DEPLOY_SMOKE_WARN_LIMIT:-5}"
POST_DEPLOY_SMOKE_RECOVERY_GATE_S="${AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S:-600}"
# Upper bound on waiting for a connected gateway and a timely Discord read before the first
# scenario message; the wait ends as soon as both hold.
POST_DEPLOY_SMOKE_GATEWAY_READY_S="${AGENTDESK_POST_DEPLOY_SMOKE_GATEWAY_READY_S:-120}"
# The E-35 phase from lease acquisition through scenario execution is capped,
# including its live safety gate, setup/send/fetch HTTP, response wait, record
# poll, refetch, idle check, and teardown. The component timeouts total 1,422
# seconds; 900 seconds is an operational cutoff, not that component sum.
# Reset costs zero because E-35 forbids reset/force-cancel.
POST_DEPLOY_SMOKE_E35_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_E35_DEADLINE_S:-900}"
POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S:-150}"
POST_DEPLOY_SMOKE_CREATE_ISSUE="${AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE:-off}"
POST_DEPLOY_SMOKE_TMP_DIR=""
POST_DEPLOY_SMOKE_HEALTH_BODY=""
POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY=""
POST_DEPLOY_SMOKE_SESSIONS_BODY=""
POST_DEPLOY_SMOKE_FAILURES=()
POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=""
POST_DEPLOY_SMOKE_RELAY_PATH=""
POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 did not run"
POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE="evaluated"
POST_DEPLOY_SMOKE_TURN_COVERAGE="not run: turn scenarios did not execute"

POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE='evaluated: %s stall-state marker(s) observed (point-in-time)'; POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE="${POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE/\%s/0}"
. "$SCRIPT_DIR/lib/deploy_smoke_order.sh"
if ! _post_deploy_smoke_waits_for_peers; then
    _run_post_deploy_smoke_stage "$SCHEMA_PEERS_FIRST_FAILED" || true
fi

# >>> BEGIN retired-relay-watchdog cleanup
# Retire an old installation after a successful deploy; an absent job is a no-op.
WATCHDOG_LABEL="com.agentdesk.relay-watchdog"
WATCHDOG_PLIST_PATH="$HOME/Library/LaunchAgents/$WATCHDOG_LABEL.plist"
if [ -f "$WATCHDOG_PLIST_PATH" ] || launchctl list "$WATCHDOG_LABEL" >/dev/null 2>&1; then
    if launchctl list "$WATCHDOG_LABEL" >/dev/null 2>&1; then
        launchctl bootout "gui/$(id -u)/$WATCHDOG_LABEL" >/dev/null 2>&1 || true
    fi
    rm -f "$WATCHDOG_PLIST_PATH"
fi
# <<< END retired-relay-watchdog cleanup

# #5189: the terminal marker is the LAST line this run prints, on every path.
# It used to be echoed HERE, before the cluster stage, and the polling command this
# script hands the operator (see _spawn_detached_helper) stops at the FIRST match —
# `grep -qm1` — so it locked onto this line and reported "Deploy Complete" while
# peers were still unjudged. That is #5189's own defect on a second path. The window
# is seconds today and grows to the 10-25 minutes a peer leg takes once peers deploy
# in the ssh foreground.
# Ordering is the fix, not a smarter regex: while peers are being deployed this
# transcript carries NO terminal marker, which is the truth — there is no verdict
# yet. A refused peer exits non-zero and the EXIT trap prints DEPLOY FAILED instead.
_finish_cluster_stage_with_smoke "$@" || exit 1
_sync_deployed_release_guides || exit 1
echo "▸ [timing] phase=deploy-total seconds=$((SECONDS - DEPLOY_RUN_STARTED))"

echo "═══ Deploy Complete ═══"
