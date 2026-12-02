#!/usr/bin/env bash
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
EOF
    exit 0
done
unset _adk_deploy_arg
. "$(dirname "$0")/lib/deploy_allow_degraded.sh"
. "$(dirname "$0")/lib/deploy_preexisting_degraded.sh"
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
#   AGENTDESK_POST_DEPLOY_SMOKE_CLAUDE_TURNS_DEADLINE_S
#   AGENTDESK_POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S
#                                          hard caps for the E-50 / E-51 turn +
#                                          !clear runs (default: 120 / 150 s,
#                                          keeping the added smoke time under
#                                          5 minutes).
#   AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S
#                                          bounded wait for startup recovery to
#                                          report fully_recovered before wedge
#                                          evaluation and relay injection
#                                          (default: 120 seconds; a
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

_unlock_codesign_keychain_if_configured() {
    if security show-keychain-info "$CODESIGN_KEYCHAIN_NAME" >/dev/null 2>&1; then
        return 0
    fi
    if [ -z "$CODESIGN_KEYCHAIN_OP_REF" ] || ! command -v agent-op >/dev/null 2>&1; then
        echo "⚠ Codesign keychain unlock unavailable (host-local OP_REF or agent-op missing) — codesign may fail in non-GUI sessions"
        return 0
    fi
    if (
        set +x
        set -o pipefail
        # security prefers /dev/tty; detach it while preserving the password pipe.
        agent-op read "$CODESIGN_KEYCHAIN_OP_REF" |
            python3 -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' \
                security unlock-keychain "$CODESIGN_KEYCHAIN_NAME"
    ) >/dev/null 2>&1; then
        echo "▸ Unlocked codesign keychain: $CODESIGN_KEYCHAIN_NAME"
    else
        echo "⚠ Failed to unlock codesign keychain $CODESIGN_KEYCHAIN_NAME — codesign may fail in non-GUI sessions"
    fi
}

sign_binary_with_fallback() {
    local target="$1"
    local identity="${CODESIGN_IDENTITY:--}"
    local signature_details=""
    local current_authority=""

    if [ -z "$identity" ]; then
        if [ "$ALLOW_ADHOC_RELEASE_SIGN" = "1" ]; then
            echo "⚠ No signing identity configured; using explicit ad-hoc release signature override"
            identity="-"
        else
            echo "✗ No release signing identity configured"
            echo "  Set AGENTDESK_CODESIGN_IDENTITY to a valid Developer ID Application certificate"
            echo "  or set AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1 for an explicit local override"
            exit 1
        fi
    fi

    if [ "$identity" = "-" ] && [ "$ALLOW_ADHOC_RELEASE_SIGN" != "1" ]; then
        echo "✗ Refusing ad-hoc release signing without AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1"
        exit 1
    fi

    if [ -n "$identity" ] && [ "$identity" != "-" ] && command -v security >/dev/null 2>&1; then
        if ! security find-identity -v -p codesigning 2>/dev/null | grep -Fq "$identity"; then
            if [ "$ALLOW_ADHOC_RELEASE_SIGN" = "1" ]; then
                echo "⚠ Signing identity not found locally; using explicit ad-hoc release signature override"
                identity="-"
            else
                echo "✗ Signing identity not found locally: $identity"
                echo "  Refusing release promotion without a valid Developer ID Application certificate"
                echo "  Set AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1 only for an explicit local override"
                exit 1
            fi
        fi
    fi

    # Only preserve TCC when the staged binary already carries the exact Developer ID
    # signature. Ad-hoc signatures must always be replaced before release.
    if [ "$identity" != "-" ] && codesign -v "$target" 2>/dev/null; then
        signature_details=$(codesign -dvv "$target" 2>&1 || true)
        if printf '%s\n' "$signature_details" | grep -Eq '(^Signature=adhoc$|flags=.*\badhoc\b)'; then
            echo "▸ Existing ad-hoc signature detected — re-signing with Developer ID"
        else
            current_authority=$(printf '%s\n' "$signature_details" | grep "^Authority=" | head -1 || true)
            current_identifier=$(printf '%s\n' "$signature_details" | grep "^Identifier=" | head -1 || true)
            identifier_matches=0
            if [ -n "$current_identifier" ] && printf '%s\n' "$current_identifier" | grep -qF "=$BUNDLE_ID" 2>/dev/null; then
                identifier_matches=1
            fi
            if printf '%s\n' "$current_authority" | grep -qF "$identity" 2>/dev/null && [ "$identifier_matches" = "1" ]; then
                RESOLVED_RELEASE_SIGNING_MODE="developer-id"
                echo "✓ Already signed with matching identity and identifier — skipping re-sign (TCC preserved)"
                return 0
            fi
        fi
    fi

    if [ "$identity" = "-" ]; then
        RESOLVED_RELEASE_SIGNING_MODE="adhoc"
        codesign -f -s "$identity" --identifier "$BUNDLE_ID" "$target"
    else
        RESOLVED_RELEASE_SIGNING_MODE="developer-id"
        _unlock_codesign_keychain_if_configured
        codesign -f -s "$identity" --options runtime --identifier "$BUNDLE_ID" "$target"
    fi

    if ! codesign -v "$target" 2>/dev/null; then
        echo "✗ Codesign verification failed — aborting"
        exit 1
    fi

    if [ "$identity" != "-" ]; then
        signature_details=$(codesign -dvv "$target" 2>&1 || true)
        current_authority=$(printf '%s\n' "$signature_details" | grep "^Authority=" | head -1 || true)
        if ! printf '%s\n' "$current_authority" | grep -qF "$identity" 2>/dev/null; then
            echo "✗ Developer ID signature missing after codesign"
            printf '%s\n' "$signature_details" | grep -E '^(Authority=|Signature=|flags=)' || true
            exit 1
        fi
    fi
}

start_release_tmux_fallback() {
    local session="${AGENTDESK_RELEASE_TMUX_SESSION:-AgentDesk-dcserver-release-manual}"
    echo "▸ Starting release via tmux fallback: $session"
    tmux kill-session -t "$session" 2>/dev/null || true
    tmux new-session -d -s "$session" -c "$ADK_REL" \
        "ulimit -n 4096; set -a; [ -f '$REL_LAUNCHD_ENV_FILE' ] && . '$REL_LAUNCHD_ENV_FILE'; set +a; export AGENTDESK_ROOT_DIR='$ADK_REL'; echo '[agentdesk-tmux-fallback] ulimit -n='\"\$(ulimit -n)\" >&2; exec '$ADK_REL/bin/agentdesk' dcserver"
}

_staged_deploy_binary_path() {
    mktemp "$ADK_REL/bin/agentdesk.deploy.XXXXXX"
}

# #4727: pure-shell fallback for `server.port` when python3 lacks PyYAML.
# Non-interactive SSH (peer/mac-mini deploy) may resolve a system python3 without
# PyYAML on PATH even though the interactive shell's homebrew python3 has it.
# Parses the simple top-level `server:` mapping agentdesk.yaml uses:
#   server:
#     port: 8791
# Emits the DIRECT-child `server.port` only — matching PyYAML's
# `config['server']['port']` semantics: it locks onto the server block's
# child-indent level (set by the block's first child) and accepts a `port:`
# only at exactly that indent, so a deeper `server.tls.port` is never mis-picked.
# The value must be a clean integer after stripping a trailing `# comment` and
# one surrounding quote pair; any non-digit residue (e.g. `8791abc`, `"87-91"`)
# is rejected → no output → caller fails closed. Range is checked by the caller.
_extract_yaml_server_port_shell() {
    local path="$1"
    [ -f "$path" ] || return 1
    awk -v sq="'" '
        function trim(s) { sub(/^[ \t]+/, "", s); sub(/[ \t]+$/, "", s); return s }
        # Top-level key line (column 0, non-comment) delimits the server block.
        /^[^[:space:]#]/ { in_server = ($0 ~ /^server:[[:space:]]*(#.*)?$/); child_indent = -1; next }
        in_server {
            if ($0 ~ /^[[:space:]]*$/) next          # blank line
            if ($0 ~ /^[[:space:]]*#/) next          # comment line
            match($0, /^ */); ind = RLENGTH          # leading-space count (YAML forbids tabs)
            if (child_indent == -1) child_indent = ind   # first child fixes the direct-child level
            if (ind != child_indent) next            # deeper (grandchild) or shallower — not server.port
            if ($1 != "port:") next
            v = $0
            sub(/#.*/, "", v)                        # strip inline comment
            sub(/^[[:space:]]*port:[[:space:]]*/, "", v)  # strip the key
            v = trim(v)
            # strip a single matching surrounding quote pair (double or single)
            if (v ~ /^".*"$/) v = substr(v, 2, length(v) - 2)
            else if (length(v) >= 2 && substr(v, 1, 1) == sq && substr(v, length(v), 1) == sq) v = substr(v, 2, length(v) - 2)
            v = trim(v)
            if (v ~ /^[0-9]+$/) print v              # clean integer only — else reject
            exit                                     # exactly one server.port; valid or not, stop
        }
    ' "$path"
}

_release_config_path() {
    bash "$SCRIPT_DIR/resolve-config-path.sh" "$ADK_REL"
}

_resolve_release_server_port() {
    local fallback_port="${AGENTDESK_REL_PORT:-$ADK_DEFAULT_PORT}"
    local config_path=""
    local configured_port

    config_path="$(_release_config_path)" || return 1
    if [ ! -f "$config_path" ]; then
        printf '%s\n' "$fallback_port"
        return 0
    fi

    if python3 -c 'import yaml' >/dev/null 2>&1; then
        if configured_port=$(python3 - "$config_path" "$fallback_port" <<'PY'
import sys

import yaml

path, fallback = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    config = yaml.safe_load(handle)
server = config.get("server") if isinstance(config, dict) else None
port = server.get("port", fallback) if isinstance(server, dict) else fallback
if isinstance(port, bool) or not isinstance(port, (int, str)):
    raise ValueError("server.port must be an integer")
port = int(port)
if not 1 <= port <= 65535:
    raise ValueError("server.port must be between 1 and 65535")
print(port)
PY
        ); then
            printf '%s\n' "$configured_port"
            return 0
        fi

        echo "✗ Cannot resolve server.port from $config_path: invalid or unreadable configuration; aborting deploy" >&2
        return 1
    fi

    # #4727: PyYAML-less python3 on the resolved PATH (typically a peer deploy over
    # non-interactive SSH). Fall back to a pure-shell parse so the deploy no longer
    # depends on which python3 is first on PATH.
    if configured_port=$(_extract_yaml_server_port_shell "$config_path") \
        && [ -n "$configured_port" ] \
        && [ "$configured_port" -ge 1 ] 2>/dev/null \
        && [ "$configured_port" -le 65535 ] 2>/dev/null; then
        echo "▸ Resolved server.port=$configured_port from $config_path via shell fallback (python3 PyYAML unavailable)" >&2
        printf '%s\n' "$configured_port"
        return 0
    fi

    echo "✗ Cannot resolve server.port from $config_path: python3 PyYAML unavailable and shell fallback could not read server.port; aborting deploy" >&2
    return 1
}

_notify_channel() {
    local content="$1"
    [ -n "$REPORT_CHANNEL_ID" ] || return 0

    local payload
    payload=$(printf '%s' "$content" | jq -Rs --arg source "project-agentdesk" --arg target "channel:$REPORT_CHANNEL_ID" '{target:$target, content: ., source:$source, bot:"notify"}')

    local rel_port
    rel_port="${REL_PORT:-$(_resolve_release_server_port)}"
    curl -sf --connect-timeout 2 --max-time 15 -X POST "http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/discord/send" \
        -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${rel_port}" \
        -H 'Content-Type: application/json' \
        --data-binary "$payload" >/dev/null 2>&1 \
        || true
}

_tail_for_summary() {
    local log_path="$1"
    [ -f "$log_path" ] || return 0
    tail -n 12 "$log_path" 2>/dev/null || true
}

_resolve_dashboard_source() {
    # Resolve to the real path so cp -r copies actual files, not dangling links.
    local candidate="$REPO/dashboard/dist"
    if [ -d "$candidate" ]; then
        local resolved
        resolved="$(cd "$candidate" && pwd -P)"
        if [ -f "$resolved/index.html" ]; then
            printf '%s\n' "$resolved"
            return 0
        fi
    fi
    return 1
}

_ensure_dashboard_dependencies() {
    local dashboard_dir="$REPO/dashboard"
    [ -d "$dashboard_dir" ] || return 0

    bash "$SCRIPT_DIR/check-dashboard-toolchain.sh" "$REPO"
    if [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" = "1" ]; then
        echo "▸ Offline/emergency deploy: validating cached dashboard dependencies..."
        if node "$SCRIPT_DIR/check-dashboard-install-state.mjs" "$dashboard_dir"; then
            echo "✓ Reusing dashboard dependencies that exactly match package-lock.json"
            return 0
        fi
        echo "✗ Offline/emergency deploy cannot prove cached dashboard dependencies match package-lock.json" >&2
        echo "  Existing node_modules was preserved. Run npm ci while online, then retry." >&2
        return 1
    fi
    echo "▸ Installing dashboard dependencies from package-lock.json..."
    bash "$SCRIPT_DIR/install-dashboard-dependencies.sh" "$dashboard_dir"
    node "$SCRIPT_DIR/check-dashboard-install-state.mjs" "$dashboard_dir"
}

_resolve_default_release_binary() {
    local profile_dir="${1:-release}"
    local target_dir
    target_dir="$(cd "$REPO" && cargo metadata --format-version 1 --no-deps 2>/dev/null | jq -r '.target_directory // empty' 2>/dev/null || true)"
    if [ -z "$target_dir" ]; then
        target_dir="${CARGO_TARGET_DIR:-$REPO/target}"
    fi
    case "$target_dir" in
        /*) ;;
        *) target_dir="$REPO/$target_dir" ;;
    esac
    printf '%s/%s/agentdesk\n' "$target_dir" "$profile_dir"
}

_latest_postgres_migration_path() {
    local migrations_dir="$REPO/migrations/postgres"
    if [ ! -d "$migrations_dir" ]; then
        return 0
    fi
    find "$migrations_dir" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9]_*.sql' 2>/dev/null \
        | sort \
        | tail -n 1
}

_sha256_file() {
    local path="$1"
    if [ -z "$path" ] || [ ! -f "$path" ]; then
        return 0
    fi
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$path" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$path" | awk '{print $1}'
    fi
}

_write_release_source_manifest() {
    mkdir -p "$ADK_REL/runtime"

    local manifest_tmp="$ADK_REL/runtime/release-source.json.new"
    local manifest_path="$ADK_REL/runtime/release-source.json"
    local generated_at repo_head repo_branch repo_upstream repo_upstream_sha repo_dirty latest_migration latest_migration_name latest_migration_sha

    generated_at="$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    repo_head="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    repo_branch="$(git -C "$REPO" rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
    repo_upstream="$(git -C "$REPO" rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    repo_upstream_sha=""
    if [ -n "$repo_upstream" ]; then
        repo_upstream_sha="$(git -C "$REPO" rev-parse "$repo_upstream" 2>/dev/null || true)"
    fi
    repo_dirty="unknown"
    if git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        if [ -n "$(git -C "$REPO" status --porcelain 2>/dev/null)" ]; then
            repo_dirty="true"
        else
            repo_dirty="false"
        fi
    fi

    latest_migration="$(_latest_postgres_migration_path)"
    latest_migration_name=""
    latest_migration_sha=""
    if [ -n "$latest_migration" ]; then
        latest_migration_name="$(basename "$latest_migration")"
        latest_migration_sha="$(_sha256_file "$latest_migration")"
    fi

    AGENTDESK_MANIFEST_GENERATED_AT="$generated_at" \
    AGENTDESK_MANIFEST_REPO="$REPO" \
    AGENTDESK_MANIFEST_REPO_BRANCH="$repo_branch" \
    AGENTDESK_MANIFEST_REPO_HEAD="$repo_head" \
    AGENTDESK_MANIFEST_REPO_UPSTREAM="$repo_upstream" \
    AGENTDESK_MANIFEST_REPO_UPSTREAM_SHA="$repo_upstream_sha" \
    AGENTDESK_MANIFEST_REPO_DIRTY="$repo_dirty" \
    AGENTDESK_MANIFEST_SOURCE_BINARY="${SOURCE_BINARY:-}" \
    AGENTDESK_MANIFEST_BUILD_PROFILE="$DEPLOY_BUILD_PROFILE" \
    AGENTDESK_MANIFEST_LATEST_MIGRATION="$latest_migration_name" \
    AGENTDESK_MANIFEST_LATEST_MIGRATION_SHA="$latest_migration_sha" \
    AGENTDESK_MANIFEST_SIGNING_MODE="${RESOLVED_RELEASE_SIGNING_MODE:-unknown}" \
    AGENTDESK_MANIFEST_CODESIGN_IDENTITY="$CODESIGN_IDENTITY" \
    AGENTDESK_MANIFEST_ALLOW_ADHOC_RELEASE_SIGN="$ALLOW_ADHOC_RELEASE_SIGN" \
    AGENTDESK_MANIFEST_SKIP_TURN_DRAIN="${AGENTDESK_SKIP_TURN_DRAIN:-1}" \
    AGENTDESK_MANIFEST_SKIP_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_O_TUI_WRITER="$(_binary_build_flag "${REL_BINARY:-}" o_tui_writer)" \
    AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_operator_resume)" \
    AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_input_notice)" \
    AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_scheduled_input_notice)" \
    python3 - "$manifest_tmp" <<PY
import json
import os
import sys

path = sys.argv[1]
payload = {
    "generated_at": os.environ.get("AGENTDESK_MANIFEST_GENERATED_AT", ""),
    "repo_path": os.environ.get("AGENTDESK_MANIFEST_REPO", ""),
    "repo_branch": os.environ.get("AGENTDESK_MANIFEST_REPO_BRANCH", ""),
    "repo_head": os.environ.get("AGENTDESK_MANIFEST_REPO_HEAD", ""),
    "repo_upstream": os.environ.get("AGENTDESK_MANIFEST_REPO_UPSTREAM", ""),
    "repo_upstream_sha": os.environ.get("AGENTDESK_MANIFEST_REPO_UPSTREAM_SHA", ""),
    "repo_dirty": os.environ.get("AGENTDESK_MANIFEST_REPO_DIRTY", "unknown"),
    "source_binary": os.environ.get("AGENTDESK_MANIFEST_SOURCE_BINARY", ""),
    "build_profile": os.environ.get("AGENTDESK_MANIFEST_BUILD_PROFILE", ""),
    "latest_postgres_migration": os.environ.get("AGENTDESK_MANIFEST_LATEST_MIGRATION", ""),
    "latest_postgres_migration_sha256": os.environ.get("AGENTDESK_MANIFEST_LATEST_MIGRATION_SHA", ""),
    "signing_mode": os.environ.get("AGENTDESK_MANIFEST_SIGNING_MODE", ""),
    "codesign_identity": os.environ.get("AGENTDESK_MANIFEST_CODESIGN_IDENTITY", ""),
    "allow_adhoc_release_sign": os.environ.get("AGENTDESK_MANIFEST_ALLOW_ADHOC_RELEASE_SIGN", ""),
    "skip_turn_drain": os.environ.get("AGENTDESK_MANIFEST_SKIP_TURN_DRAIN", "1"),
    "skip_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_FRESHNESS", "0"),
    "skip_remote_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS", "0"),
    "o_tui_writer": os.environ.get("AGENTDESK_MANIFEST_O_TUI_WRITER", "unknown"),
    "o_ledger_operator_resume": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME") == "true",
    "o_ledger_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE") == "true",
    "o_ledger_scheduled_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE") == "true",
}
with open(path, "w", encoding="utf-8") as handle:
    json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
    handle.write("\n")
PY
    mv -f "$manifest_tmp" "$manifest_path"
    echo "▸ Release source manifest: $manifest_path"
}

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

_verify_deploy_target_sha() {
    # Pinned deploys require HEAD == target and target on origin/main instead of HEAD == tip.
    local head_sha
    head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    if [ "$head_sha" != "$DEPLOY_TARGET_SHA" ]; then
        echo "✗ Refusing release deploy: HEAD (${head_sha}) does not match AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA})"
        echo "  Check out the target commit first (for example: git reset --hard ${DEPLOY_TARGET_SHA} on main)."
        exit 1
    fi
    if ! git -C "$REPO" merge-base --is-ancestor "$DEPLOY_TARGET_SHA" origin/main 2>/dev/null; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) is not an ancestor of origin/main"
        echo "  Only commits already merged to origin/main may be deployed as a pinned target."
        exit 1
    fi
    echo "▸ Deploy target pinned: ${DEPLOY_TARGET_SHA} (ancestor of origin/main)"
}

_verify_deploy_target_ci_green() {
    # Refuse a pinned target without a successful CI Main run; the status filter avoids the run-list page cap.
    local conclusions
    if ! conclusions="$(cd "$REPO" && gh run list --workflow ci-main.yml --commit "$DEPLOY_TARGET_SHA" \
        --status success --limit 1 --json conclusion --jq '.[].conclusion' 2>&1)"; then
        echo "✗ Refusing release deploy: could not query CI Main for ${DEPLOY_TARGET_SHA}: ${conclusions}"
        exit 1
    fi
    if ! grep -qx 'success' <<<"$conclusions"; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) has no successful CI Main run (got: ${conclusions:-none})"
        exit 1
    fi
    echo "▸ Deploy target CI Main: success"
}

_check_repo_remote_freshness() {
    [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != "1" ] || return 0
    [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0

    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        # A pinned target is behind origin/main by design; judge it by ancestry, not by lag.
        echo "▸ Checking git freshness against origin/main (pinned target)..."
        if ! git -C "$REPO" fetch --quiet origin main; then
            echo "✗ Could not refresh origin/main; refusing release deploy from unverifiable source"
            echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
            exit 1
        fi
        _verify_deploy_target_sha
        # Peers only receive a target the leader already vetted, so only the leader queries CI.
        [ "$DEPLOY_PEER_INVOCATION" = "1" ] || _verify_deploy_target_ci_green
        return 0
    fi

    local upstream_ref remote_name remote_branch head_sha upstream_sha behind_count
    upstream_ref="$(git -C "$REPO" rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    if [ -z "$upstream_ref" ]; then
        echo "⚠ No git upstream configured for $(git -C "$REPO" branch --show-current 2>/dev/null || echo HEAD); skipping remote freshness check"
        return 0
    fi

    remote_name="${upstream_ref%%/*}"
    remote_branch="${upstream_ref#*/}"
    echo "▸ Checking git freshness against ${upstream_ref}..."
    if ! git -C "$REPO" fetch --quiet "$remote_name" "$remote_branch"; then
        echo "✗ Could not refresh ${upstream_ref}; refusing release deploy from unverifiable source"
        echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
        exit 1
    fi

    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    upstream_sha="$(git -C "$REPO" rev-parse "$upstream_ref")"
    [ "$head_sha" != "$upstream_sha" ] || return 0

    behind_count="$(git -C "$REPO" rev-list --count "HEAD..$upstream_ref" 2>/dev/null || echo 0)"
    if [ "$behind_count" != "0" ]; then
        echo "✗ Repo HEAD is behind ${upstream_ref} by ${behind_count} commit(s); refusing stale release deploy"
        echo "  Pull/rebase before deploy, or set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only when intentional."
        exit 1
    fi
}

_check_repo_source_identity() {
    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        # The pin binds the built source under every escape hatch; only the CI query is skippable.
        _verify_deploy_target_sha
        [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    fi
    [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0

    local branch head_sha head_short main_sha main_short dirty_status dirty_flag
    branch="$(git -C "$REPO" rev-parse --abbrev-ref HEAD 2>/dev/null || echo HEAD)"
    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    head_short="$(git -C "$REPO" rev-parse --short=12 HEAD)"
    dirty_status="$(git -C "$REPO" status --porcelain)"
    if [ -n "$dirty_status" ]; then
        dirty_flag=true
    else
        dirty_flag=false
    fi

    if [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != "1" ]; then
        if ! git -C "$REPO" fetch --quiet origin main; then
            echo "✗ Could not refresh origin/main; refusing release deploy from unverifiable source"
            echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
            exit 1
        fi
    fi
    main_sha="$(git -C "$REPO" rev-parse origin/main 2>/dev/null || true)"
    main_short=""
    if [ -n "$main_sha" ]; then
        main_short="$(git -C "$REPO" rev-parse --short=12 origin/main 2>/dev/null || true)"
    fi

    echo "▸ Build source: branch=${branch} head=${head_short} origin/main=${main_short:-unknown} dirty=${dirty_flag}"

    # A pinned target was verified on entry and replaces the branch/tip rule.
    if [ -z "${DEPLOY_TARGET_SHA:-}" ] && [ "${AGENTDESK_DEPLOY_ALLOW_NON_MAIN:-0}" != "1" ]; then
        if [ "$branch" != "main" ]; then
            echo "✗ Refusing release deploy from non-main branch: ${branch}"
            echo "  Switch to main and fast-forward, or set AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 for an intentional branch deploy."
            exit 1
        fi
        if [ -n "$main_sha" ] && [ "$head_sha" != "$main_sha" ]; then
            echo "✗ Refusing release deploy: HEAD (${head_short}) does not match origin/main (${main_short})"
            echo "  Fast-forward to origin/main, or set AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 for an intentional local-source deploy."
            exit 1
        fi
    fi

    if [ "$dirty_flag" = true ] && [ "${AGENTDESK_DEPLOY_ALLOW_DIRTY:-0}" != "1" ]; then
        echo "✗ Refusing release deploy from a dirty worktree:"
        printf '%s\n' "$dirty_status" | sed 's/^/  /'
        echo "  Commit/stash local changes, or set AGENTDESK_DEPLOY_ALLOW_DIRTY=1 for an intentional dirty deploy."
        exit 1
    fi
}

_assert_release_binary_runtime_surface() {
    # If this source tree contains durable routines, the staged binary must expose
    # the matching worker/API surface. This catches deploying an older binary that
    # can pass /api/health while silently dropping scheduled routine execution.
    [ -f "$REPO/src/services/routines/runtime.rs" ] || return 0
    [ -f "$REPO/src/server/routes/routines.rs" ] || return 0
    command -v strings >/dev/null 2>&1 || {
        echo "✗ 'strings' is required for release binary surface validation"
        exit 1
    }

    local surface_dump
    surface_dump="$(mktemp "${TMPDIR:-/tmp}/agentdesk-binary-surface.XXXXXX")"
    strings "$SOURCE_BINARY" >"$surface_dump"
    if ! grep -Fq "routine-runtime" "$surface_dump"; then
        rm -f "$surface_dump"
        echo "✗ Source binary is missing the routine-runtime worker surface: $SOURCE_BINARY"
        echo "  Rebuild from a routines-enabled checkout before deploying release."
        exit 1
    fi
    if ! grep -Fq "/api/routines" "$surface_dump"; then
        rm -f "$surface_dump"
        echo "✗ Source binary is missing the /api/routines API surface: $SOURCE_BINARY"
        echo "  Rebuild from a routines-enabled checkout before deploying release."
        exit 1
    fi
    rm -f "$surface_dump"
}

_emit_terminal_deploy_marker() {
    # EVERY deploy run must end its transcript on exactly one machine-greppable
    # terminal line. Success is printed by the main body (`═══ Deploy Complete ═══`);
    # this is its failure counterpart.
    #
    # #5189: this echo used to live inside _finalize_detached_helper, i.e. behind
    # `DEPLOY_DETACHED_CHILD = 1` AND a non-empty report channel. An ssh-driven
    # cluster peer leg satisfies neither, so a peer that refused promotion ended its
    # transcript with NO terminal marker at all — leaving any log-based verdict with
    # nothing to match and the operator with nothing to grep. The marker is the
    # contract; the Discord notification below is the optional extra.
    local status="${1:-0}"
    [ "$status" -ne 0 ] || return 0
    echo "═══ DEPLOY FAILED (exit=${status}) ═══"
}

_finalize_detached_helper() {
    local status="${1:-0}"
    [ "$DEPLOY_DETACHED_CHILD" = "1" ] || return 0
    [ -n "$REPORT_CHANNEL_ID" ] || return 0

    local content
    if [ "$status" -eq 0 ]; then
        content="✅ release deploy complete
relay wedge: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
    else
        content="❌ release deploy failed (exit ${status})
log: ${DEPLOY_LOG_PATH:-n/a}"
        local summary
        summary=$(_tail_for_summary "$DEPLOY_LOG_PATH")
        if [ -n "$summary" ]; then
            content="${content}
${summary}"
        fi
    fi

    _notify_channel "$content"
}

_manifest_latest_migration_name() {
    # Latest postgres migration recorded by the LAST SUCCESSFUL deploy. The
    # manifest is only rewritten on the success path (after DEPLOY_OK), so during
    # a failing deploy it still reflects the binary that is now the rollback
    # target (.prev). Prints the migration filename; returns non-zero when the
    # manifest or field is absent so the caller can fail closed. See #4348.
    local manifest="$ADK_REL/runtime/release-source.json"
    [ -f "$manifest" ] || return 1
    python3 - "$manifest" <<'PY' 2>/dev/null
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
value = data.get("latest_postgres_migration") or ""
if not value:
    sys.exit(1)
print(value)
PY
}

_migration_floor_may_advance() {
    # Whether this source carries a migration the last deployed binary lacks.
    # Factual only, so no rollback override reaches it; fails closed.
    local new_path new_name old_name
    new_path="$(_latest_postgres_migration_path 2>/dev/null || true)"
    if [ -z "$new_path" ]; then
        echo "  ⚠ [migration-floor] cannot resolve the latest migration under $REPO/migrations/postgres — assuming it may advance" >&2
        return 0
    fi
    new_name="$(basename "$new_path")"
    old_name="$(_manifest_latest_migration_name || true)"
    if [ -z "$old_name" ]; then
        echo "  ⚠ [migration-floor] no previous-deploy migration record ($ADK_REL/runtime/release-source.json) — assuming ${new_name} may advance" >&2
        return 0
    fi
    _migration_advanced "$new_name" "$old_name"
}

_rollback_would_brick_on_migration() {
    # #4348 Defect 2: refuse a rollback that would strand the previous binary
    # behind a migration the new binary already applied to the SHARED Postgres.
    # The old binary aborts boot with "migration N was previously applied but is
    # missing in the resolved migrations", and because the row lives in the
    # shared DB, every OTHER node bricks on its next restart too. Returns 0 =>
    # rollback unsafe (fail-forward); returns 1 => rollback safe. Fails CLOSED on
    # any ambiguity (safety > minimal-change): a rollback must never brick.
    if [ "${AGENTDESK_DEPLOY_FORCE_ROLLBACK:-0}" = "1" ]; then
        echo "  ▸ [rollback-guard] AGENTDESK_DEPLOY_FORCE_ROLLBACK=1 — skipping migration-advance guard" >&2
        return 1
    fi
    if _migration_floor_may_advance; then
        echo "  ▸ [rollback-guard] the new source's migration is ahead of the rollback target — unsafe to roll back" >&2
        return 0
    fi
    echo "  ▸ [rollback-guard] the rollback target is at/ahead of the new migration — safe to roll back" >&2
    return 1
}

_binary_build_flag() {
    # One `agentdesk build-info` switch ($2) of binary $1: true, false or unknown. A missing
    # command, field or schema reads unknown, so a deleted constant refuses instead of "off".
    local value
    value="$(python3 - "$1" "$2" 2>/dev/null <<'PY'
import json
import subprocess
import sys

binary, field = sys.argv[1], sys.argv[2]
try:
    run = subprocess.run([binary, "build-info"], capture_output=True, timeout=30, check=True)
    data = json.loads(run.stdout)
except Exception:
    data = None
value = data.get(field) if isinstance(data, dict) and type(data.get("schema")) is int and data["schema"] == 1 else None
print("true" if value is True else "false" if value is False else "unknown")
PY
)" || value=unknown
    echo "${value:-unknown}"
}

_manifest_o_tui_writer() {
    # The O writer switch recorded by the last successful deploy, i.e. the build
    # now at .prev. Non-zero when the manifest or the field is absent.
    local manifest="$ADK_REL/runtime/release-source.json"
    [ -f "$manifest" ] || return 1
    python3 - "$manifest" <<'PY' 2>/dev/null
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
value = data.get("o_tui_writer")
if not isinstance(value, str) or not value:
    sys.exit(1)
print(value)
PY
}

_rollback_would_revert_o_ledger() {
    # Only first use raises the floor; an unused new build can still roll back after a failed deploy.
    local floor field
    for field in o_ledger_operator_resume o_ledger_input_notice o_ledger_scheduled_input_notice; do
        floor="$ADK_REL/o_store/${field#o_ledger_}.floor"
        [ -e "$floor" ] || [ -L "$floor" ] || continue
        if ! python3 - "$ADK_REL/runtime/release-source.json" "$field" <<'PY' 2>/dev/null
import json
import sys
try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        compatible = json.load(handle).get(sys.argv[2]) is True
except (OSError, ValueError, AttributeError):
    compatible = False
sys.exit(0 if compatible else 1)
PY
        then
            return 0
        fi
    done
    return 1
}

_binary_would_revert_o_ledger() {
    # Any used ledger format requires a reader this binary explicitly supports.
    local floor field
    for field in o_ledger_operator_resume o_ledger_input_notice o_ledger_scheduled_input_notice; do
        floor="$ADK_REL/o_store/${field#o_ledger_}.floor"
        [ -e "$floor" ] || [ -L "$floor" ] || continue
        [ "$(_binary_build_flag "$1" "$field")" = "true" ] || return 0
    done
    return 1
}

_rollback_would_revert_o_writer() {
    # 0 (refuse, no override) when the new binary may run the O writer and the rollback target
    # is not recorded as an O writer build: rolling back would return output to the Legacy relay.
    local new_value old_value
    new_value="$(_binary_build_flag "${REL_BINARY:-}" o_tui_writer)"
    if [ "$new_value" = "false" ]; then
        return 1
    fi
    old_value="$(_manifest_o_tui_writer || true)"
    if [ "$old_value" = "true" ]; then
        echo "  ▸ [rollback-guard] the rollback target is also an O writer build — safe to roll back" >&2
        return 1
    fi
    echo "  ▸ [rollback-guard] O writer switch is ${new_value} here and ${old_value:-unrecorded} on the rollback target — unsafe to roll back" >&2
    return 0
}

_rollback_would_revert_o_spool() {
    # Refuse before stopping when the target cannot prove it reads the current writer's format.
    local reason
    if reason="$(python3 - "${REL_BINARY:-}" "${REL_BINARY_BACKUP:-}" 2>/dev/null <<'PY'
import json
import subprocess
import sys

def capability(binary):
    run = subprocess.run([binary, "build-info"], capture_output=True, timeout=30, check=True)
    data = json.loads(run.stdout)
    if not isinstance(data, dict) or type(data.get("schema")) is not int or data["schema"] != 1:
        raise ValueError("unknown build-info schema")
    return data

try:
    version = capability(sys.argv[1]).get("o_spool_write_version")
    versions = capability(sys.argv[2]).get("o_spool_readable_versions")
    if type(version) is not int or version <= 0 or not isinstance(versions, list) or not versions:
        raise ValueError("missing or malformed spool capabilities")
    if any(type(item) is not int or item <= 0 for item in versions):
        raise ValueError("malformed spool reader versions")
except Exception:
    print("could not read valid O spool build-info capabilities")
    sys.exit(1)
if version not in versions:
    print(f"rollback target cannot read O spool write version {version}")
    sys.exit(1)
PY
)"; then
        return 1
    fi
    echo "  ▸ [rollback-guard] ${reason:-O spool capability check failed} — unsafe to roll back" >&2
    return 0
}

_external_artifact_would_skip_o_writer() {
    # 0 (refuse) when the AGENTDESK_DEPLOY_BINARY artifact may run the O writer or OperatorResume;
    # an artifact without `build-info` reads unknown and is refused.
    local value
    [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 1
    if [ "$(_binary_build_flag "$AGENTDESK_DEPLOY_BINARY" o_ledger_operator_resume)" != "false" ]; then
        echo "✗ OperatorResume capability requires this source's own build; external artifact refused" >&2
        return 0
    fi
    value="$(_binary_build_flag "$AGENTDESK_DEPLOY_BINARY" o_tui_writer)"
    [ "$value" != "false" ] || return 1
    echo "✗ O writer switch is ${value} in this artifact; AGENTDESK_DEPLOY_BINARY is refused — deploy a build of this source" >&2
    return 0
}

_signal_release_lock_pid() {
    local pid="$1" signal="$2" args=""
    # A lock file can be stale or corrupt; recheck argv before every signal.
    if [[ "$pid" =~ ^[1-9][0-9]*$ ]]; then
        args=$(ps -ww -o args= -p "$pid" 2>/dev/null || true)
    fi
    case "$args" in
        "$ADK_REL/bin/agentdesk dcserver"|"$ADK_REL/bin/agentdesk dcserver "*|\
        "$ADK_REL/bin/agentdesk --json dcserver"|"$ADK_REL/bin/agentdesk --json dcserver "*)
            kill "$signal" "$pid" 2>/dev/null ;;
        *)
            echo "  ⚠ Refusing signal $signal to lock PID $pid: not the release agentdesk dcserver" >&2
            return 1 ;;
    esac
}

_wait_release_stopped() {
    local target="$1" pid="$2" allow_sigkill="${3:-0}" wait_secs=0 job_loaded pid_alive
    while :; do
        job_loaded=0
        pid_alive=0
        if launchctl print "$target" >/dev/null 2>&1; then job_loaded=1; fi
        if [ -n "$pid" ] && _signal_release_lock_pid "$pid" -0; then
            pid_alive=1
        else
            pid=""
        fi
        if [ "$job_loaded" = 0 ] && [ "$pid_alive" = 0 ]; then
            echo "  ✓ release job unloaded and old process terminated (${wait_secs}s)"
            return 0
        fi
        if [ "$wait_secs" -ge 15 ]; then
            # Only the main stop path retains its existing SIGKILL escalation.
            if [ "$allow_sigkill" = 1 ] && [ "$pid_alive" = 1 ] && [ "$wait_secs" -eq 15 ]; then
                echo "  ⚠ PID $pid did not exit after 15s — checking before SIGKILL"
                _signal_release_lock_pid "$pid" -9 || true
                sleep 1
                wait_secs=16
                continue
            fi
            echo "  ✗ Release stop timed out for $target after ${wait_secs}s; refusing bootstrap" >&2
            return 1
        fi
        sleep 1
        wait_secs=$((wait_secs + 1))
    done
}

_capture_deploy_preexisting_reader_alarms() {
    local health_body
    DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
    DEPLOY_DEGRADED_BEFORE=""
    if health_body=$(curl -s --max-time 5 "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}/api/health" 2>/dev/null); then
        DEPLOY_PREEXISTING_READER_CHANNEL_IDS=$(printf '%s' "$health_body" | python3 -c '
import json
import re
import sys

body = json.load(sys.stdin)
reasons = body.get("degraded_reasons") if isinstance(body, dict) else None
if not isinstance(reasons, list) or not all(isinstance(reason, str) for reason in reasons):
    raise ValueError("invalid degraded_reasons")
ids = []
for reason in reasons:
    match = re.fullmatch(r"tui_o:too_many_readers:([0-9]+)", reason)
    if match and match[1] not in ids:
        ids.append(match[1])
print("|".join(ids))
' 2>/dev/null) || DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
        DEPLOY_DEGRADED_BEFORE=$(_deploy_degraded_before_blocking "$health_body" || true)
    fi
    echo "▸ Pre-existing reader-count alarms (non-blocking after deploy): ${DEPLOY_PREEXISTING_READER_CHANNEL_IDS:-none}"
}

# Restore the last-known-good release binary and its policies, then restart.
# Invoked from the EXIT trap (via _cleanup_on_exit) whenever the binary was
# promoted but the deploy never reached DEPLOY_OK — i.e. ANY non-zero exit after
# promotion, not only the explicit health-check branch (an unguarded
# post-promotion command failing under `set -e` is covered too). Every step
# except confirming the stop and restarting is best-effort: a failed re-lock
# cannot skip restart, but an unfinished bootout must not race bootstrap.
_rollback_release_binary() {
    local rel_binary="${REL_BINARY:-}"
    local rel_backup="${REL_BINARY_BACKUP:-}"
    local plist="${PLIST_REL:-}"
    local rel_port="${REL_PORT:-${AGENTDESK_REL_PORT:-${ADK_DEFAULT_PORT:-8791}}}"
    local domain rollback_pid=""

    [ -n "$rel_binary" ] && [ -n "$plist" ] || return 0
    if [ ! -f "$rel_backup" ]; then
        echo "⚠ No rollback backup available (${rel_backup:-unset} missing) — cannot auto-rollback"
        return 0
    fi

    # #4348 Defect 2: fail-forward instead of bricking when the new binary
    # advanced the shared Postgres schema past what the rollback target can boot.
    if _rollback_would_brick_on_migration; then
        echo ""
        echo "🛑 ROLLBACK REFUSED — schema migrations advanced beyond the rollback target (#4348)"
        echo "   The new binary already applied a Postgres migration to the SHARED database that"
        echo "   the previous binary ($rel_backup) does not embed. Restarting the old binary would"
        echo "   fail with 'migration was previously applied but is missing in the resolved"
        echo "   migrations' and REFUSE TO BOOT. Because the migration row lives in the shared"
        echo "   Postgres, rolling back would ALSO brick every other node on its next restart —"
        echo "   turning a one-node deploy failure into a cluster-wide outage."
        echo ""
        echo "   FAIL-FORWARD: leaving the NEW binary live (it is what is currently running under"
        echo "   launchd). The rollback backup at $rel_backup (with policies.prev, if any) is kept for manual use."
        echo ""
        echo "   MANUAL INTERVENTION REQUIRED:"
        echo "     1. Check whether the new binary is actually serving:"
        echo "          curl -s http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/health"
        echo "        If it reports server_up/db/dashboard true, the deploy likely tripped a"
        echo "        readiness edge case — confirm it is serving and no rollback is needed."
        echo "     2. If the new binary is genuinely broken, FIX FORWARD: patch the code and"
        echo "        redeploy. Do NOT downgrade the binary while the newer migration is applied."
        echo "     3. A manual downgrade is only safe AFTER you revert the migration on the shared"
        echo "        Postgres. To force the classic auto-rollback on a re-run (once the DB is"
        echo "        reverted), set AGENTDESK_DEPLOY_FORCE_ROLLBACK=1."
        echo "     4. Release logs: ${ADK_REL:-}/logs/"
        echo ""
        return 0
    fi

    if _rollback_would_revert_o_writer; then
        echo ""
        echo "🛑 ROLLBACK REFUSED — the rollback target is not an O writer build"
        echo "   Restarting $rel_backup would hand Discord output back to the Legacy relay."
        echo "   FAIL-FORWARD: the NEW binary stays live; $rel_backup is preserved for manual use."
        echo "   Check http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/health and fix forward."
        echo "   Release logs: ${ADK_REL:-}/logs/"
        echo ""
        return 0
    fi

    if _rollback_would_revert_o_ledger; then
        echo "🛑 ROLLBACK REFUSED — O ledger floor requires a compatible reader"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    if _rollback_would_revert_o_child_store; then
        echo "🛑 ROLLBACK REFUSED — O child store floor requires a complete child-output reader"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    if _rollback_would_revert_o_spool; then
        echo "🛑 ROLLBACK REFUSED — the rollback target must read the current O spool format"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    echo "↩ Rolling back release binary to previous good version..."
    domain="$(_launchd_domain)" || domain="gui/$(id -u 2>/dev/null)"
    # Stop the crash-looping new process before swapping the binary back.
    # NOTE: bootstrap may not spawn process (runs=0) despite rc=0 (#5151 root cause).
    # Release rollback has start_release_tmux_fallback + wait_for_http_service_health; if bootstrap
    # succeeds but process doesn't spawn, tmux fallback will restart via SSH.
    # Observed issue (#5151): explicit kickstart required after bootstrap. Scope: PG tunnel
    # only for now; release rollback suitable for future unification if measured necessary.
    if [ -f "$ADK_REL/runtime/dcserver.lock" ]; then
        rollback_pid=$(cat "$ADK_REL/runtime/dcserver.lock" 2>/dev/null || true)
    fi
    if ! launchctl bootout "$domain/$plist"; then
        echo "⚠ Rollback bootout failed for $domain/$plist — checking whether release stopped" >&2
    fi
    tmux kill-session -t "${AGENTDESK_RELEASE_TMUX_SESSION:-AgentDesk-dcserver-release-manual}" 2>/dev/null || true
    if ! _wait_release_stopped "$domain/$plist" "$rollback_pid"; then
        echo "✗ Rollback stop was not confirmed — backup preserved; manual intervention required" >&2
        return 0
    fi
    local refused=0
    # The stopped binary may have created the child floor after the first check: judged again.
    if _rollback_would_revert_o_child_store; then
        echo "🛑 ROLLBACK REFUSED — an O child store floor appeared before the swap"
        echo "   The new binary restarts unswapped; $rel_backup is preserved. Fix forward with a compatible build."
        refused=1
    else
        # The bad binary is never locked (uchg is deferred to the success path), so
        # nouchg here is defensive. mv is an atomic same-dir rename: the backup
        # replaces the bad binary in one step — at no instant are both copies gone.
        chflags nouchg "$rel_binary" 2>/dev/null || true
        if ! rm -f "$rel_binary.source.json" || ! mv -f "$rel_backup" "$rel_binary"; then
            echo "✗ Failed to restore previous binary from $rel_backup — manual intervention required"
            return 0
        fi
        # #3858 finding 3: re-lock is best-effort and MUST NOT abort the restart
        # below. A failed chflags can never leave the good binary restored but the
        # service stopped.
        if [ -f "$rel_backup.source.json" ]; then
            mv -f "$rel_backup.source.json" "$rel_binary.source.json" || true
        fi
        chflags uchg "$rel_binary" 2>/dev/null || true
        _restore_policy_generation "$ADK_REL"
        echo "↩ Previous binary restored — restarting release..."
    fi
    xattr -d com.apple.quarantine "$HOME/Library/LaunchAgents/$plist.plist" 2>/dev/null || true
    if ! launchctl bootstrap "$domain" "$HOME/Library/LaunchAgents/$plist.plist"; then
        echo "⚠ launchd bootstrap failed during rollback — using tmux fallback"
        start_release_tmux_fallback || true
    fi
    if (unset AGENTDESK_DEPLOY_ALLOW_DEGRADED; wait_for_http_service_health "$plist" "$rel_port" "$DEPLOY_HEALTH_RETRIES" "$DEPLOY_HEALTH_DELAY_SECS" 1 1 1 1); then
        if [ "$refused" = 1 ]; then
            echo "✓ New binary restarted healthy on :${rel_port} — rollback refused"
        else
            echo "✓ Rollback succeeded — release healthy on :${rel_port} with previous binary"
        fi
    else
        echo "✗ Rollback restart did not reach healthy state — manual intervention required (logs: ${ADK_REL:-}/logs/)"
    fi
}

_cleanup_owned_pg_tunnel_preflight() {
    local pid="${PG_TUNNEL_PREFLIGHT_PID:-}" attempts=0
    if [ -n "$pid" ]; then
        if kill -0 "$pid" 2>/dev/null; then
            kill -TERM "$pid" 2>/dev/null || true
            while kill -0 "$pid" 2>/dev/null && [ "$attempts" -lt 25 ]; do
                sleep 0.2
                attempts=$((attempts + 1))
            done
            if kill -0 "$pid" 2>/dev/null; then
                kill -KILL "$pid" 2>/dev/null || true
            fi
        fi
        # Reap the child on every exit path, including an early SSH failure.
        wait "$pid" 2>/dev/null || true
    fi
    PG_TUNNEL_PREFLIGHT_PID=""
    [ -z "${PG_TUNNEL_PREFLIGHT_CONNINFO_DIR:-}" ] || rm -rf "$PG_TUNNEL_PREFLIGHT_CONNINFO_DIR" 2>/dev/null || true
    [ -z "${PG_TUNNEL_PREFLIGHT_PASSWORD_FILE:-}" ] || rm -f "$PG_TUNNEL_PREFLIGHT_PASSWORD_FILE" 2>/dev/null || true
    PG_TUNNEL_PREFLIGHT_CONNINFO_DIR=""
    PG_TUNNEL_PREFLIGHT_PASSWORD_FILE=""
}

_reset_pg_tunnel_rollback_state() {
    PG_TUNNEL_ROLLBACK_ARMED=0
    PG_TUNNEL_ROLLBACK_DIR=""
    PG_TUNNEL_ROLLBACK_JOB_LOADED=0
    PG_TUNNEL_ROLLBACK_MANUAL_KIND="none"
    PG_TUNNEL_ROLLBACK_MANUAL_CONFIG=""
    PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE=""
}

_pg_canonical_listener_absent() {
    command -v lsof >/dev/null 2>&1 || return 1
    ! lsof -nP -a -iTCP@127.0.0.1:15432 -sTCP:LISTEN >/dev/null 2>&1
}

_pg_wait_canonical_listener_absent() {
    local attempt=0
    while [ "$attempt" -lt 25 ]; do
        _pg_canonical_listener_absent && return 0
        sleep 0.2
        attempt=$((attempt + 1))
    done
    return 1
}

_pg_report_rollback_recovery() {
    local backup=${1:-unknown}
    echo "⚠ PG tunnel rollback incomplete; recovery material retained at $backup" >&2
    echo "  Manual recovery: clear the canonical :15432 listener, inspect state, then restore" >&2
    echo "  the saved wrapper/plist and restart the prior launchd or manual tunnel." >&2
}

_rollback_pg_tunnel_migration() {
    local domain="${PG_TUNNEL_LAUNCHD_DOMAIN:-}" bin="${PG_TUNNEL_BIN:-}"
    local plist="${PG_TUNNEL_PLIST_PATH:-}" backup="${PG_TUNNEL_ROLLBACK_DIR:-}"
    local restore_ok=1 readiness_ok=0
    [ "${PG_TUNNEL_ROLLBACK_ARMED:-0}" = 1 ] || return 0
    if [ -z "$domain" ] || [ -z "$bin" ] || [ -z "$plist" ] || [ -z "$backup" ]; then
        echo "✗ PG tunnel rollback state is incomplete" >&2
        _pg_report_rollback_recovery "${backup:-unknown}"
        return 1
    fi

    echo "↩ Restoring previous PG tunnel state..." >&2
    launchctl bootout "$domain/${PG_TUNNEL_LABEL:-com.agentdesk.pg-tunnel}" 2>/dev/null || true
    if ! _pg_wait_canonical_listener_absent; then
        echo "✗ New PG tunnel listener survived rollback bootout; refusing restore bind race" >&2
        _pg_report_rollback_recovery "$backup"
        return 1
    fi
    if [ -e "$backup/wrapper" ]; then
        if ! install -m 0755 "$backup/wrapper" "$bin" 2>/dev/null; then
            echo "✗ Failed to restore PG tunnel wrapper" >&2
            restore_ok=0
        fi
    elif ! rm -f "$bin" 2>/dev/null; then
        echo "✗ Failed to remove newly installed PG tunnel wrapper" >&2
        restore_ok=0
    fi
    if [ -e "$backup/plist" ]; then
        if ! cp -p "$backup/plist" "$plist.tmp" 2>/dev/null \
          || ! mv -f "$plist.tmp" "$plist" 2>/dev/null; then
            echo "✗ Failed to restore PG tunnel launchd plist" >&2
            restore_ok=0
        fi
    elif ! rm -f "$plist" "$plist.tmp" 2>/dev/null; then
        echo "✗ Failed to remove newly installed PG tunnel launchd plist" >&2
        restore_ok=0
    fi

    if [ "$restore_ok" = 1 ]; then
        if [ "${PG_TUNNEL_ROLLBACK_JOB_LOADED:-0}" = 1 ]; then
            # #5151: bootstrap only loads the plist; it does not guarantee that launchd
            # spawns the process (observed rc=0 with runs=0 despite RunAtLoad/KeepAlive).
            # The explicit kickstart is what actually brings the tunnel back, so rollback
            # must treat a kickstart failure as a restore failure too.
            if [ ! -f "$plist" ] \
              || ! launchctl bootstrap "$domain" "$plist" 2>/dev/null \
              || ! launchctl kickstart -k "$domain/${PG_TUNNEL_LABEL:-com.agentdesk.pg-tunnel}" 2>/dev/null; then
                echo "✗ Failed to restart previous PG tunnel launchd job" >&2
                restore_ok=0
            fi
        elif [ "${PG_TUNNEL_ROLLBACK_MANUAL_KIND:-none}" != none ]; then
            if [ ! -x "${PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE:-}" ] \
              || [ ! -r "${PG_TUNNEL_ROLLBACK_MANUAL_CONFIG:-}" ] \
              || ! "$PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE" --restore-canonical \
                    "$PG_TUNNEL_ROLLBACK_MANUAL_CONFIG" \
                    "$PG_TUNNEL_ROLLBACK_MANUAL_KIND" >/dev/null 2>&1; then
                echo "✗ Failed to restart previous manual PG tunnel" >&2
                restore_ok=0
            fi
        fi
    fi

    if [ "$restore_ok" = 1 ]; then
        if [ "${PG_TUNNEL_ROLLBACK_JOB_LOADED:-0}" = 1 ]; then
            if _pg_sql_probe 15432 12; then
                readiness_ok=1
            else
                echo "✗ Restored PG tunnel did not become SQL-ready on :15432 after launchd throttle window" >&2
            fi
            _cleanup_owned_pg_tunnel_preflight
        elif [ "${PG_TUNNEL_ROLLBACK_MANUAL_KIND:-none}" != none ]; then
            if _pg_sql_probe 15432; then
                readiness_ok=1
            else
                echo "✗ Restored PG tunnel did not become SQL-ready on :15432" >&2
            fi
            _cleanup_owned_pg_tunnel_preflight
        elif _pg_wait_canonical_listener_absent; then
            readiness_ok=1
        else
            echo "✗ Restored no-tunnel state still has a listener on :15432" >&2
        fi
    fi
    if [ "$restore_ok" = 1 ] && [ "$readiness_ok" = 1 ]; then
        if rm -rf "$backup" 2>/dev/null; then
            _reset_pg_tunnel_rollback_state
            echo "✓ Previous PG tunnel state restored and verified" >&2
            return 0
        fi
        echo "✗ Previous PG tunnel state is verified but rollback backup cleanup failed" >&2
    fi
    _pg_report_rollback_recovery "$backup"
    return 1
}


_migration_floor_artifact_path() {
    # An older artifact may be the only binary that boots against the live schema.
    local base="$1" path="$1" n=0
    while [ -e "$path" ]; do
        n=$((n + 1))
        path="$base.$n"
    done
    printf '%s' "$path"
}

_preserve_staged_binary_for_recovery() {
    # Clearing STAGED_BINARY is what keeps the staging cleanup from deleting it.
    local target
    [ -n "${STAGED_BINARY:-}" ] && [ -e "${STAGED_BINARY:-}" ] || return 1
    target="$(_migration_floor_artifact_path "$ADK_REL/bin/agentdesk.migration-floor-recovery")"
    if mv -f "$STAGED_BINARY" "$target"; then
        if [ -f "$STAGED_BINARY.source.json" ]; then
            mv -f "$STAGED_BINARY.source.json" "$target.source.json" || true
        fi
        STAGED_BINARY=""
        echo "   Migration-capable binary preserved at $target"
        return 0
    fi
    echo "   ⚠ Could not preserve the staged binary at $target; it remains at $STAGED_BINARY" >&2
    STAGED_BINARY=""
    return 1
}




_recover_or_preserve_past_migration_floor() {
    local rel_binary="${REL_BINARY:-$ADK_REL/bin/agentdesk}"
    local keep

    [ -n "${STAGED_BINARY:-}" ] && [ -e "${STAGED_BINARY:-}" ] || return 0

    echo ""
    echo "🛑 DEPLOY ABORTED PAST THE MIGRATION FLOOR"
    echo "   Postgres may already carry a migration that $rel_binary does not embed,"
    echo "   so that binary could refuse to boot and launchd would crash-loop it."

    # Staging happens in this directory, so installing is a same-filesystem
    # rename: a running process keeps its own image and nothing is stopped.
    # Whatever restarts next -- including a crash loop's own respawn -- gets a
    # binary that boots.
    chflags nouchg "$rel_binary" 2>/dev/null || true
    if [ -e "$rel_binary" ]; then
        keep="$(_migration_floor_artifact_path "$ADK_REL/bin/agentdesk.pre-migration-floor")"
        if ! cp -p "$rel_binary" "$keep" 2>/dev/null; then
            rm -f "$keep" 2>/dev/null || true
            echo "✗ Could not keep a copy of $rel_binary — refusing to overwrite it" >&2
            _preserve_staged_binary_for_recovery || true
            echo "   Free space under $ADK_REL/bin, then redeploy." >&2
            return 0
        fi
        echo "   Replaced binary kept at $keep"
    fi
    if [ -f "$rel_binary.source.json" ] && [ -f "${keep:-}" ]; then
        cp -p "$rel_binary.source.json" "$keep.source.json" || true
    fi
    if ! rm -f "$rel_binary.source.json" || ! mv -f "$STAGED_BINARY" "$rel_binary"; then
        echo "✗ Could not install the staged binary over $rel_binary" >&2
        _preserve_staged_binary_for_recovery || true
        return 0
    fi
    if [ -f "$STAGED_BINARY.source.json" ]; then
        mv -f "$STAGED_BINARY.source.json" "$rel_binary.source.json" || true
    fi
    STAGED_BINARY=""
    echo "✓ Installed the binary that ran the database migration at $rel_binary."
    echo "   The running process keeps its own image; the next restart picks this up."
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

_self_hosted_release_session() {
    [ "$DEPLOY_DETACHED_CHILD" != "1" ] || return 1
    [ -n "${TMUX:-}" ] || return 1
    [ -n "$REPORT_CHANNEL_ID" ] || return 1
    [ -n "$REPORT_PROVIDER" ] || return 1
    return 0
}

_resolve_deploy_peers() {
    if [ "${#DEPLOY_PEERS_OVERRIDE[@]}" -gt 0 ]; then
        printf '%s\n' "${DEPLOY_PEERS_OVERRIDE[@]}"
        return 0
    fi
    if [ -n "${AGENTDESK_DEPLOY_PEERS:-}" ]; then
        printf '%s\n' "$AGENTDESK_DEPLOY_PEERS" \
            | tr ',' '\n' \
            | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//' \
            | grep -vE '^$'
        return 0
    fi
    _read_deploy_peers_file
}

_read_deploy_peers_file() {
    [ -f "$DEPLOY_PEERS_FILE" ] || return 0
    sed -E 's/[[:space:]]*#.*$//; s/^[[:space:]]+//; s/[[:space:]]+$//; /^$/d' "$DEPLOY_PEERS_FILE"
}

_deploy_peer_env_prelude() {
    printf 'AGENTDESK_DEPLOY_PEER_INVOCATION=1 AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=%q' \
        "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}"
    local name value
    # Host-local paths (binary, repo, root, lock) are deliberately absent: the peer resolves
    # its own under the root its verdict is read from.
    for name in \
        AGENTDESK_CODESIGN_IDENTITY \
        AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN \
        AGENTDESK_CODESIGN_KEYCHAIN_NAME \
        AGENTDESK_DEPLOY_ALL_NODES \
        AGENTDESK_DEPLOY_DELAY_SECS \
        AGENTDESK_DEPLOY_FAST \
        AGENTDESK_DEPLOY_HEALTH_DELAY_SECS \
        AGENTDESK_DEPLOY_HEALTH_RETRIES \
        AGENTDESK_DEPLOY_PEERS \
        AGENTDESK_DEPLOY_PEERS_FILE \
        AGENTDESK_DEPLOY_PEER_BOOT_WAIT_SECS \
        AGENTDESK_DEPLOY_SKIP_BUILD_CACHE_CLEANUP \
        AGENTDESK_DEPLOY_SKIP_FRESHNESS \
        AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS \
        AGENTDESK_DEPLOY_TARGET_SHA \
        AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT \
        AGENTDESK_DEPLOY_ALLOW_DEGRADED \
        AGENTDESK_DEPLOY_MAX_LOADAVG \
        AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL \
        AGENTDESK_DEPLOY_HIGH_CPU_PCT \
        AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO \
        AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED \
        AGENTDESK_DEPLOY_TEST_MODE \
        AGENTDESK_REL_PORT \
        AGENTDESK_REPORT_CHANNEL_ID \
        AGENTDESK_REPORT_PROVIDER \
        AGENTDESK_SKIP_TURN_DRAIN \
        AGENTDESK_POST_DEPLOY_SMOKE_SCOPE \
        AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS \
        AGENTDESK_BUNDLE_ID \
        AGENTDESK_DCSERVER_LABEL \
        AGENTDESK_PLIST_REL \
        OBSIDIAN_VAULT_ROOT \
        AGENTDESK_OBSIDIAN_AGENTS_SRC
    do
        value="${!name:-}"
        [ -n "$value" ] || continue
        printf ' %s=%q' "$name" "$value"
    done
}

_probe_peer_deploy_state() {
    local peer="$1"
    local peer_log_path="$2"
    local peer_manifest_path="$3"
    local peer_health_port="$4"
    local remote_probe_command

    remote_probe_command="$(cat <<EOF
python3 - $(printf '%q' "$peer_log_path") $(printf '%q' "$peer_manifest_path") $(printf '%q' "$peer_health_port") <<'PY'
import json
import re
import sys
import urllib.request

log_path, manifest_path, health_port = sys.argv[1:]


def clean(value):
    return str(value).replace("\\t", " ").replace("\\r", " ").replace("\\n", " ")[:240]


marker_status = "missing"
marker_detail = "no terminal marker"
peer_binary_failure = ""
# #5071 S0b r2 F2: the port the health body is read from must come from the SAME
# log the terminal marker comes from, because that log is one deploy runs whole
# transcript (deploy-release.sh re-execs itself detached with stdout redirected to
# AGENTDESK_DEPLOY_LOG, so the port line and the marker are written by one
# process). Taking it from the config the deploy host pre-read over ssh instead
# let the three verdict axes describe two different things: marker and repo head
# from the target deploy, body from whatever else happened to be listening on
# that port. Empty when the log has not reached its health stage yet, or names no
# port at all, and that is fail-closed by construction below.
health_port_from_log = ""
peer_baseline = "none"
peer_readers = ""
try:
    with open(log_path, encoding="utf-8", errors="replace") as handle:
        for raw_line in handle:
            line = raw_line.rstrip("\\r\\n")
            if line == "═══ Deploy Complete ═══":
                marker_status = "success"
                marker_detail = line
            elif re.fullmatch(r"═══ DEPLOY FAILED \\(exit=[0-9]+\\) ═══", line):
                marker_status = "failure"
                marker_detail = peer_binary_failure or line
            elif line.startswith("✗ DEPLOY_FAILED_PEER: "):
                peer_binary_failure = line[len("✗ "):]
            elif line.startswith("▸ [rollback-verdict] "):
                # #8496: the peer keep-new baseline, from the log that carries its marker.
                kept = re.fullmatch(r"▸ \\[rollback-verdict\\] keep-new blocking=<[^<>]*> before=<([A-Za-z0-9_:.,%~|-]+)> new=<none>", line)
                peer_baseline = f"kept:{kept.group(1)}" if kept and kept.group(1) != "none" else "none"
            elif line.startswith("▸ Pre-existing reader-count alarms (non-blocking after deploy): "):
                ids = line.rsplit(": ", 1)[1]
                peer_readers = ids if re.fullmatch(r"[0-9]+(?:[|][0-9]+)*", ids) else ""
            else:
                port_match = re.fullmatch(
                    r"▸ Waiting for release health on :([0-9]+)\\.\\.\\.", line
                )
                if port_match:
                    # Last one wins, matching how the marker scan above keeps the
                    # last marker it sees.
                    health_port_from_log = port_match.group(1)
except OSError as exc:
    marker_detail = f"log unavailable: {exc.strerror or type(exc).__name__}"

repo_head = "unavailable"
repo_detail = "manifest unavailable"
try:
    with open(manifest_path, encoding="utf-8") as handle:
        manifest = json.load(handle)
    value = manifest.get("repo_head") if isinstance(manifest, dict) else None
    if isinstance(value, str) and value:
        repo_head = value
        repo_detail = "read"
    else:
        repo_detail = "repo_head missing"
except (OSError, ValueError) as exc:
    repo_detail = f"manifest unreadable: {type(exc).__name__}"

health_status = "false"
health_detail = "request not completed"
health_body = ""
# Fail-closed, deliberately WITHOUT falling back to the pre-read config port: a
# fallback would restore the unbound composite this parse exists to remove, and
# would do it on exactly the runs where the two ports disagree. A log that names
# no port yet simply leaves the health axis red and the caller polls again; the
# port line is printed before the success marker on every path that can produce
# one, so a log carrying the marker carries the port too.
if not health_port_from_log:
    health_detail = "health port not named in the peer deploy log"
else:
    # The pre-read port stays in the report as a drift signal only. It is never
    # what gets requested.
    port_note = f"port={health_port_from_log}"
    if health_port_from_log != health_port:
        port_note = f"port={health_port_from_log} (config pre-read said {health_port})"
    try:
        with urllib.request.urlopen(
            f"http://127.0.0.1:{health_port_from_log}/api/health", timeout=5
        ) as response:
            health = json.load(response)
        health_ok = isinstance(health, dict) and health.get("ok") is True
        health_status = "true" if health_ok else "false"
        status = health.get("status", "missing") if isinstance(health, dict) else "invalid body"
        health_detail = f"ok={health_status}, status={status}, {port_note}"
        if isinstance(health, dict):
            # Reserialized, not byte-for-byte: the body is parsed and dumped
            # again, so key order and whitespace are pythons and only the JSON
            # value survives. That is all the DEPLOY HOST needs to put it through
            # health_json_is_ready -- see the note at that call -- and the reparse
            # is what guarantees the field below is one line. Anything that fails
            # to parse as an object leaves this empty, which the caller reads as
            # not-ready.
            health_body = json.dumps(health, separators=(",", ":"))
    except Exception as exc:
        health_detail = f"request failed: {type(exc).__name__}, {port_note}"

fields = [
    clean(value)
    for value in (
        marker_status,
        marker_detail,
        repo_head,
        repo_detail,
        health_status,
        health_detail,
    )
]
# The body is the ONE field that must not go through clean(): it is an input to a
# predicate, not a human-facing digest, and the 240-char cut clean() applies would
# leave every real body unparseable. It stays inside a single tab-delimited field
# because json.dumps of a parsed object is emitted on one line with every tab and
# newline inside a string escaped, and it is placed LAST so an empty one is the
# trailing field rather than a shift of the fields before it.
# (No apostrophes above, deliberately: this block lives in a heredoc nested inside
# a command substitution, where a lone one unbalances the quote scan bash runs
# over the text and the whole script stops parsing.)
fields.append(health_body)
fields.append(peer_baseline)
fields.append(f"readers:{peer_readers}")
print("\\t".join(fields))
PY
EOF
)"

    ssh \
        -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" \
        -o ServerAliveInterval=5 \
        -o ServerAliveCountMax=1 \
        "$peer" "bash -lc $(printf '%q' "$remote_probe_command")"
}

_report_peer_verdict_failure() {
    local peer="$1"
    local reason="$2"
    local marker_status="$3"
    local marker_detail="$4"
    local expected_repo_head="$5"
    local observed_repo_head="$6"
    local repo_detail="$7"
    local health_status="$8"
    local health_ready="$9"
    local health_detail="${10}"
    local peer_health_port="${11:-}"

    echo "✗ [peer:$peer] verdict failed: $reason"
    echo "  terminal marker: $marker_status ($marker_detail)"
    echo "  repo head: expected=$expected_repo_head observed=$observed_repo_head ($repo_detail)"
    # Both axes: the raw `ok` the body reported AND the deploy-readiness verdict
    # derived from it. They legitimately disagree on a standby node, so printing
    # only one of them leaves the operator unable to tell "the peer is not ready"
    # from "the peer is ready and simply not the gateway".
    echo "  health: ok=$health_status ready=$health_ready ($health_detail)"
    if [ -n "$peer_health_port" ]; then
        # The config pre-read, shown for drift only. The port actually requested is
        # the one the peer deploy log names, and it is reported inside
        # health_detail above (#5071 S0b r2 F2).
        echo "  health check port: $peer_health_port (config pre-read; the probe requests the port named in the peer deploy log)"
    fi
}

_wait_for_peer_deploy_verdict() {
    local peer="$1"
    local peer_log_path="$2"
    local peer_manifest_path="$3"
    local peer_health_port="$4"
    local expected_repo_head="$5"
    local timeout_secs="$DEPLOY_PEER_VERDICT_TIMEOUT_SECS"
    local poll_interval_secs="$DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS"
    # The deploy host's reader snapshot is no evidence about a peer's old runtime.
    local DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""

    case "$timeout_secs" in
        ''|*[!0-9]*)
            echo "✗ [peer:$peer] invalid verdict timeout: $timeout_secs"
            return 1
            ;;
    esac
    case "$poll_interval_secs" in
        ''|*[!0-9]*|0)
            echo "✗ [peer:$peer] invalid verdict poll interval: $poll_interval_secs"
            return 1
            ;;
    esac

    local deadline=$((SECONDS + timeout_secs))
    local marker_status="unknown"
    local marker_detail="not probed"
    local observed_repo_head="unavailable"
    local repo_detail="not probed"
    local health_status="false"
    local health_detail="not probed"
    local health_body=""
    local health_ready="false"
    local probe_output peer_baseline peer_readers

    while :; do
        health_body="" peer_baseline="" peer_readers=""
        if probe_output="$(_probe_peer_deploy_state \
            "$peer" "$peer_log_path" "$peer_manifest_path" "$peer_health_port")"; then
            IFS=$'\t' read -r \
                marker_status marker_detail observed_repo_head repo_detail health_status health_detail \
                health_body peer_baseline peer_readers \
                <<<"$probe_output"
            PEER_VERDICT_MARKER="$marker_status"
        else
            marker_status="unknown"
            marker_detail="peer probe failed"
            observed_repo_head="unavailable"
            repo_detail="peer probe failed"
            health_status="false"
            health_detail="peer probe failed"
        fi

        # The peer's health axis is judged by the SAME predicate the local deploy
        # readiness wait uses, with the same allow flags (see the
        # wait_for_http_service_health call that gates the release restart), rather
        # than by a second opinion built on `ok` alone. `ok` is the gateway-role
        # answer: a correctly settled standby peer reports ok=false with
        # degraded_reasons that are all `provider:<name>:gateway_standby`, so the
        # old test could never go green on one and the peer leg burned the whole
        # verdict timeout before failing. health_json_is_ready already accepts that
        # shape (its cluster_standby branch), so calling it is what makes the two
        # consumers of one judgement agree.
        #
        # It runs HERE, on the deploy host, over the body the probe carried back --
        # the peer has the same _defaults.sh after the pre-sync, but the probe's
        # stdout is the tab-delimited channel parsed just above, and the predicate
        # writes operator diagnostics to stdout. Judging the transported body keeps
        # that channel a pure data channel and keeps one implementation deciding.
        # The transported body is a semantic reserialization of what /api/health
        # returned (parsed, then re-dumped), not the response bytes; the predicate
        # reads JSON values, so that is the same input to it.
        #
        # The body is bound to THIS deploy, not merely to this host: the probe
        # requests the port its own log scan read out of the peer deploy log that
        # produced the marker (#5071 S0b r2 F2), so a stale process listening on
        # some other port cannot supply the ready body for a deploy it is not.
        #
        # Fail-closed is preserved on every path that is not a body proven ready: a
        # failed probe, an unreachable or unparseable /api/health (empty
        # health_body), and a body the predicate rejects all leave this false.
        # health_body is cleared before each probe so a later iteration can never
        # be judged on an earlier one's body.
        health_ready="false"
        if [ -n "$health_body" ] \
            && health_json_is_ready "$health_body" 1 1 1 1 >/dev/null 2>&1; then
            health_ready="true"
        elif [ -n "$health_body" ] && _deploy_peer_kept_preexisting "$health_body" "$peer_baseline" "$peer_readers"; then
            health_ready="true"
        fi

        if [ "$marker_status" = "success" ] \
            && [ "$observed_repo_head" = "$expected_repo_head" ] \
            && [ "$health_ready" = "true" ]; then
            echo "✓ [peer:$peer] deploy verified: terminal marker, repo head, health ready=true (ok=$health_status)"
            if [ "$health_status" != "true" ]; then
                echo "  [peer:$peer] NODE HEALTH: degraded ($(_health_json_reasons "$health_body")) — not caused by this deploy and not cleared by one"
            fi
            return 0
        fi

        if [ "$marker_status" = "failure" ]; then
            _report_peer_verdict_failure "$peer" "peer log ended in failure" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        if [ "$marker_status" = "success" ] \
            && [ "$observed_repo_head" != "unavailable" ] \
            && [ "$observed_repo_head" != "$expected_repo_head" ]; then
            _report_peer_verdict_failure "$peer" "repo head does not match the deploy target" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        if [ "$SECONDS" -ge "$deadline" ]; then
            # Only explain the health axis when it is what refused, and only a
            # degraded body has reasons to explain. A marker or head timeout
            # must not name reasons the health axis accepted.
            local blocking=""
            if [ "$health_ready" != "true" ] && [ -n "$health_body" ] \
                && [ "$(_health_json_status "$health_body")" = "degraded" ]; then
                blocking=$(_health_json_deploy_blocking_reasons "$health_body" \
                    "$(_health_json_deploy_nonblocking_ere_for_body "$health_body" 1 1)")
            fi
            _report_peer_verdict_failure "$peer" \
                "timed out after ${timeout_secs}s${blocking:+ (deploy-blocking: $blocking)}" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        local remaining_secs=$((deadline - SECONDS))
        local sleep_secs="$poll_interval_secs"
        if [ "$sleep_secs" -gt "$remaining_secs" ]; then
            sleep_secs="$remaining_secs"
        fi
        sleep "$sleep_secs"
    done
}

_peer_binary_platform() {
    local macos sdk
    [ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || return 1
    printf 'arch=arm64\n'
    (cd "$REPO" && rustc -vV) || return 1
    macos="$(sw_vers -productVersion)" || return 1
    sdk="$(xcrun --show-sdk-version)" || return 1
    printf 'macos=%s\nsdk=%s\ndeployment_target=%s\n' "$macos" "$sdk" "${MACOSX_DEPLOYMENT_TARGET:-default}"
}

_peer_binary_platform_difference() {
    python3 - "$1" "$2" "${3:-local}" "${4:-remote}" <<'PY'
import itertools
import sys

left, right, left_name, right_name = sys.argv[1:]
pairs = itertools.zip_longest(left.splitlines(), right.splitlines(), fillvalue='<missing>')
differences = [f'{left_name}={a!r} {right_name}={b!r}' for a, b in pairs if a != b]
print('; '.join(differences[:2]))
PY
}

_peer_binary_signature() {
    local details
    codesign --verify --strict "$1" 2>/dev/null || return 1
    details="$(codesign -dvvv "$1" 2>&1)" || return 1
    printf '%s\n' "$details" | grep -q '^CDHash=.' || return 1
    printf '%s\n' "$details" | grep -q '^Identifier=.' || return 1
    printf '%s\n' "$details" | grep -E '^(Identifier=|CDHash=|Authority=|Signature=)'
}

_verify_peer_binary() {
    local directory="$1" sha="$2" platform signature failure
    PEER_BINARY_FAILURE="platform probe failed"
    platform="$(_peer_binary_platform)" || return 1
    PEER_BINARY_FAILURE="signature verification failed"
    signature="$(_peer_binary_signature "$directory/agentdesk")" || return 1
    if failure="$(python3 - "$directory" "$sha" "$platform" "$signature" "$DEPLOY_BUILD_PROFILE" <<'PY'
import hashlib
import itertools
import json
import os
import subprocess
import sys
from pathlib import Path

directory, sha, platform, signature, profile = sys.argv[1:]
binary = Path(directory) / 'agentdesk'
try:
    manifest = json.loads((Path(directory) / 'manifest.json').read_text())
    for field, expected in [('format', 1), ('source_sha', sha), ('platform', platform),
                            ('profile', profile), ('signature', signature),
                            ('size', binary.stat().st_size)]:
        if manifest[field] != expected:
            if field == 'platform':
                pairs = itertools.zip_longest(manifest[field].splitlines(), platform.splitlines(), fillvalue='<missing>')
                differences = [f'manifest={a!r} peer={b!r}' for a, b in pairs if a != b]
                raise ValueError('platform mismatch: ' + '; '.join(differences[:2]))
            raise ValueError(field)
    digest = hashlib.sha256()
    with binary.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    if digest.hexdigest() != manifest['sha256']:
        raise ValueError('SHA256')
    if not os.access(binary, os.X_OK):
        raise ValueError('executable bit')
    subprocess.run([str(binary), 'build-info'], check=True, timeout=30,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
    print(str(error))
    raise SystemExit(1)
PY
)"; then
        return 0
    fi
    PEER_BINARY_FAILURE="verification failed: $failure"
    return 1
}

_cleanup_peer_binary() {
    local directory="${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}"
    case "$directory" in
        "$ADK_REL/bin/.peer-transfer."??????)
            [ "${directory%/*}" = "$ADK_REL/bin" ] || return 0
            [ ! -L "$directory" ] || return 0
            rm -f "$directory/agentdesk" "$directory/manifest.json" 2>/dev/null || true
            rmdir "$directory" 2>/dev/null || true
            ;;
    esac
}

_cleanup_peer_binary_on_peer() {
    local peer="$1" peer_root="$2" peer_binary_env="$3" command
    command="$(declare -f _cleanup_peer_binary)
ADK_REL=$(printf '%q' "$peer_root")
${peer_binary_env}
_cleanup_peer_binary"
    ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")" || true
}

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

_prepare_peer_binary() {
    local peer="$1" remote_cd="$2" peer_root="$3" sha="$4"
    local platform remote_platform signature local_dir remote_dir command started="$SECONDS" rc=0
    PEER_BINARY_ENV=""
    PEER_BINARY_FAILURE="artifact unavailable"
    [ -x "${DEPLOY_PEER_BINARY_SOURCE:-}" ] && [ "${DEPLOY_BUILT_SOURCE_SHA:-}" = "$sha" ] || return 1
    PEER_BINARY_FAILURE="platform/toolchain probe failed or changed since build"
    platform="$(_peer_binary_platform)" || return 1
    if [ -z "${DEPLOY_BINARY_PLATFORM:-}" ] || [ "$platform" != "$DEPLOY_BINARY_PLATFORM" ]; then
        PEER_BINARY_FAILURE="platform changed since build: $(_peer_binary_platform_difference "${DEPLOY_BINARY_PLATFORM:-}" "$platform" built local)"
        return 1
    fi
    command="${remote_cd} && $(declare -f _peer_binary_platform)
REPO=\"\$PWD\"
_peer_binary_platform"
    remote_platform="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")")" || return 1
    if [ "$platform" != "$remote_platform" ]; then
        PEER_BINARY_FAILURE="platform/toolchain mismatch: $(_peer_binary_platform_difference "$platform" "$remote_platform")"
        return 1
    fi
    echo "▸ [timing] phase=peer-compatibility peer=$peer seconds=$((SECONDS - started))"
    PEER_BINARY_FAILURE="local signature or manifest failed"
    signature="$(_peer_binary_signature "$DEPLOY_PEER_BINARY_SOURCE")" || return 1
    local_dir="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-peer-manifest.XXXXXX")" || return 1
    if ! python3 - "$DEPLOY_PEER_BINARY_SOURCE" "$local_dir/manifest.json" "$sha" "$platform" "$signature" "$DEPLOY_BUILD_PROFILE" "$SCRIPT_DIR" <<'PY'
import hashlib
import json
import subprocess
import sys
from pathlib import Path

binary, output, sha, platform, signature, profile, scripts = sys.argv[1:]
sys.path.insert(0, scripts)
from release_source import sidecar, verified
digest = hashlib.sha256()
with open(binary, 'rb') as stream:
    for chunk in iter(lambda: stream.read(1024 * 1024), b''):
        digest.update(chunk)
manifest = dict(format=1, source_sha=sha, sha256=digest.hexdigest(),
                size=Path(binary).stat().st_size, signature=signature,
                platform=platform, profile=profile)
witness = verified(sidecar(Path(binary)), Path(binary))
if witness is not None and witness["source_sha"] == sha and witness["sha256"] == manifest["sha256"]:
    manifest["running_source"] = witness
subprocess.run([binary, 'build-info'], check=True, timeout=30,
               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
Path(output).write_text(json.dumps(manifest) + '\n')
print(f"▸ [peer-binary] source={sha} sha256={manifest['sha256']} size={manifest['size']}")
PY
    then
        rm -f "$local_dir/manifest.json"
        rmdir "$local_dir" 2>/dev/null || true
        return 1
    fi
    PEER_BINARY_FAILURE="transfer failed"
    command="mkdir -p $(printf '%q' "$peer_root/bin") && mktemp -d $(printf '%q' "$peer_root/bin/.peer-transfer.XXXXXX")"
    if remote_dir="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")")" \
        && [[ "$remote_dir" == "$peer_root/bin/.peer-transfer."?????? ]]; then
        started="$SECONDS"
        scp -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$DEPLOY_PEER_BINARY_SOURCE" "$peer:$remote_dir/agentdesk" \
            && scp -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$local_dir/manifest.json" "$peer:$remote_dir/manifest.json" || rc=$?
        echo "▸ [timing] phase=peer-transfer peer=$peer seconds=$((SECONDS - started)) rc=$rc"
        if [ "$rc" = 0 ]; then
            PEER_BINARY_ENV="AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "$remote_dir")"
        else
            _cleanup_peer_binary_on_peer "$peer" "$peer_root" "AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "$remote_dir")"
        fi
    else
        rc=1
    fi
    rm -f "$local_dir/manifest.json"
    rmdir "$local_dir" 2>/dev/null || true
    [ "$rc" = 0 ]
}

_deploy_to_one_peer() {
    local peer="$1"
    shift
    local quoted_args=""
    local env_prelude
    local remote_cd_command
    local remote_presync_command
    local expected_repo_head
    local peer_adk_rel
    local peer_health_port
    local peer_log_path
    local peer_manifest_path
    local remote_deploy_command
    local peer_started="$SECONDS" verdict_rc=0
    env_prelude="$(_deploy_peer_env_prelude) AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR="
    expected_repo_head="$(git -C "$REPO" rev-parse HEAD)"
    if [ "$#" -gt 0 ]; then
        quoted_args=$(printf ' %q' "$@")
    fi
    if [ -n "${AGENTDESK_PEER_REPO_DIR:-}" ]; then
        remote_cd_command="cd $(printf '%q' "$AGENTDESK_PEER_REPO_DIR")"
    else
        remote_cd_command='remote_root="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"; cd "${AGENTDESK_REPO_DIR:-$remote_root/workspaces/agentdesk}"'
    fi
    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        # The transfer must match the pinned source, so a local HEAD elsewhere is refused.
        if [ "$expected_repo_head" != "$DEPLOY_TARGET_SHA" ]; then
            echo "✗ [peer:$peer] leader HEAD ($expected_repo_head) is not AGENTDESK_DEPLOY_TARGET_SHA ($DEPLOY_TARGET_SHA); refusing peer deploy"
            return 1
        fi
        # Fast-forward only up to the target; a peer main already past it is refused, never rewound.
        remote_presync_command="set -e
${remote_cd_command}
target_sha=$(printf '%q' "$DEPLOY_TARGET_SHA")
git fetch --quiet origin main
git checkout --quiet main
if ! git merge-base --is-ancestor \"\$target_sha\" origin/main; then
    echo \"✗ deploy target \$target_sha is not an ancestor of origin/main on this peer\" >&2
    exit 1
fi
if ! git merge-base --is-ancestor HEAD \"\$target_sha\"; then
    echo \"✗ peer main (\$(git rev-parse HEAD)) is already ahead of or diverged from deploy target \$target_sha; refusing to rewind\" >&2
    exit 1
fi
git merge --quiet --ff-only \"\$target_sha\""
    else
        remote_presync_command="set -e
${remote_cd_command}
git fetch --quiet origin main
git checkout --quiet main
git merge --quiet --ff-only origin/main"
    fi
    if [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ]; then
        # The pinned checkout must honor the binary-only policy.
        remote_presync_command="$remote_presync_command"'
if ! grep -Fq "echo \"✗ DEPLOY_FAILED_PEER: \$PEER_BINARY_FAILURE\"" scripts/deploy-release.sh 2>/dev/null; then
    echo "✗ DEPLOY_FAILED_PEER: target checkout does not support binary-only peer deploys." >&2
    exit 1
fi'
    fi
    echo "▸ [peer:$peer] Pre-syncing repo (fast-forward only)..."
    if ! ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$remote_presync_command")"; then
        echo "✗ [peer:$peer] Pre-sync failed (diverged, fetch error, or unreachable within ${DEPLOY_SSH_CONNECT_TIMEOUT}s). Resolve on the peer and retry."
        return 1
    fi

    # Query the pre-synced peer checkout so its own root and resolver choose the file.
    if ! peer_info="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" \
        'bash -lc '"$(printf '%q' "$(declare -f _extract_yaml_server_port_shell)
${remote_cd_command}
adk_rel=\"\${AGENTDESK_ROOT_DIR:-\$HOME/.adk/release}\"
config_path=\$(bash scripts/resolve-config-path.sh \"\$adk_rel\") || exit 1
port=\$(_extract_yaml_server_port_shell \"\$config_path\")
if [ -z \"\$port\" ]; then
    echo \"✗ [peer:$peer] could not extract server.port: no config found or port unreadable\" >&2
    exit 1
fi
echo \"\$adk_rel\"
echo \"\$port\"")"'')"; then
        echo "✗ [peer:$peer] could not resolve remote AGENTDESK_ROOT_DIR and server port"
        return 1
    fi
    peer_adk_rel="$(printf '%s' "$peer_info" | head -1 | tr -d '\r')"
    peer_health_port="$(printf '%s' "$peer_info" | tail -1 | tr -d '\r')"
    if [ -z "$peer_adk_rel" ]; then
        echo "✗ [peer:$peer] remote AGENTDESK_ROOT_DIR resolved empty"
        return 1
    fi
    if [ -z "$peer_health_port" ] || ! echo "$peer_health_port" | grep -qE '^[0-9]+$'; then
        echo "✗ [peer:$peer] remote server port resolved empty or invalid"
        return 1
    fi
    peer_log_path="$peer_adk_rel/logs/deploy-release.cluster-${expected_repo_head}.$$.log"
    peer_manifest_path="$peer_adk_rel/runtime/release-source.json"

    # Supply missing operator scripts for leader failover and preserve the peer's
    # existing files. Its checkout cannot supply operator-private routines.
    if [ -d "$ADK_REL/routines" ]; then
        echo "▸ [peer:$peer] Syncing operator routine scripts..."
        if ! rsync -a --ignore-existing -e "ssh -o ConnectTimeout=$DEPLOY_SSH_CONNECT_TIMEOUT" \
            "$ADK_REL/routines/" "$peer:$peer_adk_rel/routines/"; then
            echo "✗ [peer:$peer] routine script sync failed"
            return 1
        fi
    fi

    if _prepare_peer_binary "$peer" "$remote_cd_command" "$peer_adk_rel" "$expected_repo_head"; then
        env_prelude="$env_prelude $PEER_BINARY_ENV"
    else
        if [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ]; then
            echo "✗ [peer:$peer] DEPLOY_FAILED_PEER: $PEER_BINARY_FAILURE" >&2
            return 1
        fi
        echo "▸ [peer-binary] fallback: $PEER_BINARY_FAILURE; building on peer $peer"
    fi
    # Run the pre-synced peer checkout under its own release root.
    remote_deploy_command="${remote_cd_command} && AGENTDESK_REPO_DIR=\"\$PWD\" ${env_prelude} AGENTDESK_DEPLOY_LOG=$(printf '%q' "$peer_log_path") bash scripts/deploy-release.sh${quoted_args}"

    PEER_LEG_LAUNCHED=1
    echo "▸ [peer:$peer] Running deploy-release.sh..."
    if ! ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$remote_deploy_command")"; then
        echo "✗ [peer:$peer] deploy-release.sh failed"
        if [ -n "$PEER_BINARY_ENV" ]; then
            _cleanup_peer_binary_on_peer "$peer" "$peer_adk_rel" "$PEER_BINARY_ENV"
        fi
        return 1
    fi

    echo "▸ [peer:$peer] deploy launched; waiting for observed verdict..."
    _wait_for_peer_deploy_verdict \
        "$peer" "$peer_log_path" "$peer_manifest_path" "$peer_health_port" "$expected_repo_head" || verdict_rc=$?
    echo "▸ [timing] phase=peer-total peer=$peer seconds=$((SECONDS - peer_started)) rc=$verdict_rc"
    return "$verdict_rc"
}

_deploy_to_all_peers() {
    [ "$DEPLOY_PEER_INVOCATION" != "1" ] || {
        # Avoid recursive cluster deploy when this run is itself an SSH-driven peer leg.
        return 0
    }

    local peers
    peers=$(_resolve_deploy_peers)
    if [ -z "$peers" ]; then
        echo "▸ --all-nodes set but no peers resolved; skipping cluster deploy."
        echo "  configure peers via:"
        echo "    - $DEPLOY_PEERS_FILE  (one SSH alias per line, '#' comments allowed)"
        echo "    - AGENTDESK_DEPLOY_PEERS=mac-book,other-node  (comma-separated env)"
        echo "    - --peer <ssh-alias>  (repeatable flag)"
        return 0
    fi

    echo "═══ Cluster Deploy → Peers ═══"
    local failures=0
    while IFS= read -r peer; do
        [ -n "$peer" ] || continue
        if ! _deploy_to_one_peer "$peer" "$@"; then
            failures=$((failures + 1))
        fi
    done <<<"$peers"

    if [ "$failures" -gt 0 ]; then
        echo "✗ Cluster deploy: $failures peer(s) failed"
        return 1
    fi
    echo "═══ Cluster Deploy Complete (all peer verdicts verified) ═══"
}

_schema_order_peers() {
    # Peers the target pin and schema order apply to; empty for a peer leg or under the override.
    [ "$DEPLOY_PEER_INVOCATION" != "1" ] || return 0
    [ "${AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS:-0}" != "1" ] || return 0
    _resolve_deploy_peers
}

_schema_order_refusal() {
    # Refuses a schema-advancing deploy whose topology cannot deploy the peer first.
    local peers="$1" peer_count peer_list
    peer_count="$(printf '%s\n' "$peers" | grep -c .)"
    peer_list="$(printf '%s\n' "$peers" | tr '\n' ' ')"
    if [ "$DEPLOY_ALL_NODES" != "1" ]; then
        echo "✗ [schema-order] this deploy advances the shared Postgres schema, but peer(s) ${peer_list}would keep a binary that cannot boot on it; rerun with --all-nodes"
    elif [ "$peer_count" -gt 1 ]; then
        echo "✗ [schema-order] a schema-advancing cluster deploy supports one peer; got $peer_count (${peer_list% })"
    else
        return 0
    fi
    echo "  Set AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=1 only when the peers may stay unable to boot until redeployed."
    return 1
}

_cluster_target_refusal() {
    # An external artifact has no source the cluster peers could be pinned to.
    [ "$DEPLOY_ALL_NODES" = "1" ] && [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    echo "✗ [schema-order] AGENTDESK_DEPLOY_BINARY cannot be tied to the source the peers receive; deploy a build of this source"
    echo "  Set AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=1 only when the peers may stay on another source."
    return 1
}

_schema_order_guard_before_build() {
    # Cheap fail-closed check before the build; the doctor recheck runs before migrating.
    local peers
    peers="$(_schema_order_peers)"
    [ -n "$peers" ] || return 0
    _cluster_target_refusal || return 1
    _migration_floor_may_advance || return 0
    _schema_order_refusal "$peers"
}

_doctor_migration_snapshot() {
    # One comparable line of the shared schema as this binary sees it; rc 1 = unknown.
    local binary="$1" json_tmp
    json_tmp=$(mktemp "${TMPDIR:-/tmp}/agentdesk-schema-snapshot.XXXXXX") || return 1
    "$binary" doctor --json >"$json_tmp" 2>/dev/null || true
    python3 - "$json_tmp" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
check = next((c for c in data.get("checks", []) if c.get("id") == "postgres_connection"), None)
evidence = (check or {}).get("evidence")
if not isinstance(evidence, dict):
    sys.exit(1)
pending = evidence.get("pending_versions")
applied = evidence.get("applied_count")
if not isinstance(pending, list) or not isinstance(applied, int):
    sys.exit(1)

def versions(key):
    return json.dumps(sorted(evidence.get(key) or []), separators=(",", ":"))

print(
    f"applied_count={applied} pending={versions('pending_versions')}"
    f" missing={versions('missing_from_resolved')}"
    f" unsuccessful={versions('unsuccessful_versions')}"
)
PY
    local rc=$?
    rm -f "$json_tmp"
    return "$rc"
}

_classify_schema_peer_failure() {
    # unchanged needs a finished (or never launched) peer leg and an unmoved schema.
    local launched="$1" marker="$2" before="$3" after="$4"
    if [ -z "$before" ] || [ -z "$after" ]; then
        echo unresolved
    elif [ "$before" != "$after" ]; then
        echo advanced
    elif [ "$launched" = "1" ] && [ "$marker" != "failure" ] && [ "$marker" != "success" ]; then
        echo unresolved
    else
        echo unchanged
    fi
}

_pin_cluster_target_to_built_source() {
    # Pin the peer transfer to the staged source before either migration or activation.
    local head_sha
    [ "$DEPLOY_ALL_NODES" = "1" ] && [ -n "$(_schema_order_peers)" ] || return 0
    _cluster_target_refusal || return 1
    head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    if [ -z "$DEPLOY_BUILT_SOURCE_SHA" ] || [ "$head_sha" != "$DEPLOY_BUILT_SOURCE_SHA" ]; then
        echo "✗ [schema-order] workspace HEAD (${head_sha:-unknown}) is not the source this node built (${DEPLOY_BUILT_SOURCE_SHA:-unknown}); refusing to send the peer another schema"
        return 1
    fi
    if [ -n "$(git -C "$REPO" status --porcelain -- migrations/postgres 2>/dev/null)" ]; then
        echo "✗ [schema-order] uncommitted changes under migrations/postgres cannot reach the peer; commit them first"
        return 1
    fi
    if [ -n "${DEPLOY_TARGET_SHA:-}" ] && [ "$DEPLOY_TARGET_SHA" != "$DEPLOY_BUILT_SOURCE_SHA" ]; then
        echo "✗ [schema-order] pinned target ${DEPLOY_TARGET_SHA} is not the built source ${DEPLOY_BUILT_SOURCE_SHA}"
        return 1
    fi
    DEPLOY_TARGET_SHA="$DEPLOY_BUILT_SOURCE_SHA"
    AGENTDESK_DEPLOY_TARGET_SHA="$DEPLOY_BUILT_SOURCE_SHA"
    export AGENTDESK_DEPLOY_TARGET_SHA
    echo "▸ [schema-order] peers pinned to the built source ${DEPLOY_BUILT_SOURCE_SHA}"
}

_run_schema_peers_first() {
    # Deploys the peer before this node migrates when the shared schema advances.
    local peers before after verdict
    peers="$(_schema_order_peers)"
    [ -n "$peers" ] || return 0
    before="$(_doctor_migration_snapshot "$STAGED_BINARY")" || before=""
    if ! _migration_floor_may_advance && [[ "$before" == *" pending=[] "* ]]; then
        return 0
    fi
    _schema_order_refusal "$peers" || return 1
    echo "▸ [schema-order] the shared Postgres schema advances — deploying the peer before this node migrates or restarts"
    PEER_LEG_LAUNCHED=0
    PEER_VERDICT_MARKER="unknown"
    SCHEMA_PEERS_FIRST_STATE=running
    # Arm before leaving running: a signal in between then recovers or keeps the binary.
    if _deploy_to_all_peers "$@"; then
        MIGRATION_FLOOR_ARMED=1
        SCHEMA_PEERS_FIRST_STATE=completed
        return 0
    fi
    after="$(_doctor_migration_snapshot "$STAGED_BINARY")" || after=""
    verdict="$(_classify_schema_peer_failure "$PEER_LEG_LAUNCHED" "$PEER_VERDICT_MARKER" "$before" "$after")"
    case "$verdict" in
        unchanged)
            SCHEMA_PEERS_FIRST_STATE=failed
            echo "✗ [schema-order] the peer leg failed and the shared schema is unchanged ($after); this node was not migrated or restarted"
            return 1
            ;;
        advanced)
            MIGRATION_FLOOR_ARMED=1
            SCHEMA_PEERS_FIRST_STATE=failed
            SCHEMA_PEERS_FIRST_FAILED=1
            echo "⚠ [schema-order] the peer leg failed after the shared schema moved (before: $before; after: $after); finishing this node on the new binary"
            return 0
            ;;
        *)
            SCHEMA_PEERS_FIRST_STATE=unresolved
            echo "✗ [schema-order] the peer leg failed and the shared schema state is unknown (before: ${before:-unknown}; after: ${after:-unknown}; peer marker: $PEER_VERDICT_MARKER)"
            echo "  The staged binary is kept, not installed; check the peer log and doctor, then redeploy."
            return 1
            ;;
    esac
}

_finish_cluster_stage() {
    # Peers deploy here unless they already ran before the migration; a failed
    # peer-first leg still fails the run after this node finished.
    if [ "$DEPLOY_ALL_NODES" = "1" ] && [ -z "$SCHEMA_PEERS_FIRST_STATE" ]; then
        _deploy_to_all_peers "$@" || return 1
    fi
    if [ "$SCHEMA_PEERS_FIRST_FAILED" = "1" ]; then
        echo "✗ [schema-order] this node finished on the new binary, but the peer leg failed after the shared schema advanced"
        return 1
    fi
}

_prepare_release_migrations() {
    # The peer target is fixed first; the schema then decides only the order.
    _pin_cluster_target_to_built_source || return 1
    _run_schema_peers_first "$@"
}

_acquire_release_deploy_lock() {
    if [ "${AGENTDESK_DEPLOY_LOCK_HELD:-0}" = "1" ]; then
        echo "▸ [gate] Release deploy lock acquired"
        return 0
    fi

    mkdir -p "$(dirname "$DEPLOY_LOCK_FILE")"
    echo "▸ [gate] Waiting for release deploy lock: $DEPLOY_LOCK_FILE"

    if command -v lockf >/dev/null 2>&1; then
        exec env AGENTDESK_DEPLOY_LOCK_HELD=1 \
            lockf -k -t "$DEPLOY_LOCK_TIMEOUT_SECS" "$DEPLOY_LOCK_FILE" "$0" "$@"
    fi

    if command -v flock >/dev/null 2>&1; then
        exec env AGENTDESK_DEPLOY_LOCK_HELD=1 \
            flock -w "$DEPLOY_LOCK_TIMEOUT_SECS" "$DEPLOY_LOCK_FILE" "$0" "$@"
    fi

    local lock_dir="${DEPLOY_LOCK_FILE}.d"
    local waited=0
    while ! mkdir "$lock_dir" 2>/dev/null; do
        if [ "$waited" -ge "$DEPLOY_LOCK_TIMEOUT_SECS" ]; then
            echo "✗ [gate] Timed out waiting for release deploy lock after ${DEPLOY_LOCK_TIMEOUT_SECS}s"
            if [ -f "$lock_dir/pid" ]; then
                echo "  holder pid: $(cat "$lock_dir/pid" 2>/dev/null || echo "?")"
            fi
            exit 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
    DEPLOY_MKDIR_LOCK_DIR="$lock_dir"
    printf '%s\n' "$$" > "$lock_dir/pid" 2>/dev/null || true
    echo "▸ [gate] Release deploy lock acquired"
}

_spawn_detached_helper() {
    local tasks_dir="$ADK_REL/runtime/self_hosted_deploy"
    mkdir -p "$tasks_dir"

    local stamp
    stamp=$(date '+%Y%m%d-%H%M%S')
    local helper_session="ADK-deploy-${REPORT_CHANNEL_ID}-${stamp}"
    local log_path="$tasks_dir/deploy-release-${REPORT_PROVIDER}-${REPORT_CHANNEL_ID}-${stamp}.log"
    local helper_script="$tasks_dir/deploy-release-${REPORT_PROVIDER}-${REPORT_CHANNEL_ID}-${stamp}.sh"
    local quoted_args=""
    if [ "$#" -gt 0 ]; then
        quoted_args=$(printf ' %q' "$@")
    fi

    cat > "$helper_script" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec >>$(printf '%q' "$log_path") 2>&1
sleep $(printf '%q' "$DEPLOY_DELAY_SECS")
export AGENTDESK_REPORT_CHANNEL_ID=$(printf '%q' "$REPORT_CHANNEL_ID")
export AGENTDESK_REPORT_PROVIDER=$(printf '%q' "$REPORT_PROVIDER")
export AGENTDESK_REPO_DIR=$(printf '%q' "$REPO")
export AGENTDESK_ROOT_DIR=$(printf '%q' "$ADK_REL")
export AGENTDESK_DEPLOY_DETACHED_CHILD=1
export AGENTDESK_DEPLOY_LOG_PATH=$(printf '%q' "$log_path")
export AGENTDESK_DEPLOY_TEST_MODE=$(printf '%q' "$DEPLOY_TEST_MODE")
export AGENTDESK_SKIP_TURN_DRAIN=$(printf '%q' "${AGENTDESK_SKIP_TURN_DRAIN:-1}")
export AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED=$(printf '%q' "${AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED:-0}")
export AGENTDESK_POST_DEPLOY_SMOKE_SCOPE=$(printf '%q' "$POST_DEPLOY_SMOKE_SCOPE")
export AGENTDESK_CODESIGN_IDENTITY=$(printf '%q' "${AGENTDESK_CODESIGN_IDENTITY:-}")
export AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=$(printf '%q' "${AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN:-}")
export AGENTDESK_CODESIGN_KEYCHAIN_OP_REF=$(printf '%q' "${AGENTDESK_CODESIGN_KEYCHAIN_OP_REF:-}")
export AGENTDESK_CODESIGN_KEYCHAIN_NAME=$(printf '%q' "${AGENTDESK_CODESIGN_KEYCHAIN_NAME:-}")
export AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}")
export AGENTDESK_DEPLOY_BINARY=$(printf '%q' "${AGENTDESK_DEPLOY_BINARY:-}")
export AGENTDESK_DEPLOY_FAST=$(printf '%q' "${AGENTDESK_DEPLOY_FAST:-0}")
export AGENTDESK_DEPLOY_SKIP_FRESHNESS=$(printf '%q' "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}")
export AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=$(printf '%q' "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}")
export AGENTDESK_DEPLOY_TARGET_SHA=$(printf '%q' "${AGENTDESK_DEPLOY_TARGET_SHA:-}")
export AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS:-0}")
export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}")
export AGENTDESK_DEPLOY_BUILD_ANYWHERE=$(printf '%q' "${AGENTDESK_DEPLOY_BUILD_ANYWHERE:-0}")
export AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=$(printf '%q' "${AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT:-0}")
$(if [ "${AGENTDESK_DEPLOY_ALLOW_DEGRADED+x}" = x ]; then printf 'export AGENTDESK_DEPLOY_ALLOW_DEGRADED=%q' "$AGENTDESK_DEPLOY_ALLOW_DEGRADED"; fi)
export AGENTDESK_DEPLOY_MAX_LOADAVG=$(printf '%q' "${AGENTDESK_DEPLOY_MAX_LOADAVG:-}")
export AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL=$(printf '%q' "${AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL:-}")
export AGENTDESK_DEPLOY_HIGH_CPU_PCT=$(printf '%q' "${AGENTDESK_DEPLOY_HIGH_CPU_PCT:-}")
export AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO=$(printf '%q' "${AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO:-}")
export AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED=$(printf '%q' "${AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED:-}")
export AGENTDESK_DEPLOY_ALLOW_NON_MAIN=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_NON_MAIN:-0}")
export AGENTDESK_DEPLOY_ALLOW_DIRTY=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_DIRTY:-0}")
export AGENTDESK_DEPLOY_LOCK_FILE=$(printf '%q' "$DEPLOY_LOCK_FILE")
export AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS=$(printf '%q' "$DEPLOY_LOCK_TIMEOUT_SECS")
export AGENTDESK_DEPLOY_PEER_VERDICT_TIMEOUT_SECS=$(printf '%q' "$DEPLOY_PEER_VERDICT_TIMEOUT_SECS")
export AGENTDESK_DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS=$(printf '%q' "$DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS")
export AGENTDESK_DEPLOY_ALL_NODES=$(printf '%q' "${DEPLOY_ALL_NODES:-0}")
export AGENTDESK_DEPLOY_PEERS=$(printf '%q' "${AGENTDESK_DEPLOY_PEERS:-}")
export AGENTDESK_DEPLOY_PEERS_FILE=$(printf '%q' "${AGENTDESK_DEPLOY_PEERS_FILE:-}")
export AGENTDESK_DEPLOY_PEER_INVOCATION=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_INVOCATION:-0}")
export AGENTDESK_BUNDLE_ID=$(printf '%q' "$BUNDLE_ID")
export AGENTDESK_DCSERVER_LABEL=$(printf '%q' "$PLIST_REL")
export AGENTDESK_PLIST_REL=$(printf '%q' "${AGENTDESK_PLIST_REL:-}")
export OBSIDIAN_VAULT_ROOT=$(printf '%q' "${OBSIDIAN_VAULT_ROOT:-}")
export AGENTDESK_OBSIDIAN_AGENTS_SRC=$(printf '%q' "${AGENTDESK_OBSIDIAN_AGENTS_SRC:-}")
unset AGENTDESK_DEPLOY_LOCK_HELD
cd $(printf '%q' "$REPO")
exec $(printf '%q' "$SCRIPT_DIR/deploy-release.sh")${quoted_args}
EOF
    chmod +x "$helper_script"
    tmux new-session -d -s "$helper_session" "$helper_script"

    echo "▸ Self-hosted release deploy detected — using detached helper"
    echo "  helper tmux: $helper_session"
    echo "  helper log: $log_path"
    echo ""
    echo "  ⚠ DO NOT end the turn yet."
    echo "    The deploy runs detached so this operator turn is not killed mid-restart,"
    echo "    but the success/failure outcome must be verified BEFORE you reply."
    echo ""
    echo "    Poll the helper log in this turn until one terminal line appears:"
    echo "      success: ═══ Deploy Complete ═══"
    echo "      failure: ═══ DEPLOY FAILED (exit=N) ═══"
    echo "    With --all-nodes these are printed only AFTER every peer leg has finished,"
    echo "    so the wait below covers the cluster verdict too (#5189)."
    echo ""
    echo "    One-shot wait command (polling loop — self-terminates after match):"
    # `^`-anchored: `grep -qm1` stops at the first match, so a line quoting a marker (the
    # per-peer ✓ lines do) would end the wait early; terminal markers start at column 0.
    echo "      LOG=$log_path; until [ -f \"\$LOG\" ] && grep -qm1 -E '^═══ Deploy Complete ═══|^═══ DEPLOY FAILED' \"\$LOG\"; do sleep 3; done; grep -E '^═══ Deploy Complete ═══|^═══ DEPLOY FAILED' \"\$LOG\" | tail -1"
    echo ""
    echo "    ⚠ DO NOT use 'tail -F | grep -m1' — grep -m1 exits on match but tail -F stays alive"
    echo "      on inotify wait, leaving the bash task hung past helper completion."
    echo ""
    echo "    On failure: read the log tail, diagnose the root cause (e.g. freshness gate,"
    echo "    codesign, health timeout), fix it in this same turn, and re-run deploy-release.sh."
}

if [ -z "${AGENTDESK_DEPLOY_ALL_NODES:-}" ] && [ "$DEPLOY_PEER_INVOCATION" != 1 ] \
    && [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
    configured_peers="$(_read_deploy_peers_file)"
    [ -z "$configured_peers" ] || DEPLOY_ALL_NODES=1
    unset configured_peers
fi

if _self_hosted_release_session; then
    _spawn_detached_helper "$@"
    exit 0
fi

_acquire_release_deploy_lock "$@"
DEPLOY_RUN_STARTED="$SECONDS"

# #743: Zero-inflight gate for create-pr dispatches on the release runtime.
# A restart during an in-flight create-pr dispatch leaves its completion
# unstamped after the new code rolls out. If the release API is unreachable
# the gate skips itself (recovery deploys must not be false-blocked).
REL_PORT="$(_resolve_release_server_port)"
# A peer leg can land while its runtime is still booting; a booting API is not
# an unreachable one, so wait for boot instead of skipping the gate.
if [ "$DEPLOY_PEER_INVOCATION" = "1" ]; then
    _peer_boot_rc=0
    wait_for_release_runtime_boot "release" "$REL_PORT" "$PLIST_REL" \
        "$DEPLOY_PEER_BOOT_WAIT_SECS" || _peer_boot_rc=$?
    [ "$_peer_boot_rc" != "1" ] || exit 1
fi
if ! curl -sf --max-time 3 "http://127.0.0.1:${REL_PORT}/api/health" > /dev/null 2>&1; then
    echo "▸ [gate] Release API not reachable on :${REL_PORT} — skipping zero-inflight check"
else
    gate_pending=$(curl -s --max-time 3 "http://127.0.0.1:${REL_PORT}/api/dispatches?status=pending" \
        | jq '[.dispatches[] | select(.dispatch_type=="create-pr")] | length' 2>/dev/null || echo 0)
    gate_dispatched=$(curl -s --max-time 3 "http://127.0.0.1:${REL_PORT}/api/dispatches?status=dispatched" \
        | jq '[.dispatches[] | select(.dispatch_type=="create-pr")] | length' 2>/dev/null || echo 0)
    if [ "${gate_pending:-0}" -gt 0 ] || [ "${gate_dispatched:-0}" -gt 0 ]; then
        echo "✗ [gate] ${gate_pending} pending + ${gate_dispatched} dispatched create-pr dispatches inflight on release."
        echo "  Wait for completion or cancel via API, then retry deploy."
        exit 1
    fi
    echo "▸ [gate] Zero create-pr dispatches inflight on release — proceeding."
fi

if DASHBOARD_SOURCE=$(_resolve_dashboard_source); then
    echo "▸ Dashboard source: $DASHBOARD_SOURCE"
else
    echo "▸ Dashboard source missing — will build before staging"
    echo "  looked for: $REPO/dashboard/dist/index.html"
fi
if [ ! -d "$REPO/skills" ]; then
    echo "✗ Managed skills not found in workspace — aborting deploy"
    echo "  expected: $REPO/skills"
    exit 1
fi
if [ ! -d "$REPO/policies" ]; then
    echo "✗ Policies not found in workspace — aborting deploy"
    echo "  expected: $REPO/policies"
    exit 1
fi

_check_repo_source_identity

if [ "$DEPLOY_TEST_MODE" = "1" ]; then
    echo "▸ TEST MODE: skipping release bootout/copy/bootstrap"
    echo "✓ Detached helper dry run complete"
    exit 0
fi

_schema_order_guard_before_build || exit 1

# Ensure release dir exists
mkdir -p "$ADK_REL"/{bin,config,data,logs}

# Build the release binary from HEAD by default; an external AGENTDESK_DEPLOY_BINARY is
# deployed only while it reports both its O writer and OperatorResume off.
_check_repo_remote_freshness
if _external_artifact_would_skip_o_writer; then
    exit 1
elif [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
    SOURCE_BINARY="$AGENTDESK_DEPLOY_BINARY"
fi
# Cluster peers are pinned to this commit, so record it before building; an
# external artifact has no source to record.
if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ -n "$(_schema_order_peers)" ]; then
    DEPLOY_BUILT_SOURCE_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
fi
echo "▸ [timing] phase=release-preflight seconds=$((SECONDS - DEPLOY_RUN_STARTED))"
BINARY_PHASE_STARTED="$SECONDS"
DEPLOY_BINARY_PLATFORM="$(_peer_binary_platform)" || DEPLOY_BINARY_PLATFORM=""
_select_peer_binary || exit 1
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
# Define the pre-stage guards before checking artifacts and before rollback can be armed.
_binary_would_revert_o_child_store() {
    # A floor of any kind requires the actual target's complete child-output capability.
    local rel_root="${ADK_REL:-${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}}"
    local floor="$rel_root/o_store/thread_children.floor"
    [ -e "$floor" ] || [ -L "$floor" ] || return 1
    [ "$(_binary_build_flag "$1" o_store_thread_children)" = "true" ] || return 0
    return 1
}

_rollback_would_revert_o_child_store() {
    _binary_would_revert_o_child_store "${REL_BINARY_BACKUP:-}"
}

# The binary itself reports its O ledger reader; refuse before anything is staged.
if _binary_would_revert_o_ledger "$SOURCE_BINARY"; then
    echo "✗ O ledger floor refuses this build's incompatible reader" >&2
    exit 1
fi

if _binary_would_revert_o_child_store "$SOURCE_BINARY"; then
    echo "✗ O child store floor refuses this build's incomplete child-output capability" >&2
    exit 1
fi

# Rebuild dashboard unless a newer deployed build is known.
echo "▸ [timing] phase=release-binary seconds=$((SECONDS - BINARY_PHASE_STARTED)) transferred=$PEER_BINARY_ACCEPTED"
DASHBOARD_PHASE_STARTED="$SECONDS"
. "$SCRIPT_DIR/lib/dashboard_build_commit.sh"
KEEP_DEPLOYED_DASHBOARD=0
if _dashboard_build_commit keep "$REPO" "$ADK_REL/dashboard/dist"; then
    KEEP_DEPLOYED_DASHBOARD=1
    STAGING_PHASE_STARTED="$SECONDS"
else
    _preflight_resource_contention || exit 1
    _ensure_dashboard_dependencies
    echo "▸ Building dashboard..."
    DASHBOARD_BUILD_COMMIT="$(_dashboard_build_commit capture "$REPO")" || DASHBOARD_BUILD_COMMIT=""
    (cd "$REPO/dashboard" && npm run build --silent)
    _dashboard_build_commit write "$DASHBOARD_BUILD_COMMIT" "$REPO/dashboard/dist" 2>/dev/null || echo "⚠ dashboard build commit not recorded"
    echo "▸ [timing] phase=dashboard-build seconds=$((SECONDS - DASHBOARD_PHASE_STARTED))"
    STAGING_PHASE_STARTED="$SECONDS"

    # Re-resolve after fresh build (source path may have changed).
    if ! DASHBOARD_SOURCE=$(_resolve_dashboard_source); then
        echo "✗ Dashboard build succeeded but dist not found — aborting"
        exit 1
    fi

    # Stage dashboard before stopping release so missing dist never causes downtime.
    echo "▸ Staging dashboard..."
    mkdir -p "$ADK_REL/dashboard"
    DIST_STAGED="$ADK_REL/dashboard/dist.new"
    rm -rf "$DIST_STAGED"
    cp -r "$DASHBOARD_SOURCE" "$DIST_STAGED"
fi

# Stage agent prompt files atomically (source-of-truth: Obsidian vault, private).
# See docs/source-of-truth.md.
OBSIDIAN_DEFAULT_VAULT_ROOT="$HOME/ObsidianVault"
if [ -d "$ADK_REL/ObsidianVault" ]; then
    OBSIDIAN_DEFAULT_VAULT_ROOT="$ADK_REL/ObsidianVault"
fi
OBSIDIAN_AGENTS_SRC="${AGENTDESK_OBSIDIAN_AGENTS_SRC:-${OBSIDIAN_VAULT_ROOT:-$OBSIDIAN_DEFAULT_VAULT_ROOT}/RemoteVault/adk-config/agents}"
if [ -d "$OBSIDIAN_AGENTS_SRC" ]; then
    echo "▸ Staging agent prompts from Obsidian vault..."
    PROMPTS_STAGED="$ADK_REL/config/agents.new"
    rm -rf "$PROMPTS_STAGED"
    mkdir -p "$PROMPTS_STAGED"
    rsync -a "$OBSIDIAN_AGENTS_SRC/" "$PROMPTS_STAGED/"
    prompt_check_rc=0
    python3 "$REPO/scripts/check_prompt_api_routes.py" --repo "$REPO" --prompts "$PROMPTS_STAGED" || prompt_check_rc=$?
    if [ "$prompt_check_rc" -ne 0 ]; then
        if [ "$DEPLOY_STRICT_PROMPTS" = "1" ]; then
            case "$prompt_check_rc" in
                1) echo "✗ Prompt API route check failed: unknown paths (exit=1); --strict-prompts stops release deploy." ;;
                *) echo "✗ Prompt API route inspection unavailable (exit=$prompt_check_rc); --strict-prompts stops release deploy." ;;
            esac
            exit "$prompt_check_rc"
        fi
        echo "⚠ Prompt API route inspection warning; core release deploy will continue."
    fi
else
    if [ -n "${AGENTDESK_OBSIDIAN_AGENTS_SRC:-}" ]; then
        echo "⚠ Optional connector obsidian_agent_prompts invalid: $OBSIDIAN_AGENTS_SRC"
        echo "  state=missing_path reason=missing_path; core release deploy will continue."
    else
        echo "ℹ Optional connector obsidian_agent_prompts skipped: $OBSIDIAN_AGENTS_SRC"
        echo "  state=missing_config reason=missing_config; core release deploy will continue."
    fi
    echo "  Existing $ADK_REL/config/agents/ will be retained."
fi

# Stage managed skills before stopping release so skill sync never sees partial content.
echo "▸ Staging managed skills..."
SKILLS_STAGED="$ADK_REL/skills.new"
rm -rf "$SKILLS_STAGED"
mkdir -p "$SKILLS_STAGED"
rsync -a --delete "$REPO/skills/" "$SKILLS_STAGED/"

# Stage policies before stopping release so the runtime never sees a partial
# modular policy tree.
echo "▸ Staging policies..."
POLICIES_STAGED="$ADK_REL/policies.new"
rm -rf "$POLICIES_STAGED"
mkdir -p "$POLICIES_STAGED"
rsync -a --delete "$REPO/policies/" "$POLICIES_STAGED/"

# Stage routine scripts before stopping release when the checkout supplies tracked files.
. "$SCRIPT_DIR/lib/deploy_routines.sh"
ROUTINES_STAGED="$(_stage_release_routines "$REPO" "$ADK_REL")"

# Stage launchd-migrated shell entrypoints before stopping release so routines
# can invoke the same release-owned path on whichever node holds leadership.
if [ -d "$REPO/scripts/launchd-migrated" ]; then
    echo "▸ Staging launchd-migrated entrypoints..."
    LAUNCHD_MIGRATED_STAGED="$ADK_REL/scripts/launchd-migrated.new"
    rm -rf "$LAUNCHD_MIGRATED_STAGED"
    mkdir -p "$LAUNCHD_MIGRATED_STAGED"
    rsync -a --delete "$REPO/scripts/launchd-migrated/" "$LAUNCHD_MIGRATED_STAGED/"
else
    echo "⚠ Launchd-migrated entrypoint source missing: $REPO/scripts/launchd-migrated"
    echo "  Skipping launchd-migrated entrypoint staging — existing $ADK_REL/scripts/launchd-migrated/ will be retained."
fi

# Stage release-owned root shell entrypoints referenced by bundled migrated
# routines. queue-stability-batch.sh sources _defaults.sh from the same
# directory, so deploy both files together.
if [ -f "$REPO/scripts/queue-stability-batch.sh" ]; then
    echo "▸ Staging release root script entrypoints..."
    RELEASE_ROOT_SCRIPTS_STAGED="$ADK_REL/scripts.root.new"
    rm -rf "$RELEASE_ROOT_SCRIPTS_STAGED"
    mkdir -p "$RELEASE_ROOT_SCRIPTS_STAGED"
    cp "$REPO/scripts/_defaults.sh" "$RELEASE_ROOT_SCRIPTS_STAGED/_defaults.sh"
    cp "$REPO/scripts/queue-stability-batch.sh" "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh"
    chmod +x "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh"
else
    echo "⚠ Queue stability entrypoint source missing: $REPO/scripts/queue-stability-batch.sh"
    echo "  Skipping queue stability entrypoint staging — existing $ADK_REL/scripts/queue-stability-batch.sh will be retained."
fi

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

_doctor_postgres_preflight() {
    local label=$1 doctor_json_tmp doctor_rc
    doctor_json_tmp=$(mktemp "${TMPDIR:-/tmp}/agentdesk-doctor.XXXXXX.json") || return 1
    set +e
    "$SOURCE_BINARY" doctor --json >"$doctor_json_tmp" 2>/dev/null
    doctor_rc=$?
    set -e
    if [ ! -s "$doctor_json_tmp" ]; then
        echo "✗ ${label} did not return JSON output."
        rm -f "$doctor_json_tmp"
        return 1
    fi
    if ! python3 - "$doctor_json_tmp" <<'PY'
import json
import sys

path = sys.argv[1]
with open(path, "r", encoding="utf-8") as f:
    data = json.load(f)

checks = data.get("checks", [])
postgres = next((c for c in checks if c.get("id") == "postgres_connection"), None)
if not postgres:
    print("✗ Doctor preflight missing postgres_connection check.")
    raise SystemExit(1)

status = str(postgres.get("status", "")).lower()
evidence = postgres.get("evidence") or {}
drift_fields = {
    "missing_from_resolved": evidence.get("missing_from_resolved") or [],
    "unsuccessful_versions": evidence.get("unsuccessful_versions") or [],
    "checksum_mismatches": evidence.get("checksum_mismatches") or [],
}
drift = {key: value for key, value in drift_fields.items() if value}
if status in {"pass", "ok", "info"} and not drift:
    raise SystemExit(0)

detail = postgres.get("detail") or "no detail"
actual = postgres.get("actual") or "unknown"
if drift:
    drift_json = json.dumps(drift, sort_keys=True)
    print(f"✗ Doctor postgres preflight failed: status={status}, drift={drift_json}, detail={detail}, actual={actual}")
else:
    print(f"✗ Doctor postgres preflight failed: status={status}, detail={detail}, actual={actual}")
raise SystemExit(1)
PY
    then
        rm -f "$doctor_json_tmp"
        return 1
    fi
    if [ "$doctor_rc" -ne 0 ]; then
        echo "⚠ doctor command returned non-zero ($doctor_rc), but postgres preflight check passed."
    fi
    rm -f "$doctor_json_tmp"
}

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

_pg_xml_escape() {
    local s=$1
    s=${s//&/\&amp;}
    s=${s//</\&lt;}
    s=${s//>/\&gt;}
    s=${s//\"/\&quot;}
    s=${s//\'/\&apos;}
    printf '%s' "$s"
}

_install_pg_tunnel_plist() {
    local label_x bin_x config_x root_x
    label_x=$(_pg_xml_escape "$PG_TUNNEL_LABEL") || return 1
    bin_x=$(_pg_xml_escape "$PG_TUNNEL_BIN") || return 1
    config_x=$(_pg_xml_escape "$PG_TUNNEL_CONFIG") || return 1
    root_x=$(_pg_xml_escape "$ADK_REL") || return 1
    mkdir -p "$HOME/Library/LaunchAgents" || return 1
    cat > "$PG_TUNNEL_PLIST_PATH.tmp" <<PLIST_EOF || return 1
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label_x</string>
  <key>ProgramArguments</key>
  <array>
    <string>$bin_x</string>
    <string>$config_x</string>
    <string>-N</string>
    <string>-T</string>
    <string>-o</string><string>BatchMode=yes</string>
    <string>-o</string><string>ConnectTimeout=10</string>
    <string>-o</string><string>ServerAliveInterval=15</string>
    <string>-o</string><string>ServerAliveCountMax=3</string>
    <string>-o</string><string>ExitOnForwardFailure=yes</string>
    <string>-L</string><string>127.0.0.1:15432:/tmp/.s.PGSQL.5432</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>$root_x/logs/pg-tunnel.launchd.out.log</string>
  <key>StandardErrorPath</key><string>$root_x/logs/pg-tunnel.launchd.err.log</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>AGENTDESK_ROOT_DIR</key><string>$root_x</string>
  </dict>
</dict>
</plist>
PLIST_EOF
    mv -f "$PG_TUNNEL_PLIST_PATH.tmp" "$PG_TUNNEL_PLIST_PATH" || return 1
}

_pg_write_probe_conninfo() {
    local local_port=$1 output_dir=$2 password_output=$3
    local config_path
    command -v ruby >/dev/null 2>&1 || return 1
    if [ -n "${DATABASE_URL:-}" ]; then
        DATABASE_URL="$DATABASE_URL" ruby -ruri - "$local_port" "$output_dir" "$password_output" \
            2>/dev/null <<'RUBY'
port, output_dir, password_output = ARGV
uri = URI.parse(ENV.fetch("DATABASE_URL"))
raise "unsupported database URL scheme" unless %w[postgres postgresql].include?(uri.scheme)
decode = ->(value) { URI::DEFAULT_PARSER.unescape(value.to_s) }
host = uri.hostname.to_s
user = decode.call(uri.user)
name = decode.call(uri.path.to_s.sub(%r{\A/}, ""))
password = decode.call(uri.password) if uri.password
option_env = {
  "application_name" => "PGAPPNAME",
  "channel_binding" => "PGCHANNELBINDING",
  "client_encoding" => "PGCLIENTENCODING",
  "connect_timeout" => "PGCONNECT_TIMEOUT",
  "fallback_application_name" => "PGAPPNAME",
  "gssencmode" => "PGGSSENCMODE",
  "krbsrvname" => "PGKRBSRVNAME",
  "options" => "PGOPTIONS",
  "require_auth" => "PGREQUIREAUTH",
  "sslcert" => "PGSSLCERT",
  "sslcrl" => "PGSSLCRL",
  "sslcrldir" => "PGSSLCRLDIR",
  "sslkey" => "PGSSLKEY",
  "sslmode" => "PGSSLMODE",
  "sslrootcert" => "PGSSLROOTCERT",
  "ssl_max_protocol_version" => "PGSSLMAXPROTOCOLVERSION",
  "ssl_min_protocol_version" => "PGSSLMINPROTOCOLVERSION",
  "target_session_attrs" => "PGTARGETSESSIONATTRS"
}
fields = {}
uri.query.to_s.split("&", -1).each do |pair|
  next if pair.empty?
  encoded_key, encoded_value = pair.split("=", 2)
  key = decode.call(encoded_key)
  value = decode.call(encoded_value)
  case key
  when "password"
    password = value
  when "user"
    user = value
  when "dbname"
    name = value
  when "host", "hostaddr", "port"
    next
  else
    env_name = option_env[key]
    fields[env_name] = value if env_name
  end
end
raise "database host, user, or name missing" if host.empty? || user.empty? || name.empty?
fields.merge!("PGHOST" => host, "PGHOSTADDR" => "127.0.0.1",
              "PGPORT" => Integer(port, 10).to_s,
              "PGUSER" => user, "PGDATABASE" => name)
raise "NUL is not allowed in PostgreSQL settings" if fields.values.any? { |value| value.include?("\0") }
fields.each do |env_name, value|
  File.open(File.join(output_dir, env_name), File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write(value)
  end
end
if password
  raise "NUL is not allowed in PostgreSQL password" if password.include?("\0")
  escape = lambda do |value|
    value.to_s.gsub("\\") { "\\\\" }.gsub(":") { "\\:" }
  end
  File.open(password_output, File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write([host, port, name, user, password].map { |value| escape.call(value) }.join(":") + "\n")
  end
end
RUBY
        return $?
    fi
    config_path="$(_release_config_path)" || return 1
    [ -r "$config_path" ] || return 1
    ruby -ryaml - "$config_path" "$local_port" "$output_dir" "$password_output" \
        2>/dev/null <<'RUBY'
config_path, port, output_dir, password_output = ARGV
config = YAML.safe_load(File.read(config_path), aliases: true) || {}
db = config.fetch("database", {})
raise "database disabled" unless db["enabled"] == true
host = db.fetch("host", "127.0.0.1").to_s
user = db.fetch("user", "agentdesk").to_s
name = db.fetch("dbname", "agentdesk").to_s
raise "database host, user, or name missing" if host.empty? || user.empty? || name.empty?
fields = { "PGHOST" => host, "PGHOSTADDR" => "127.0.0.1",
           "PGPORT" => Integer(port, 10).to_s,
           "PGUSER" => user, "PGDATABASE" => name }
raise "NUL is not allowed in PostgreSQL settings" if fields.values.any? { |value| value.include?("\0") }
fields.each do |env_name, value|
  File.open(File.join(output_dir, env_name), File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write(value)
  end
end
if db.key?("password") && !db["password"].nil?
  password = db["password"].to_s
  raise "NUL is not allowed in PostgreSQL password" if password.include?("\0")
  escape = lambda do |value|
    value.to_s.gsub("\\") { "\\\\" }.gsub(":") { "\\:" }
  end
  File.open(password_output, File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write([host, port, name, user, password].map { |value| escape.call(value) }.join(":") + "\n")
  end
end
RUBY
}

# Homebrew upgrades drop the forced /opt/homebrew/bin link of keg-only postgresql@17;
# its opt/ path survives version bumps.
PG_PSQL_FALLBACK=/opt/homebrew/opt/postgresql@17/bin/psql

_pg_psql_bin() {
    if type -P psql; then
        return 0
    fi
    [ -x "$PG_PSQL_FALLBACK" ] || return 1
    echo "  psql not on PATH; using $PG_PSQL_FALLBACK" >&2
    printf '%s\n' "$PG_PSQL_FALLBACK"
}

_pg_sql_probe() {
    local local_port=$1 minimum_wait_secs=${2:-5} conninfo_dir password_file psql_bin
    local attempt=0 max_attempts name value connect_timeout_seen=0
    local -a psql_env=(env -u DATABASE_URL)
    local -a clear_names=(
        PGAPPNAME PGCHANNELBINDING PGCLIENTENCODING PGCONNECT_TIMEOUT PGDATABASE
        PGGSSENCMODE PGHOST PGHOSTADDR PGKEEPALIVES PGKEEPALIVESCOUNT
        PGKEEPALIVESIDLE PGKEEPALIVESINTERVAL PGKRBSRVNAME PGLOADBALANCEHOSTS
        PGOPTIONS PGPASSFILE PGPASSWORD PGPORT PGREQUIREAUTH PGSERVICE
        PGSERVICEFILE PGSSLCERT PGSSLCRL PGSSLCRLDIR PGSSLKEY
        PGSSLMAXPROTOCOLVERSION PGSSLMINPROTOCOLVERSION PGSSLMODE
        PGSSLNEGOTIATION PGSSLROOTCERT PGTARGETSESSIONATTRS PGTCPUSER_TIMEOUT
        PGUSER
    )
    local -a conninfo_names=(
        PGAPPNAME PGCHANNELBINDING PGCLIENTENCODING PGCONNECT_TIMEOUT
        PGGSSENCMODE PGHOST PGHOSTADDR PGKRBSRVNAME PGOPTIONS PGPORT
        PGREQUIREAUTH PGSSLCERT PGSSLCRL PGSSLCRLDIR PGSSLKEY
        PGSSLMAXPROTOCOLVERSION PGSSLMINPROTOCOLVERSION PGSSLMODE
        PGSSLROOTCERT PGTARGETSESSIONATTRS PGUSER PGDATABASE
    )
    psql_bin=$(_pg_psql_bin) || { echo "  psql not found on PATH or at $PG_PSQL_FALLBACK" >&2; return 1; }
    for name in "${clear_names[@]}"; do
        psql_env+=(-u "$name")
    done
    conninfo_dir=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-pg-probe.XXXXXX") || return 1
    PG_TUNNEL_PREFLIGHT_CONNINFO_DIR="$conninfo_dir"
    if ! password_file=$(mktemp "${TMPDIR:-/tmp}/agentdesk-pgpass.XXXXXX"); then
        rm -rf "$conninfo_dir" 2>/dev/null || true
        PG_TUNNEL_PREFLIGHT_CONNINFO_DIR=""
        return 1
    fi
    PG_TUNNEL_PREFLIGHT_PASSWORD_FILE="$password_file"
    chmod 700 "$conninfo_dir" || return 1
    chmod 600 "$password_file" || return 1
    _pg_write_probe_conninfo "$local_port" "$conninfo_dir" "$password_file" || return 1
    for name in "${conninfo_names[@]}"; do
        if [ -f "$conninfo_dir/$name" ]; then
            value=$(<"$conninfo_dir/$name")
            psql_env+=("$name=$value")
            [ "$name" != PGCONNECT_TIMEOUT ] || connect_timeout_seen=1
        fi
    done
    if [ "$connect_timeout_seen" = 0 ]; then
        psql_env+=("PGCONNECT_TIMEOUT=5")
    fi
    if [ -s "$password_file" ]; then
        psql_env+=("PGPASSFILE=$password_file")
    else
        psql_env+=("PGPASSFILE=/dev/null")
    fi
    max_attempts=$((minimum_wait_secs * 4))
    [ "$max_attempts" -ge 20 ] || max_attempts=20
    while [ "$attempt" -lt "$max_attempts" ]; do
        if "${psql_env[@]}" "$psql_bin" --no-psqlrc \
          -v ON_ERROR_STOP=1 -Atqc 'SELECT 1' >/dev/null 2>&1; then
            rm -rf "$conninfo_dir"
            rm -f "$password_file"
            PG_TUNNEL_PREFLIGHT_CONNINFO_DIR=""
            PG_TUNNEL_PREFLIGHT_PASSWORD_FILE=""
            return 0
        fi
        sleep 0.25
        attempt=$((attempt + 1))
    done
    return 1
}

_migrate_pg_tunnel_before_release_stop() {
    local probe_port wrapper_source="$REPO/scripts/pg_tunnel.sh"
    [ -f "$PG_TUNNEL_CONFIG" ] || {
        echo "▸ PG tunnel config absent: $PG_TUNNEL_CONFIG"
        echo "  Supervisor NOT armed on this node (machine-local node gate)."
        return 0
    }
    [ -x "$wrapper_source" ] || { echo "✗ PG tunnel wrapper missing: $wrapper_source"; return 1; }
    "$wrapper_source" --check-config "$PG_TUNNEL_CONFIG" || {
        echo "✗ PG tunnel config invalid: $PG_TUNNEL_CONFIG"
        return 1
    }

    probe_port=$((20000 + ($$ % 20000)))
    echo "▸ Proving remote PostgreSQL Unix-socket route on alternate port..."
    "$wrapper_source" --probe-remote "$PG_TUNNEL_CONFIG" "$probe_port" \
        >/dev/null 2>&1 &
    PG_TUNNEL_PREFLIGHT_PID=$!
    if ! _pg_sql_probe "$probe_port"; then
        echo "✗ Remote PostgreSQL Unix-socket SQL probe failed"
        _cleanup_owned_pg_tunnel_preflight
        return 1
    fi
    _cleanup_owned_pg_tunnel_preflight

    PG_TUNNEL_ROLLBACK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-pg-rollback.XXXXXX") || return 1
    if [ -e "$PG_TUNNEL_BIN" ] \
      && ! cp -p "$PG_TUNNEL_BIN" "$PG_TUNNEL_ROLLBACK_DIR/wrapper"; then
        echo "✗ Failed to snapshot existing PG tunnel wrapper"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    if [ -e "$PG_TUNNEL_PLIST_PATH" ] \
      && ! cp -p "$PG_TUNNEL_PLIST_PATH" "$PG_TUNNEL_ROLLBACK_DIR/plist"; then
        echo "✗ Failed to snapshot existing PG tunnel launchd plist"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    if ! cp -p "$PG_TUNNEL_CONFIG" "$PG_TUNNEL_ROLLBACK_DIR/config"; then
        echo "✗ Failed to snapshot PG tunnel machine config"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE="$wrapper_source"
    PG_TUNNEL_ROLLBACK_MANUAL_CONFIG="$PG_TUNNEL_ROLLBACK_DIR/config"
    PG_TUNNEL_ROLLBACK_JOB_LOADED=0
    PG_TUNNEL_ROLLBACK_MANUAL_KIND="none"
    if launchctl print "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL" >/dev/null 2>&1; then
        if [ ! -f "$PG_TUNNEL_ROLLBACK_DIR/wrapper" ] \
          || [ ! -f "$PG_TUNNEL_ROLLBACK_DIR/plist" ]; then
            echo "✗ Loaded PG tunnel job lacks restorable wrapper/plist snapshots"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
        fi
        PG_TUNNEL_ROLLBACK_JOB_LOADED=1
    else
        if ! PG_TUNNEL_ROLLBACK_MANUAL_KIND=$(
            "$wrapper_source" --canonical-kind 2>/dev/null
        ); then
            echo "✗ Failed to snapshot existing manual PG tunnel state"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
        fi
        case "$PG_TUNNEL_ROLLBACK_MANUAL_KIND" in
            none|tcp|unix) ;;
            *)
                echo "✗ Refusing unknown PG tunnel rollback kind"
                rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
                _reset_pg_tunnel_rollback_state
                return 1
                ;;
        esac
    fi
    PG_TUNNEL_ROLLBACK_ARMED=1
    echo "▸ PG tunnel rollback armed; recovery material: $PG_TUNNEL_ROLLBACK_DIR"

    install -m 0755 "$wrapper_source" "$PG_TUNNEL_BIN" || return 1
    _install_pg_tunnel_plist || return 1
    xattr -d com.apple.quarantine "$PG_TUNNEL_PLIST_PATH" 2>/dev/null || true
    launchctl bootout "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL" 2>/dev/null || true
    if ! "$wrapper_source" --take-over-canonical; then
        echo "✗ Failed to synchronously take over the canonical PG tunnel"
        return 1
    fi
    if ! _pg_wait_canonical_listener_absent; then
        echo "✗ Canonical PG tunnel listener survived synchronous takeover"
        return 1
    fi
    if ! launchctl bootstrap "$PG_TUNNEL_LAUNCHD_DOMAIN" "$PG_TUNNEL_PLIST_PATH"; then
        echo "✗ PG tunnel bootstrap failed"
        return 1
    fi
    # #5151: bootstrap loads the plist but does not guarantee that launchd spawns the
    # process — measured rc=0 with runs=0 even though RunAtLoad=true and KeepAlive=true.
    # The explicit kickstart is what actually starts it (runs 0→1, SQL-ready in 0.25s).
    # Deliberately placed after the single bootout above: adding a second bootout here
    # would re-stop the job the wrapper just claimed as canonical.
    if ! launchctl kickstart -k "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL"; then
        echo "✗ PG tunnel kickstart failed"
        return 1
    fi
    echo "▸ Proving canonical PostgreSQL tunnel readiness on :15432..."
    if ! _pg_sql_probe 15432 12; then
        echo "✗ Canonical PostgreSQL tunnel SQL readiness failed"
        return 1
    fi

    rm -rf "$PG_TUNNEL_ROLLBACK_DIR" || return 1
    _reset_pg_tunnel_rollback_state
    echo "✓ PG tunnel migrated and SQL-ready before release stop"
}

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

_post_deploy_smoke_log_identity_and_size() {
    local log_path="$1"
    if [ "$(uname -s)" = "Darwin" ]; then
        stat -f '%i %z' "$log_path"
    else
        stat -c '%i %s' "$log_path"
    fi
}

_post_deploy_smoke_log_head_fingerprint() {
    local log_path="$1"
    local byte_count="$2"
    case "$byte_count" in
        ''|*[!0-9]*) return 1 ;;
    esac
    if [ "$byte_count" -eq 0 ]; then
        if command -v shasum >/dev/null 2>&1; then
            shasum -a 256 < /dev/null \
                | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
        elif command -v sha256sum >/dev/null 2>&1; then
            sha256sum < /dev/null \
                | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
        elif command -v cksum >/dev/null 2>&1; then
            cksum < /dev/null \
                | awk 'NF >= 2 { print "cksum:" $1 ":" $2; found = 1 } END { if (!found) exit 1 }'
        else
            return 1
        fi
        return
    fi
    if command -v shasum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | shasum -a 256 \
            | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
    elif command -v sha256sum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | sha256sum \
            | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
    elif command -v cksum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | cksum \
            | awk 'NF >= 2 { print "cksum:" $1 ":" $2; found = 1 } END { if (!found) exit 1 }'
    else
        return 1
    fi
}

# Watermark the stdout log only after the old dcserver has exited. The sampler
# uses the byte offset while inode, size, and the bounded head fingerprint still
# prove append-only growth. Rotation, shrink, or a rewritten head selects the
# entire current file (#4511).
POST_DEPLOY_SMOKE_LOG_PATH="$ADK_REL/logs/dcserver.stdout.log"
POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096
POST_DEPLOY_SMOKE_LOG_OFFSET=""
POST_DEPLOY_SMOKE_LOG_INODE=""
POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
if [ ! -e "$POST_DEPLOY_SMOKE_LOG_PATH" ]; then
    POST_DEPLOY_SMOKE_LOG_OFFSET=0
    POST_DEPLOY_SMOKE_LOG_INODE=0
elif POST_DEPLOY_SMOKE_LOG_STAT=$(
    _post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null
); then
    read -r POST_DEPLOY_SMOKE_LOG_INODE POST_DEPLOY_SMOKE_LOG_OFFSET \
        <<< "$POST_DEPLOY_SMOKE_LOG_STAT"
fi
case "$POST_DEPLOY_SMOKE_LOG_OFFSET" in
    ''|*[!0-9]*) ;;
    *)
        POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES="$POST_DEPLOY_SMOKE_LOG_OFFSET"
        if [ "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES" -gt "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ]; then
            POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
        fi
        POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH="$POST_DEPLOY_SMOKE_LOG_PATH"
        if [ ! -e "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH" ]; then
            POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH=/dev/null
        fi
        if ! POST_DEPLOY_SMOKE_LOG_FINGERPRINT=$(
            _post_deploy_smoke_log_head_fingerprint \
                "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH" \
                "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES"
        ); then
            POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
        fi
        ;;
esac
unset POST_DEPLOY_SMOKE_LOG_STAT
unset POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH

# Promote the already signed staged binary atomically. In-place codesign can
# corrupt the OS signing cache if it fails mid-write.
#
# #3858: back up the current good binary BEFORE overwriting it so a runtime-only
# crash (passes compile/doctor/sign but crash-loops on boot) can be rolled back
# instead of leaving the release down with the last-good binary already gone.
REL_BINARY="$ADK_REL/bin/agentdesk"
REL_BINARY_BACKUP="$ADK_REL/bin/agentdesk.prev"
chflags nouchg "$REL_BINARY" 2>/dev/null || true
_arm_policy_generation_backup "$ADK_REL" "$REL_BINARY_BACKUP"
if [ -f "$REL_BINARY_BACKUP" ]; then
    # #3858 (re-entrancy / finding 2): treat .prev as last-KNOWN-GOOD. A leftover
    # .prev means a PRIOR deploy failed before its success-path cleanup, so it
    # holds that deploy's last good binary (captured when the then-live binary was
    # still healthy). The CURRENT live binary may be the unverified/bad binary the
    # prior deploy promoted — do NOT overwrite a good .prev with it. Preserve the
    # existing last-known-good as the rollback target so a re-run can still recover.
    echo "▸ Preserving existing last-known-good backup for rollback (prior deploy left one)..."
    # Ensure it is mutable so the rollback's `mv -f` can consume it.
    chflags nouchg "$REL_BINARY_BACKUP" 2>/dev/null || true
elif [ -f "$REL_BINARY" ]; then
    # No prior backup: the current live binary is the last successful deploy's
    # health-confirmed binary (the success path drops .prev once health passes).
    # Capture it as the rollback target. cp (not mv) so the last-good binary is
    # never absent — both the backup and the live binary exist until the staged
    # binary atomically replaces it; no window where both copies are gone.
    # -p preserves mode/owner (and, since REL_BINARY was just unlocked above, the
    # copy is not immutable).
    #
    # #3858 (re-review finding 1): write the backup ATOMICALLY. A cp -p straight
    # to the final .prev name leaves a truncated .prev if the copy is interrupted
    # (SIGKILL / disk-full / power-loss); a later run's "leftover .prev =
    # last-known-good" branch above would then preserve that corrupt backup, and a
    # post-promotion failure could roll back onto a broken binary. Copy to a temp
    # sibling on the same filesystem, then rename(2): .prev is only ever the
    # complete old or complete new file, and an interrupted copy leaves only a
    # .prev.tmp, which the `[ -f "$REL_BINARY_BACKUP" ]` guard never consumes.
    echo "▸ Backing up current release binary for rollback..."
    cp -p "$REL_BINARY" "$REL_BINARY_BACKUP.tmp"
    rm -f "$REL_BINARY_BACKUP.source.json"
    mv -f "$REL_BINARY_BACKUP.tmp" "$REL_BINARY_BACKUP"
    if [ -f "$REL_BINARY.source.json" ] \
        && cp -p "$REL_BINARY.source.json" "$REL_BINARY_BACKUP.source.json.tmp"; then
        mv -f "$REL_BINARY_BACKUP.source.json.tmp" "$REL_BINARY_BACKUP.source.json" || true
    fi
    rm -f "$REL_BINARY_BACKUP.source.json.tmp" || true
fi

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

# Atomic swap: old → .old, staged → dist, cleanup
if [ "$KEEP_DEPLOYED_DASHBOARD" != 1 ]; then
    if [ ! -d "$DIST_STAGED" ]; then
        echo "⚠ Dashboard staging dir missing ($DIST_STAGED) — re-staging from source"
        cp -r "$DASHBOARD_SOURCE" "$DIST_STAGED"
    fi
    rm -rf "$ADK_REL/dashboard/dist.old"
    if [ -d "$ADK_REL/dashboard/dist" ]; then
        mv "$ADK_REL/dashboard/dist" "$ADK_REL/dashboard/dist.old"
    fi
    if ! mv "$DIST_STAGED" "$ADK_REL/dashboard/dist"; then
        echo "✗ Dashboard swap failed — restoring from backup"
        [ -d "$ADK_REL/dashboard/dist.old" ] && mv "$ADK_REL/dashboard/dist.old" "$ADK_REL/dashboard/dist"
    fi
    rm -rf "$ADK_REL/dashboard/dist.old"
fi

rm -rf "$ADK_REL/skills.old"
[ -d "$ADK_REL/skills" ] && mv "$ADK_REL/skills" "$ADK_REL/skills.old"
mv "$SKILLS_STAGED" "$ADK_REL/skills"
rm -rf "$ADK_REL/skills.old"

# #3288: self-heal policies.dir config drift. The release runtime must load
# policies from the deployed snapshot ($ADK_REL/policies, staged above from the
# deploy-time git shape) — never from a dev workspace working tree, whose
# checked-out branch can silently diverge from the deployed binary. Runs while
# dcserver is stopped, so the rewrite is picked up by the post-deploy start.
AGENTDESK_YAML="$(_release_config_path)"
if [ -f "$AGENTDESK_YAML" ]; then
    POLICIES_DIR_MIGRATION=$(python3 - "$AGENTDESK_YAML" "$ADK_REL/policies" <<'PYEOF' 2>&1
import os
import re
import shutil
import sys
import tempfile

path, want = sys.argv[1], sys.argv[2]
with open(path) as f:
    lines = f.readlines()

out = []
in_policies = False
changed = False
previous = None
unsupported = None
for line in lines:
    body = line.rstrip("\n")
    if re.match(r"^policies:\s*\{", body):
        # Flow-style mapping (policies: {dir: ...}) — refuse to edit rather
        # than risk a bad rewrite; surfaced as a WARN by the caller.
        unsupported = "inline-map"
        in_policies = False
    elif re.match(r"^policies:\s*(#.*)?$", body):
        in_policies = True
    elif in_policies and body.strip() and not body[:1].isspace():
        in_policies = False
    if in_policies:
        # A '#' starts a comment only after whitespace (YAML); an unquoted
        # value may itself contain '#'. Bare/comment-only dir is healed too.
        empty = re.match(r"^(\s+dir:)((?:\s+#.*)|\s*)$", body)
        value = None if empty else re.match(r"^(\s+dir:\s*)([\"']?)(.+?)\2(\s+#.*)?\s*$", body)
        if empty:
            previous = ""
            comment = empty.group(2) if "#" in empty.group(2) else ""
            line = f"{empty.group(1)} {want}{comment}\n"
            changed = True
        elif value:
            previous = value.group(3)
            if previous != want:
                quote = value.group(2)
                tail = value.group(4) or ""
                line = f"{value.group(1)}{quote}{want}{quote}{tail}\n"
                changed = True
    out.append(line)

if changed:
    shutil.copy2(path, path + ".bak-policies-dir")
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path) or ".", prefix=".agentdesk.yaml.")
    try:
        with os.fdopen(fd, "w") as f:
            f.writelines(out)
        shutil.copymode(path, tmp)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise
if unsupported:
    print(f"changed=unsupported style={unsupported} previous={previous}")
else:
    print(f"changed={changed} previous={previous}")
PYEOF
) || POLICIES_DIR_MIGRATION="error: python exited $?"
    case "$POLICIES_DIR_MIGRATION" in
        changed=True*)
            echo "▸ Migrated policies.dir → $ADK_REL/policies ($POLICIES_DIR_MIGRATION; backup: $AGENTDESK_YAML.bak-policies-dir) [#3288]"
            ;;
        changed=False*)
            # Already aligned, or no explicit dir key (the binary's ./policies
            # default resolves to $ADK_REL/policies under the launchd CWD).
            ;;
        *)
            echo "⚠ policies.dir drift check failed (non-fatal): $POLICIES_DIR_MIGRATION"
            echo "  Verify $AGENTDESK_YAML policies.dir points at $ADK_REL/policies [#3288]"
            ;;
    esac
fi

if [ -n "${ROUTINES_STAGED:-}" ] && [ -d "$ROUTINES_STAGED" ]; then
    rm -rf "$ADK_REL/routines.old"
    [ -d "$ADK_REL/routines" ] && mv "$ADK_REL/routines" "$ADK_REL/routines.old"
    mv "$ROUTINES_STAGED" "$ADK_REL/routines"
    ROUTINES_STAGED=""
    rm -rf "$ADK_REL/routines.old"
fi

if [ -n "${LAUNCHD_MIGRATED_STAGED:-}" ] && [ -d "$LAUNCHD_MIGRATED_STAGED" ]; then
    mkdir -p "$ADK_REL/scripts"
    rm -rf "$ADK_REL/scripts/launchd-migrated.old"
    [ -d "$ADK_REL/scripts/launchd-migrated" ] && mv "$ADK_REL/scripts/launchd-migrated" "$ADK_REL/scripts/launchd-migrated.old"
    mv "$LAUNCHD_MIGRATED_STAGED" "$ADK_REL/scripts/launchd-migrated"
    LAUNCHD_MIGRATED_STAGED=""
    rm -rf "$ADK_REL/scripts/launchd-migrated.old"
fi

if [ -n "${RELEASE_ROOT_SCRIPTS_STAGED:-}" ] && [ -d "$RELEASE_ROOT_SCRIPTS_STAGED" ]; then
    mkdir -p "$ADK_REL/scripts"
    mv -f "$RELEASE_ROOT_SCRIPTS_STAGED/_defaults.sh" "$ADK_REL/scripts/_defaults.sh"
    mv -f "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh" "$ADK_REL/scripts/queue-stability-batch.sh"
    chmod +x "$ADK_REL/scripts/queue-stability-batch.sh"
    rm -rf "$RELEASE_ROOT_SCRIPTS_STAGED"
    RELEASE_ROOT_SCRIPTS_STAGED=""
fi

if [ -n "${PROMPTS_STAGED:-}" ] && [ -d "$PROMPTS_STAGED" ]; then
    rm -rf "$ADK_REL/config/agents.old"
    [ -d "$ADK_REL/config/agents" ] && mv "$ADK_REL/config/agents" "$ADK_REL/config/agents.old"
    mv "$PROMPTS_STAGED" "$ADK_REL/config/agents"
    rm -rf "$ADK_REL/config/agents.old"
    [ ! -e "$ADK_REL/config/agents/_shared.md" ] && ln -s _shared.prompt.md "$ADK_REL/config/agents/_shared.md" 2>/dev/null || true
fi

# Keep the user-facing CLI wrapper discoverable via PATH.
echo "▸ Ensuring global agentdesk CLI..."
"$SCRIPT_DIR/ensure-agentdesk-cli.sh"

# Postgres database is operator-managed; SQLite copy removed after #461 cutover.

if [ -f "$REL_LAUNCHD_ENV_FILE" ]; then
    echo "▸ Syncing release launchd env..."
    sync_launchd_plist_environment_from_file "$HOME/Library/LaunchAgents/$PLIST_REL.plist" "$REL_LAUNCHD_ENV_FILE"
fi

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
echo "▸ [timing] phase=release-health seconds=$((SECONDS - HEALTH_PHASE_STARTED))"
echo "▸ [timing] phase=release-activation seconds=$((SECONDS - ACTIVATION_PHASE_STARTED))"
# #5147: ship the .dSYM next to the promoted binary. `sample` (which the
# self-watchdog runs to capture hang dumps) and `atos` look for
# `<binary>.dSYM` in the binary's own directory before falling back to
# Spotlight, and /Users/…/.adk/release/bin is not somewhere we want to rely on
# Spotlight indexing. With it in place a hang dump resolves to file:line;
# without it the dump still resolves to function names from the binary's own
# symbol table (see `[profile.release] strip = "debuginfo"`), so this whole
# step is an upgrade, never a dependency.
#
# Placed AFTER DEPLOY_OK on purpose: if the deploy rolls back to .prev we must
# not have replaced the dSYM of the binary that is actually serving. Entirely
# fail-open — a missing or unwritable dSYM must never fail a health-confirmed
# deploy. dSYMs are matched by Mach-O UUID, so a stale one is ignored rather
# than believed.
#
# COST, stated because it is the largest thing this change adds and it is not
# the +18.4 MiB the binary grew: the bundle measures **276 MB**, and this is a
# full `cp -RL` of it on EVERY deploy (no hardlinking, no rsync delta — the
# .old/.tmp dance below needs a real directory it can move). Steady state is
# also 276 MB resident under bin/, plus a second transient copy during the
# window between `cp` and the `mv` that replaces the incumbent, i.e. ~552 MB
# peak. Worth it against three stalled investigations, but not free, and not
# something to add a second copy of without re-reading this.
_ship_release_dsym() {
    src_dsym="$SOURCE_BINARY.dSYM"
    [ -d "$src_dsym" ] || return 0
    dest_dsym="$REL_BINARY.dSYM"
    rm -rf "$dest_dsym.tmp" "$dest_dsym.old" 2>/dev/null || true
    # -L, not plain -R: cargo emits target/release/agentdesk.dSYM as a SYMLINK
    # into deps/agentdesk-<hash>.dSYM, and BSD cp -R would copy the dangling
    # link instead of the bundle. Verified on this build:
    #   agentdesk.dSYM -> deps/agentdesk-c6adbbf07c76db60.dSYM
    cp -RL "$src_dsym" "$dest_dsym.tmp" || return 0
    # Move the incumbent aside rather than deleting it, and put it BACK if the
    # swap-in fails. The previous order (`mv old` then `rm -rf old`
    # unconditionally) destroyed both copies whenever the second `mv` failed --
    # leaving a promoted binary with no symbols at all, which is worse than the
    # stale-but-UUID-mismatched dSYM it replaced.
    if [ -d "$dest_dsym" ]; then
        mv -f "$dest_dsym" "$dest_dsym.old" 2>/dev/null || true
    fi
    if mv -f "$dest_dsym.tmp" "$dest_dsym" 2>/dev/null; then
        rm -rf "$dest_dsym.old" 2>/dev/null || true
    elif [ -d "$dest_dsym.old" ]; then
        mv -f "$dest_dsym.old" "$dest_dsym" 2>/dev/null || true
        rm -rf "$dest_dsym.tmp" 2>/dev/null || true
    fi
    return 0
}
# `|| true` pins the fail-open contract in the code rather than in the caller's
# shape. The body already ends in `return 0`, so this is currently redundant --
# that is the point: under `set -e` a future edit that lets a non-zero status
# escape would otherwise abort the script AFTER DEPLOY_OK, skipping the chflags
# re-lock and the .prev cleanup below.
_ship_release_dsym || true
if [ -d "$REL_BINARY.dSYM" ]; then
    echo "▸ Shipped debug symbols: $REL_BINARY.dSYM"
else
    echo "⚠ No .dSYM alongside $SOURCE_BINARY — hang dumps will show function"
    echo "  names but no file:line. Check [profile.release] split-debuginfo."
fi
# Lock it against unsigned overwrites (deferred from promotion) and drop the
# now-unneeded rollback backup. chflags is best-effort: failing to re-lock a
# healthy serving binary must not fail the deploy.
chflags uchg "$REL_BINARY" 2>/dev/null || true
chflags nouchg "$REL_BINARY_BACKUP" 2>/dev/null || true
rm -f "$REL_BINARY_BACKUP" 2>/dev/null || true
if [ ! -e "$REL_BINARY_BACKUP" ]; then
    rm -f "$REL_BINARY_BACKUP.source.json" 2>/dev/null || true
fi
# Also drop a stray atomic-backup temp, then the policy backup paired with .prev.
rm -f "$REL_BINARY_BACKUP.tmp" 2>/dev/null || true
_drop_policy_generation_backup "$ADK_REL" "$REL_BINARY_BACKUP"

if _health_json_unhealthy_only_no_provider_runtimes "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}"; then
    echo "✓ Release is serving on :${REL_PORT} (deploy-ready: no provider runtimes registered —"
    echo "  leader-only / no-agent-session node; runtime /api/health stays unhealthy for"
    echo "  monitoring, but the server, DB, and dashboard are up [#4348])"
elif [ "${DEPLOY_KEPT_PREEXISTING_DEGRADED:-0}" = 1 ]; then
    echo "⚠ Release is serving on :${REL_PORT} degraded only by causes present before the deploy (#8496)"
elif _health_json_field_exists "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}" "fully_recovered" \
  && ! _health_json_field_is_true "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}" "fully_recovered"; then
    echo "✓ Release is serving on :${REL_PORT} (startup recovery still in progress)"
elif _health_json_reconcile_only "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}"; then
    echo "✓ Release is serving on :${REL_PORT} (provider reconcile in progress)"
else
    echo "✓ Release is healthy on :${REL_PORT}"
fi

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
POST_DEPLOY_SMOKE_RECOVERY_GATE_S="${AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S:-120}"
# Upper bound on waiting for a connected gateway and a timely Discord read before the first
# scenario message; the wait ends as soon as both hold.
POST_DEPLOY_SMOKE_GATEWAY_READY_S="${AGENTDESK_POST_DEPLOY_SMOKE_GATEWAY_READY_S:-120}"
# The E-35 phase from lease acquisition through scenario execution is capped,
# including its live safety gate, setup/send/fetch HTTP, response wait, record
# poll, refetch, idle check, and teardown. The component timeouts total 1,422
# seconds; 900 seconds is an operational cutoff, not that component sum.
# Reset costs zero because E-35 forbids reset/force-cancel.
POST_DEPLOY_SMOKE_E35_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_E35_DEADLINE_S:-900}"
# E-50/E-51 phase caps: 120 + 150 s plus two idle preflights (5 s each) stay
# under the 300 s budget the turn scenarios may add to the smoke.
POST_DEPLOY_SMOKE_CLAUDE_TURNS_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_CLAUDE_TURNS_DEADLINE_S:-120}"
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

# >>> BEGIN wedge-check region (#5244) — coverage is report-only and point-in-time
POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE='evaluated: %s stall-state marker(s) observed (point-in-time)'; POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE="${POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE/\%s/0}"
_post_deploy_smoke_note() {
    local message="$1"
    printf '%s\n' "$message"
    printf '%s\n' "$message" >> "$POST_DEPLOY_SMOKE_EVIDENCE" || return 1
}

_post_deploy_smoke_fail() {
    local finding="$1"
    POST_DEPLOY_SMOKE_FAILURES+=("$finding")
    _post_deploy_smoke_note "FAIL: $finding" || return 1
    return 1
}

_post_deploy_smoke_optional_accounts_absent() {
    # Account discovery deliberately returns 503/not_installed on nodes that
    # do not have Claude. Only accept that diagnostic when runtime health
    # proves no Claude provider was configured; preserve the #4126 failure gate.
    [ "$1" = "/api/claude-accounts" ] && [ "$2" = "503" ] || return 1
    [ -n "${POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY:-}" ] || return 1
    jq -e '.code == "not_installed"' "$3" >/dev/null 2>&1 || return 1
    jq -e '.providers | (type == "array") and all(.[];
        (type == "object") and (.name | type == "string")
        and (.name | ascii_downcase != "claude"))' \
        "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" >/dev/null 2>&1
}

# Echo /api/health `modules.<name>` as true/false, read as a value (not `jq -e`).
# Non-zero when the body, `modules` object or boolean field is missing, so callers keep full checks.
_post_deploy_smoke_resolve_health_module() {
    local health_body="$1" module="$2" value
    if [ -z "$health_body" ] || [ ! -s "$health_body" ]; then
        return 1
    fi
    if ! value=$(jq -r --arg module "$module" '
        if (type == "object") and ((.modules | type) == "object")
            and ((.modules[$module] | type) == "boolean") then
            .modules[$module]
        else
            error("modules.\($module) is not boolean")
        end
    ' "$health_body"); then
        return 1
    fi
    case "$value" in
        true | false) printf '%s\n' "$value" ;;
        *) return 1 ;;
    esac
}

# An admin-router path answering 404 is an unmounted router only when this run's
# /api/health says modules.admin_api=false; any other status or health shape still fails.
_post_deploy_smoke_profile_unmounted() {
    local endpoint="$1" http_code="$2" admin_path admin_api
    [ "$http_code" = "404" ] || return 1
    for admin_path in "${POST_DEPLOY_SMOKE_ADMIN_API_ENDPOINTS[@]}"; do
        [ "$admin_path" = "$endpoint" ] || continue
        admin_api=$(_post_deploy_smoke_resolve_health_module \
            "${POST_DEPLOY_SMOKE_HEALTH_BODY:-}" admin_api 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || return 1
        [ "$admin_api" = "false" ]
        return
    done
    return 1
}

_post_deploy_smoke_probe_apis() {
    local endpoint body_path http_code
    local failed=0
    POST_DEPLOY_SMOKE_HEALTH_BODY=""
    POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY=""
    POST_DEPLOY_SMOKE_SESSIONS_BODY=""

    for endpoint in "${POST_DEPLOY_SMOKE_CORE_API_ENDPOINTS[@]}"; do
        body_path="$POST_DEPLOY_SMOKE_TMP_DIR/${endpoint//\//_}.json"
        if http_code=$(curl -sS --connect-timeout 2 --max-time 15 \
            -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            -o "$body_path" -w '%{http_code}' \
            "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}${endpoint}"); then
            _post_deploy_smoke_note "api endpoint=${endpoint} status=${http_code}" || return 1
        else
            _post_deploy_smoke_fail "core API ${endpoint}: curl failed" || true
            failed=1
            continue
        fi
        if [ "$http_code" != "200" ]; then
            if _post_deploy_smoke_optional_accounts_absent "$endpoint" "$http_code" "$body_path"; then
                _post_deploy_smoke_note "api endpoint=${endpoint} optional=not_installed; no Claude runtime configured" || return 1
                continue
            fi
            if _post_deploy_smoke_profile_unmounted "$endpoint" "$http_code"; then
                _post_deploy_smoke_note "api endpoint=${endpoint} skipped=profile(admin_api=false)" || return 1
                continue
            fi
            _post_deploy_smoke_fail "core API ${endpoint}: expected HTTP 200, got ${http_code}" || true
            failed=1
        elif [ ! -s "$body_path" ]; then
            _post_deploy_smoke_fail "core API ${endpoint}: HTTP 200 body was empty" || true
            failed=1
        else
            if [ "$endpoint" = "/api/health" ]; then
                POST_DEPLOY_SMOKE_HEALTH_BODY="$body_path"
            elif [ "$endpoint" = "/api/health/detail" ]; then
                POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY="$body_path"
            elif [ "$endpoint" = "/api/sessions" ]; then
                POST_DEPLOY_SMOKE_SESSIONS_BODY="$body_path"
            fi
        fi
    done

    [ "$failed" -eq 0 ]
}

_post_deploy_smoke_wedge_scan_from_file() {
    local health_detail_path="$1"
    # Sole wedge-coverage parser; E-1 parses independently. Scan failures are broad; jq absence is separate.
    jq -r '
        def die($message): error("wedge-schema: " + $message);
        if (type != "object") then die("root is not an object")
        elif ((.fully_recovered | type) != "boolean") then die("fully_recovered is not boolean")
        elif ((.mailboxes | type) != "array") then die(".mailboxes is not an array")
        else
          ([ .mailboxes[]
             | if (type != "object") then die("mailbox entry is not an object")
               elif ((.relay_stall_state | type) != "string") then die("mailbox relay_stall_state is not a string")
               else { ch: ((.channel_id // "?") | tostring),
                      pv: ((.provider // "?") | tostring),
                      s: (.relay_stall_state | ascii_downcase) }
               end ]) as $mailboxes
          | ([ $mailboxes[]
               | select(.s == "tmux_alive_relay_dead"
                       or .s == "stale_thread_proof"
                       or .s == "orphan_pending_token")
               | "marker=stall-state provider=\(.pv) channel=\(.ch) state=\(.s)" ]) as $markers
          | ([ $mailboxes[] | select(.s == "queue_blocked")
               | "obs=queue_blocked provider=\(.pv) channel=\(.ch)" ]) as $queue_observations
          | ([ $mailboxes[] | select(.s == "unpaired_active_token")
               | "obs=unpaired_active_token provider=\(.pv) channel=\(.ch)" ]) as $unpaired_active_token_observations
          | ([ $mailboxes[]
               | select(.s | IN("healthy", "active_foreground_stream", "explicit_background_work",
                               "queue_blocked", "tmux_alive_relay_dead", "stale_thread_proof",
                               "orphan_pending_token", "unpaired_active_token") | not)
               | "obs=unknown_stall_state provider=\(.pv) channel=\(.ch) stall=\(.s)" ]) as $unknown_observations
          | ([ "recovered=\(.fully_recovered)",
               "count=\($markers | length)" ] + $markers
             + $queue_observations + $unpaired_active_token_observations + $unknown_observations)
          | .[]
        end
    ' "$health_detail_path" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"
}

_post_deploy_smoke_wedge_unevaluable() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="unevaluable: $1"
    _post_deploy_smoke_fail "relay wedge check ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || true
    return 1
}

_post_deploy_smoke_wedge_reset() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not run: wedge check did not execute"
}

_post_deploy_smoke_wedge_not_ready() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not evaluated: $1"
    _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}"
}

_post_deploy_smoke_check_wedges() {
    local scan_out recovered marker_count markers line
    if [ -z "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" ] \
      || [ ! -s "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" ]; then
        _post_deploy_smoke_wedge_unevaluable "/api/health/detail body unavailable"
        return 1
    fi
    if ! command -v jq >/dev/null 2>&1; then
        _post_deploy_smoke_wedge_unevaluable "jq unavailable"
        return 1
    fi
    if ! scan_out=$(_post_deploy_smoke_wedge_scan_from_file \
        "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY"); then
        _post_deploy_smoke_wedge_unevaluable "health/detail scan failed"
        return 1
    fi
    while IFS= read -r line; do
        case "$line" in
            recovered=*|count=*|marker=*|obs=*) : ;;
            '') : ;;
            *)
                _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
                return 1
                ;;
        esac
    done <<< "$scan_out"
    recovered=$(printf '%s\n' "$scan_out" | sed -n 's/^recovered=//p')
    marker_count=$(printf '%s\n' "$scan_out" | sed -n 's/^count=//p')
    markers=$(printf '%s\n' "$scan_out" | grep '^marker=' || true)
    case "$recovered" in
        true|false) : ;;
        *)
            _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
            return 1
            ;;
    esac
    case "$marker_count" in
        0) : ;;
        ''|*[!0-9]*|0*)
            _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
            return 1
            ;;
        *) : ;;
    esac
    if { [ "$marker_count" = "0" ] && [ -n "$markers" ]; } \
      || { [ "$marker_count" != "0" ] && [ -z "$markers" ]; }; then
        _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
        return 1
    fi
    case "$recovered:$marker_count" in
        false:*) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not evaluated: startup recovery in progress" ;;
        true:0) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE" ;;
        *) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="${POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE/\%s/$marker_count}" ;;
    esac
    while IFS= read -r line; do
        case "$line" in
            obs=*) _post_deploy_smoke_note "relay wedge observation: ${line#obs=}" || return 1 ;;
            marker=*) [ "$recovered" = "false" ] && { _post_deploy_smoke_note "relay wedge observation: ${line#marker=}" || return 1; } ;;
        esac
    done <<< "$scan_out"
    if [ "$recovered" = "false" ]; then
        _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || return 1
        return 0
    fi
    POST_DEPLOY_SMOKE_READY=true
    if [ "$marker_count" = "0" ]; then
        _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || return 1
        return 0
    fi
    _post_deploy_smoke_fail \
        "relay stall-state marker(s) observed (point-in-time): ${markers//$'\n'/; }" \
        || true
    return 1
}

# <<< END wedge-check region (#5244)

_post_deploy_smoke_check_fail_closed_warn_rate() {
    local log_path="$POST_DEPLOY_SMOKE_LOG_PATH"
    local sample_path="$POST_DEPLOY_SMOKE_TMP_DIR/recent-dcserver.log"
    local current_log_stat current_inode current_size current_head_fingerprint
    local fingerprint_bytes sample_start_byte
    local sampled_lines warn_lines fail_closed_warns
    case "$POST_DEPLOY_SMOKE_LOG_LINES" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid line count ${POST_DEPLOY_SMOKE_LOG_LINES}" || true
            return 1
            ;;
    esac
    case "$POST_DEPLOY_SMOKE_WARN_LIMIT" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid threshold ${POST_DEPLOY_SMOKE_WARN_LIMIT}" || true
            return 1
            ;;
    esac
    if [ "$POST_DEPLOY_SMOKE_LOG_LINES" -eq 0 ] || [ "$POST_DEPLOY_SMOKE_WARN_LIMIT" -lt 2 ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: require lines > 0 and threshold >= 2" || true
        return 1
    fi
    if [ ! -r "$log_path" ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: unreadable log ${log_path}" || true
        return 1
    fi
    case "$POST_DEPLOY_SMOKE_LOG_OFFSET" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: restart log watermark unavailable" || true
            return 1
            ;;
    esac
    case "$POST_DEPLOY_SMOKE_LOG_INODE" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: restart log identity unavailable" || true
            return 1
            ;;
    esac
    if [ -z "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT" ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: restart log fingerprint unavailable" || true
        return 1
    fi
    if ! current_log_stat=$(
        _post_deploy_smoke_log_identity_and_size "$log_path" 2>/dev/null
    ); then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not stat current log ${log_path}" || true
        return 1
    fi
    read -r current_inode current_size <<< "$current_log_stat"
    case "$current_inode:$current_size" in
        *[!0-9:]*|:*|*:)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid current log identity or size" || true
            return 1
            ;;
    esac
    fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_OFFSET"
    if [ "$fingerprint_bytes" -gt "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ]; then
        fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
    fi
    if ! current_head_fingerprint=$(
        _post_deploy_smoke_log_head_fingerprint "$log_path" "$fingerprint_bytes"
    ); then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not fingerprint current log ${log_path}" || true
        return 1
    fi
    if [ "$current_inode" != "$POST_DEPLOY_SMOKE_LOG_INODE" ] \
      || [ "$current_size" -lt "$POST_DEPLOY_SMOKE_LOG_OFFSET" ] \
      || [ "$current_head_fingerprint" != "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT" ]; then
        sample_start_byte=1
    else
        sample_start_byte=$((POST_DEPLOY_SMOKE_LOG_OFFSET + 1))
    fi
    if ! tail -c "+${sample_start_byte}" "$log_path" \
      | tail -n "$POST_DEPLOY_SMOKE_LOG_LINES" > "$sample_path"; then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not read post-restart log lines" || true
        return 1
    fi
    sampled_lines=$(wc -l < "$sample_path" | tr -d ' ') || return 1
    warn_lines=$(awk 'tolower($0) ~ /warn/ { count++ } END { print count + 0 }' "$sample_path") || return 1
    fail_closed_warns=$(awk '
        {
            line = tolower($0)
            if (line ~ /warn/ && line ~ /fail[-_ ]closed/) count++
        }
        END { print count + 0 }
    ' "$sample_path") || return 1
    _post_deploy_smoke_note \
        "fail-closed WARN sample=${sampled_lines} warn_lines=${warn_lines} fail_closed_warns=${fail_closed_warns} threshold=${POST_DEPLOY_SMOKE_WARN_LIMIT}" \
        || return 1
    # A count threshold over a bounded recent window is the density guard:
    # default 5 / 500 lines (1%). It intentionally does not block on one WARN.
    if [ "$fail_closed_warns" -ge "$POST_DEPLOY_SMOKE_WARN_LIMIT" ]; then
        _post_deploy_smoke_fail \
            "fail-closed WARN spike: ${fail_closed_warns} in last ${sampled_lines} post-restart log lines (threshold ${POST_DEPLOY_SMOKE_WARN_LIMIT})" \
            || true
        return 1
    fi
}

# #5026: resolve the `cluster_standby` flag as a *value*, never through `jq -e`.
#
# `jq -e` sets exit status 1 whenever the last output value is `false` or
# `null`, and `false` is exactly the healthy non-standby value. The previous
# `-e` spelling therefore reported "could not prove non-standby" on every
# normal node even though it had extracted the flag correctly. Combined with
# the deliberate skip on `cluster_standby=true`, no input value could ever
# reach the round-trip below — the relay check was unreachable on every
# deploy, which is why it never caught a relay regression.
#
# Echoes `true`/`false` on stdout and returns non-zero only when the flag is
# genuinely unreadable (missing body, malformed JSON, non-boolean field).
# jq stderr is left to the caller's redirect so evidence capture is unchanged.
_post_deploy_smoke_resolve_cluster_standby() {
    local health_body="$1" value
    if [ -z "$health_body" ] || [ ! -s "$health_body" ]; then
        return 1
    fi
    if ! value=$(jq -r '
        if (.cluster_standby | type) == "boolean" then
            .cluster_standby
        else
            error("cluster_standby is not boolean")
        end
    ' "$health_body"); then
        return 1
    fi
    case "$value" in
        true | false)
            printf '%s\n' "$value"
            ;;
        *)
            return 1
            ;;
    esac
}

# Wait before snapshots or injection while recovery restores inflight identity (#5462).
# Racing recovery can clear relay ownership; non-arrival is a coverage gap, not a finding.
_post_deploy_smoke_wait_for_startup_recovery() {
    local budget="$POST_DEPLOY_SMOKE_RECOVERY_GATE_S"
    local body="$POST_DEPLOY_SMOKE_TMP_DIR/recovery-health-detail.json"
    local interval=5 attempts attempt=0 started="$SECONDS" observation recovered remaining request_budget http_code
    case "$budget" in
        ''|*[!0-9]*|0)
            printf 'startup recovery wait budget is invalid: %s\n' "${budget:-<empty>}"
            return 1
            ;;
    esac
    if ! command -v jq >/dev/null 2>&1; then
        printf 'startup recovery state unreadable: jq unavailable\n'
        return 1
    fi
    # Two independent bounds: the elapsed-time deadline is the contract, and the
    # attempt cap keeps the loop finite if the clock behind $SECONDS jumps.
    attempts=$((budget / interval + 1))
    observation="no /api/health/detail read"
    while [ "$attempt" -lt "$attempts" ]; do
        remaining=$((budget - (SECONDS - started)))
        [ "$remaining" -gt 0 ] || break
        attempt=$((attempt + 1))
        request_budget="$remaining"
        [ "$request_budget" -le 15 ] || request_budget=15
        if http_code=$(curl -sS --connect-timeout "$request_budget" --max-time "$request_budget" \
            -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            -o "$body" -w '%{http_code}' \
            "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}/api/health/detail" \
            2>> "$POST_DEPLOY_SMOKE_EVIDENCE") && [ "$http_code" = "200" ]; then
            recovered=$(jq -r '
                if (.fully_recovered | type) == "boolean" then .fully_recovered
                else "unreadable" end
            ' "$body" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE")
            case "$recovered" in
                true)
                    observation="fully_recovered=true arrived after recovery deadline"
                    [ "$((SECONDS - started))" -lt "$budget" ] || break
                    return 0
                    ;;
                false) observation="recovery still in progress" ;;
                *) observation="fully_recovered missing or non-boolean" ;;
            esac
        else
            observation="/api/health/detail request failed"
        fi
        remaining=$((budget - (SECONDS - started)))
        [ "$remaining" -gt 0 ] || break
        [ "$remaining" -le "$interval" ] || remaining="$interval"
        sleep "$remaining"
    done
    printf 'startup recovery did not finish within %ss (%s)\n' "$budget" "$observation"
    return 1
}

_post_deploy_smoke_check_relay_round_trip() {
    local cluster_standby gateway channel_id relay_output relay_log
    local resolve_rc cell_busy cell_guard_rc rc=0
    local run_id
    local config_path
    if [ -z "$POST_DEPLOY_SMOKE_HEALTH_BODY" ] || [ ! -s "$POST_DEPLOY_SMOKE_HEALTH_BODY" ]; then
        _post_deploy_smoke_fail "relay E-1 NOT VERIFIED: /api/health body unavailable for standby gate; round-trip did not run (smoke coverage gap, not a relay failure)" || true
        return 1
    fi
    if ! cluster_standby=$(_post_deploy_smoke_resolve_cluster_standby \
        "$POST_DEPLOY_SMOKE_HEALTH_BODY" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        _post_deploy_smoke_fail "relay E-1 NOT VERIFIED: cluster_standby missing or non-boolean in /api/health; round-trip did not run (smoke coverage gap, not a relay failure)" || true
        return 1
    fi
    if [ "$cluster_standby" = "true" ]; then
        _post_deploy_smoke_note "relay E-1=skipped cluster_standby=true (no standby injection)" || return 1
        return 0
    fi
    # A runner (modules.gateway=false) owns no relay; skip before any config read.
    # An unreadable gateway flag falls through to the round-trip.
    if gateway=$(_post_deploy_smoke_resolve_health_module \
        "$POST_DEPLOY_SMOKE_HEALTH_BODY" gateway 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") \
        && [ "$gateway" = "false" ]; then
        _post_deploy_smoke_note "relay E-1=skipped modules.gateway=false (runner: relay belongs to the gateway)" || return 1
        return 0
    fi
    # Positive breadcrumb (#5026): the standby gate passed and the round-trip is
    # actually executing. Absence of this line in a deploy log means the relay
    # check did not run, which is what silently held for every prior deploy.
    _post_deploy_smoke_note "relay E-1=round-trip proceeding cluster_standby=false" || return 1

    # The runner owns the single wait and validates the fresh snapshot.
    if [ "${POST_DEPLOY_SMOKE_READY:-false}" != "true" ]; then
        _post_deploy_smoke_note "relay E-1=not evaluated: startup recovery unconfirmed for this smoke run" || return 1
        return 0
    fi

    config_path="$(_release_config_path)" || return 1
    # Resolve machine-local channel ids through the existing E2E config resolver.
    if channel_id=$(python3 - "$REPO" "$config_path" "$POST_DEPLOY_SMOKE_RELAY_CELL" \
        2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY'
import sys
from pathlib import Path

repo, config, cell = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
from post_deploy_relay_continuity import SmokeConfigError, load_channel_id_from_config

try:
    channel_id = load_channel_id_from_config(Path(config), cell)
except (FileNotFoundError, SmokeConfigError) as error:
    print(error, file=sys.stderr)
    raise SystemExit(2) from error
except Exception as error:
    print(f"unexpected E2E cell config error: {type(error).__name__}: {error}", file=sys.stderr)
    raise SystemExit(1) from error
print(channel_id)
PY
    ); then
        :
    else
        resolve_rc=$?
        if [ "$resolve_rc" -eq 2 ]; then
            _post_deploy_smoke_note "relay E-1=skipped: no E2E cell configured" || return 1
            return 0
        fi
        _post_deploy_smoke_fail \
            "relay E-1: could not resolve ${POST_DEPLOY_SMOKE_RELAY_CELL} channel from ${config_path}" \
            || true
        return 1
    fi

    if ! POST_DEPLOY_SMOKE_RELAY_PATH=$(python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-path --config "$config_path" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        POST_DEPLOY_SMOKE_RELAY_PATH=""
        _post_deploy_smoke_fail "relay E-1: could not read the session host of ${POST_DEPLOY_SMOKE_RELAY_CELL} channel ${channel_id} from ${config_path}" || true
        return 1
    fi
    _post_deploy_smoke_note "relay cell=${POST_DEPLOY_SMOKE_RELAY_CELL} channel=${channel_id} path=${POST_DEPLOY_SMOKE_RELAY_PATH}" || return 1
    # Right after a restart Discord reads can hang although recovery reports done. Start the
    # scenario clocks only once the gateway is connected and a channel read answers in time.
    if ! python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" gateway-ready --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" --deadline-s "$POST_DEPLOY_SMOKE_GATEWAY_READY_S" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1; then
        _post_deploy_smoke_fail "relay gateway not ready within ${POST_DEPLOY_SMOKE_GATEWAY_READY_S}s; E-1/E-35/E-50/E-51 not run (see gateway-ready lines)" || true
        return 1
    fi

    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID="$channel_id"
    python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-reset --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --config "$config_path" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --cell "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" --queue-runtime-root "$ADK_REL/runtime" --state-output "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" --health-detail-output "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" --sessions-output "$POST_DEPLOY_SMOKE_SESSIONS_BODY" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1 || { rc=$?; if [ "$rc" -eq 3 ]; then _post_deploy_smoke_note "relay E-1=skipped: foreign active turn on cell" || return 1; return 0; fi; _post_deploy_smoke_fail "relay E-1: cell-reset refused (see smoke evidence)" || true; return 1; }

    # Reuse the E2E driver's mailbox/session busy predicates before sending E-1.
    # An unreadable snapshot skips injection; existing API findings remain the smoke result.
    if cell_busy=$(python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-guard --health-detail "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" --sessions "$POST_DEPLOY_SMOKE_SESSIONS_BODY" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        _post_deploy_smoke_note "relay E-1=skipped: foreign active turn on cell" || return 1
        _post_deploy_smoke_note "relay E-1 cell-busy evidence=${cell_busy}" || return 1
        return 0
    else
        cell_guard_rc=$?
        if [ "$cell_guard_rc" -ne 1 ]; then
            _post_deploy_smoke_note "relay E-1=skipped: could not verify E2E cell is idle" || return 1
            return 0
        fi
    fi
    if [ "$POST_DEPLOY_SMOKE_RELAY_PATH" = herdr ]; then
        _post_deploy_smoke_note "relay E-1=not applicable path=herdr: headless turn/start never runs a Herdr-configured channel (executor_not_wired); the cell is idle and its Discord intake is judged by the turn scenarios" || return 1
        return 0
    fi

    run_id="${POST_DEPLOY_SMOKE_STAMP}-E-1-${POST_DEPLOY_SMOKE_RELAY_CELL}"
    relay_output="$ADK_REL/logs/post-deploy-smoke-relay-${POST_DEPLOY_SMOKE_STAMP}"
    relay_log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-e1.log"
    _post_deploy_smoke_note \
        "relay E-1 cell=${POST_DEPLOY_SMOKE_RELAY_CELL} channel=${channel_id} output=${relay_output}" \
        || return 1
    (
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" \
            --channel-id "$channel_id" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter E-1 --run-id "$run_id" \
            --output "$relay_output" \
            --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live \
            --required-coverage-class live
    ) > "$relay_log" 2>&1 || rc=$?
    if [ "$rc" -ne 0 ]; then
        tail -n 40 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
        _post_deploy_smoke_fail "relay E-1 round-trip failed (evidence: ${relay_output})" || true
        return 1
    fi
    tail -n 20 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    _post_deploy_smoke_note "relay E-1 round-trip=pass" || return 1
}

_post_deploy_smoke_check_durable_record() {
    local output log report status rc=0
    # #5264 is a hard prerequisite only for default claude-tui live acceptance.
    # claude-pipe is partial coverage and is not S8 TUI-surface evidence.
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        _post_deploy_smoke_note "durable_record_probe=unevaluable: E-35 channel unavailable; probe did not run" || return 1
        return 0
    fi
    # E-35 declares its durable receipt/frontier proof not applicable on Herdr, and the probe's
    # legacy mailbox gate never finds a Herdr channel ("target mailbox unavailable").
    if [ "$POST_DEPLOY_SMOKE_RELAY_PATH" = herdr ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="not applicable: ${POST_DEPLOY_SMOKE_RELAY_CELL} channel is Herdr-configured; Herdr has no durable receipt/frontier proof"
        _post_deploy_smoke_note "durable_record_probe=${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}" || return 1
        return 0
    fi
    python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" reset-status --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1 || { POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: cell-reset blocked E-35"; _post_deploy_smoke_note "durable_record_probe=skipped: cell-reset blocked E-35" || return 1; return 0; }
    output="$ADK_REL/logs/post-deploy-smoke-durable-${POST_DEPLOY_SMOKE_STAMP}"
    log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-e35.log"
    (
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" \
            --channel-id "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter E-35 --no-reset-before-each \
            --phase-deadline-s "$POST_DEPLOY_SMOKE_E35_DEADLINE_S" \
            --output "$output" --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live --required-coverage-class live
    ) > "$log" 2>&1 || rc=$?
    tail -n 40 "$log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    report="$output/report.${POST_DEPLOY_SMOKE_RELAY_CELL}.json"
    status=$(python3 - "$report" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY' || printf 'unevaluable'
import json, sys
try:
    report = json.load(open(sys.argv[1], encoding="utf-8"))
    probes = [s.get("durable_record_probe", {}) for s in report.get("scenarios", []) if s.get("id") == "E-35"]
    print(probes[-1].get("status", "unevaluable") if probes else "unevaluable")
except Exception:
    print("unevaluable")
PY
    )
    POST_DEPLOY_SMOKE_DURABLE_COVERAGE="$status"
    if [ "$rc" -eq 0 ] && [ "$status" = "evaluated" ]; then
        _post_deploy_smoke_note "durable_record_probe=evaluated: exact durable receipt and covering frontier observed" || return 1
        return 0
    fi
    _post_deploy_smoke_fail "durable_record_probe=${status}: E-35 rc=${rc}; no cleanup attempted; dirty/active residue may remain (evidence: ${output})" || true
    return 1
}

_post_deploy_smoke_run_turn_scenario() {
    local scenario="$1" cell="$2" channel_id="$3" deadline_s="$4"
    local output="$ADK_REL/logs/post-deploy-smoke-turns-${POST_DEPLOY_SMOKE_STAMP}"
    local relay_log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-${scenario}.log"
    local excerpt="$POST_DEPLOY_SMOKE_TMP_DIR/dcserver-${scenario}.log"
    local idle start_stat start_size="" head_bytes=0 start_head="" log_replaced=""
    local start_inode="" held_log="" held_inode current_stat current_inode rotated_log rotated_size
    local verdict rc=0 judge_rc=0 streak
    local run_id="${POST_DEPLOY_SMOKE_STAMP}-${scenario}-${cell}"
    # Consecutive deploys that skipped this cell as not proven idle; PASS/FAIL resets it.
    local streak_cmd=(python3 "$REPO/scripts/e2e/post_deploy_skip_streak.py" --state "$ADK_REL/runtime/post-deploy-smoke-idle-skips.json" --scenario "$scenario" --cell "$cell")
    # Same idle proof as E-1, read fresh: an earlier phase may have left the cell busy.
    if idle=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py preflight \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$cell" \
        --channel-id "$channel_id" --queue-runtime-root "$ADK_REL/runtime" --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" 2>&1); then :; else
        rc=$?; if [ "$rc" -eq 4 ]; then "${streak_cmd[@]}" evaluated >/dev/null 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" || true; _post_deploy_smoke_fail "relay ${scenario} cell=${cell} result=FAIL ${idle}" || true; POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=FAIL"; return 1; fi
        if [[ "$idle" == "skipped: blocked by E-1 FAIL"* ]]; then
            _post_deploy_smoke_note "relay ${scenario}=${idle}" || return 1
        else
            streak=$("${streak_cmd[@]}" skipped 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || streak=unknown
            _post_deploy_smoke_note "relay ${scenario}=skipped: ${cell} not proven idle (${idle}) consecutive=${streak}" || return 1
            # Alert only; the deploy outcome stays as before.
            if [[ "$streak" =~ ^[0-9]+$ ]] && [ "$streak" -ge 2 ]; then
                _notify_channel "⚠ 배포 스모크 ${scenario}: ${cell} 셀(채널 ${channel_id})이 배포 ${streak}회 연속 idle 미증명으로 건너뛰어졌습니다. 셀 점검이 필요합니다. 마지막 사유: ${idle//$'\n'/ }"
            fi
        fi
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=skipped"
        return 0
    fi
    "${streak_cmd[@]}" evaluated >/dev/null 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" || true
    start_stat=$(_post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null) || start_stat=""
    read -r _ start_size <<< "$start_stat" || true
    case "${start_size:-x}" in
        *[!0-9]*|x) ;;
        *)
            head_bytes="$start_size"
            [ "$head_bytes" -le "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ] || head_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
            start_head=$(_post_deploy_smoke_log_head_fingerprint "$POST_DEPLOY_SMOKE_LOG_PATH" "$head_bytes" 2>/dev/null) || start_head=""
            ;;
    esac
    _post_deploy_smoke_note \
        "relay ${scenario} cell=${cell} channel=${channel_id} deadline=${deadline_s}s output=${output}" \
        || return 1
    # Hold the start log open (fd 7) so a rotation mid-run still leaves its run bytes
    # readable; only the very file the watermark measured counts.
    read -r start_inode _ <<< "$start_stat" || true
    if [ -n "$start_head" ] && { exec 7<"$POST_DEPLOY_SMOKE_LOG_PATH"; } 2>/dev/null; then
        # /dev/fd/7 identity: Linux follows the proc link, macOS stats the fd itself.
        if [ "$(uname -s)" = "Darwin" ]; then
            held_inode=$(stat -L -f '%i' /dev/fd/7 2>/dev/null) || held_inode=""
        else
            held_inode=$(stat -L -c '%i' /dev/fd/7 2>/dev/null) || held_inode=""
        fi
        if [ -n "$start_inode" ] && [ "$held_inode" = "$start_inode" ]; then
            held_log=1
        else
            exec 7<&-
        fi
    fi
    (
        exec 7<&-
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$cell" --channel-id "$channel_id" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter "$scenario" --run-id "$run_id" --no-reset-before-each \
            --phase-deadline-s "$deadline_s" \
            --output "$output" --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live --required-coverage-class live
    ) > "$relay_log" 2>&1 || rc=$?
    tail -n 20 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    # Judge only bytes appended since the run started. Rotation can reuse the inode
    # (ext4 does), so the start head fingerprint decides. No start watermark is a FAIL.
    # A mismatch means the log was replaced mid-run: the excerpt is the run bytes the held
    # start file gained before it was rotated away plus the whole replacement (written after
    # the run started). Failure counters there stay a FAIL; clean ones are only partial
    # evidence, which the judge reports unobserved.
    if [ -z "$start_head" ]; then
        excerpt=""
    elif [ "$(_post_deploy_smoke_log_head_fingerprint "$POST_DEPLOY_SMOKE_LOG_PATH" "$head_bytes" 2>/dev/null)" != "$start_head" ]; then
        log_replaced=1
        : > "$excerpt" || excerpt=""
        current_stat=$(_post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null) || current_stat=""
        read -r current_inode _ <<< "$current_stat" || current_inode=""
        # The held fd keeps the start inode alive, so a different current inode is a new
        # file; the same one was rewritten in place and is read once, below.
        if [ -n "$excerpt" ] && [ -n "$held_log" ] && [ "$current_inode" != "$start_inode" ]; then
            tail -c "+$((start_size + 1))" <&7 >> "$excerpt" 2>/dev/null || true
        elif [ -n "$excerpt" ] && [ "$current_inode" = "$start_inode" ]; then
            # dcserver's own rotation (src/logging.rs) copies the log to .1 and truncates it
            # in place. .1 counts only when it still starts with the start file's head.
            rotated_log="${POST_DEPLOY_SMOKE_LOG_PATH}.1"
            read -r _ rotated_size <<< "$(_post_deploy_smoke_log_identity_and_size "$rotated_log" 2>/dev/null)" || rotated_size=""
            if [ -n "$rotated_size" ] && [ "$rotated_size" -ge "$start_size" ] \
                && [ "$(_post_deploy_smoke_log_head_fingerprint "$rotated_log" "$head_bytes" 2>/dev/null)" = "$start_head" ]; then
                tail -c "+$((start_size + 1))" "$rotated_log" >> "$excerpt" 2>/dev/null || true
            fi
        fi
        if [ -n "$excerpt" ] && [ -n "$current_stat" ]; then
            cat "$POST_DEPLOY_SMOKE_LOG_PATH" >> "$excerpt" 2>/dev/null || true
        fi
    elif ! tail -c "+$((start_size + 1))" "$POST_DEPLOY_SMOKE_LOG_PATH" > "$excerpt"; then
        excerpt=""
    fi
    if [ -n "$held_log" ]; then
        exec 7<&-
    fi
    local config_path
    config_path="$(_release_config_path)" || return 1
    verdict=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py judge --config "$config_path" --run-id "$run_id" \
        --report "$output/report.${cell}.json" \
        --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
        --scenario "$scenario" --cell "$cell" --channel-id "$channel_id" \
        --log-excerpt "$excerpt" ${log_replaced:+--log-replaced} --driver-rc "$rc" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || judge_rc=$?
    if [ "$judge_rc" -eq 0 ] && [ -n "$verdict" ]; then
        _post_deploy_smoke_note "$verdict" || return 1
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=pass"
        return 0
    fi
    # Rotation lost only the log counters; the deliveries themselves passed.
    if [ "$judge_rc" -eq 3 ] && [ -n "$verdict" ]; then
        _post_deploy_smoke_note "$verdict" || return 1
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=unobserved"
        return 0
    fi
    [ -n "$verdict" ] || verdict="relay ${scenario} cell=${cell} result=FAIL judge produced no verdict (rc=${judge_rc})"
    _post_deploy_smoke_fail "${verdict} (evidence: ${output})" || true
    POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=FAIL"
    return 1
}

_post_deploy_smoke_check_turn_scenarios() {
    local failed=0 codex_channel resolve_rc
    local config_path
    POST_DEPLOY_SMOKE_TURN_COVERAGE=""
    # Ride E-1's gates: an empty channel means standby, unconfigured or unproven.
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        POST_DEPLOY_SMOKE_TURN_COVERAGE="E-50=skipped E-51=skipped"
        _post_deploy_smoke_note "relay E-50/E-51=skipped: E-1 resolved no relay channel" || return 1
        return 0
    fi
    case "$POST_DEPLOY_SMOKE_RELAY_CELL" in
        claude-*)
            _post_deploy_smoke_run_turn_scenario E-50 "$POST_DEPLOY_SMOKE_RELAY_CELL" \
                "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" "$POST_DEPLOY_SMOKE_CLAUDE_TURNS_DEADLINE_S" \
                || failed=1
            ;;
        *)
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-50=skipped"
            _post_deploy_smoke_note "relay E-50=skipped: relay cell ${POST_DEPLOY_SMOKE_RELAY_CELL} is not a Claude cell" || return 1
            ;;
    esac
    config_path="$(_release_config_path)" || return 1
    # Same machine-local resolver as E-1: channel ids are never hard-coded.
    if codex_channel=$(python3 - "$REPO" "$config_path" "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
        2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY'
import sys
from pathlib import Path

repo, config, cell = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
from post_deploy_relay_continuity import SmokeConfigError, load_channel_id_from_config

try:
    print(load_channel_id_from_config(Path(config), cell))
except (FileNotFoundError, SmokeConfigError) as error:
    print(error, file=sys.stderr)
    raise SystemExit(2) from error
PY
    ); then
        _post_deploy_smoke_run_turn_scenario E-51 "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
            "$codex_channel" "$POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S" || failed=1
    else
        resolve_rc=$?
        if [ "$resolve_rc" -eq 2 ]; then
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-51=skipped"
            _post_deploy_smoke_note "relay E-51=skipped: no ${POST_DEPLOY_SMOKE_CODEX_TURNS_CELL} E2E cell configured" || return 1
        else
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-51=FAIL"
            _post_deploy_smoke_fail \
                "relay E-51: could not resolve ${POST_DEPLOY_SMOKE_CODEX_TURNS_CELL} channel from ${config_path}" \
                || true
            failed=1
        fi
    fi
    POST_DEPLOY_SMOKE_TURN_COVERAGE="${POST_DEPLOY_SMOKE_TURN_COVERAGE# }"
    [ "$failed" -eq 0 ]
}

_run_post_deploy_functional_smoke() {
    local failed=0 recovery_gap recovery_confirmed=false
    local peer_deploy_failed="${1:-0}"
    _post_deploy_smoke_wedge_reset
    POST_DEPLOY_SMOKE_READY=false
    POST_DEPLOY_SMOKE_FAILURES=()
    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=""
    POST_DEPLOY_SMOKE_RELAY_PATH=""
    POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 did not run"
    POST_DEPLOY_SMOKE_TURN_COVERAGE="not run: turn scenarios did not execute"
    if [ "$peer_deploy_failed" = 1 ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 skipped because peer deployment failed"
        POST_DEPLOY_SMOKE_TURN_COVERAGE="E-1=skipped E-35=skipped E-50=skipped E-51=skipped: peer deployment failed"
    fi
    mkdir -p "$ADK_REL/logs" || return 1
    : > "$POST_DEPLOY_SMOKE_EVIDENCE" || return 1
    POST_DEPLOY_SMOKE_TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-post-deploy-smoke.XXXXXX") || return 1
    _post_deploy_smoke_note "post-deploy functional smoke start stamp=${POST_DEPLOY_SMOKE_STAMP} port=${REL_PORT}" || return 1

    if recovery_gap=$(_post_deploy_smoke_wait_for_startup_recovery); then
        recovery_confirmed=true
    fi
    if ! _post_deploy_smoke_probe_apis; then
        failed=1
    fi
    if [ "$recovery_confirmed" = "true" ]; then
        if ! _post_deploy_smoke_check_wedges; then
            failed=1
        fi
    else
        _post_deploy_smoke_wedge_not_ready "$recovery_gap" || failed=1
    fi
    if ! _post_deploy_smoke_check_fail_closed_warn_rate; then
        failed=1
    fi
    if [ "$peer_deploy_failed" = 1 ]; then
        _post_deploy_smoke_note "relay ${POST_DEPLOY_SMOKE_TURN_COVERAGE}" || failed=1
    elif [ "${POST_DEPLOY_SMOKE_SCOPE:-full}" = "api" ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="not evaluated: operator selected API smoke scope"
        POST_DEPLOY_SMOKE_TURN_COVERAGE="not evaluated: operator selected API smoke scope"
        _post_deploy_smoke_note "relay E-1/E-35/E-50/E-51=not evaluated: API smoke scope; no provider turns or Discord test messages" || failed=1
    elif [ "$POST_DEPLOY_SMOKE_READY" = "true" ]; then
        if ! _post_deploy_smoke_check_relay_round_trip; then
            failed=1
        fi
        if ! _post_deploy_smoke_check_durable_record; then
            failed=1
        fi
        if ! _post_deploy_smoke_check_turn_scenarios; then
            failed=1
        fi
    else
        _post_deploy_smoke_note "relay E-1/E-35/E-50/E-51=not evaluated: startup recovery unconfirmed for this smoke run" || failed=1
    fi
    rm -rf "$POST_DEPLOY_SMOKE_TMP_DIR" 2>/dev/null || true
    POST_DEPLOY_SMOKE_TMP_DIR=""
    [ "$failed" -eq 0 ]
}

_report_post_deploy_smoke_failure() {
    local draft_path="$ADK_REL/logs/post-deploy-smoke-issue-draft-${POST_DEPLOY_SMOKE_STAMP}.md"
    local commit_sha node_name issue_url finding alert_text
    local issue_stderr tmp_issue_stdout tmp_issue_stderr rc issue_capture_limit=4096 LC_ALL=C
    commit_sha=$(git -C "$REPO" rev-parse HEAD 2>/dev/null || printf 'unknown')
    node_name=$(hostname 2>/dev/null || printf 'unknown')

    if ! {
        printf '# Post-deploy functional smoke regression\n\n'
        printf -- '- Detected: `%s`\n' "$POST_DEPLOY_SMOKE_STAMP"
        printf -- '- Node: `%s`\n' "$node_name"
        printf -- '- Commit: `%s`\n' "$commit_sha"
        printf -- '- Port: `%s`\n' "$REL_PORT"
        printf -- '- Evidence: `%s`\n\n' "$POST_DEPLOY_SMOKE_EVIDENCE"
        printf -- '- Relay wedge coverage: `%s`\n\n' "${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
        printf -- "- Durable record coverage: \`%s\`\n\n" "${POST_DEPLOY_SMOKE_DURABLE_COVERAGE:-unevaluable: E-35 did not run}"
        printf -- "- Turn scenarios: \`%s\`\n\n" "${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        printf '## Findings\n\n'
        for finding in "${POST_DEPLOY_SMOKE_FAILURES[@]}"; do
            printf -- '- %s\n' "$finding"
        done
        printf '\n## Deploy disposition\n\n'
        printf 'Fail-open: the health-confirmed release was not rolled back and peer propagation/source-manifest work continued.\n'
    } > "$draft_path"; then
        echo "⚠ Post-deploy smoke issue draft write FAILED: $draft_path"
        draft_path="unavailable"
    fi

    alert_text="⚠ post-deploy functional smoke FAILED (fail-open; release remains serving)
node: ${node_name}
commit: ${commit_sha}
draft: ${draft_path}
evidence: ${POST_DEPLOY_SMOKE_EVIDENCE}"
    alert_text="${alert_text}
relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
    alert_text="${alert_text}
durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE:-unevaluable: E-35 did not run}"
    alert_text="${alert_text}
turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
    for finding in "${POST_DEPLOY_SMOKE_FAILURES[@]}"; do
        alert_text="${alert_text}
- ${finding}"
    done
    _notify_channel "$alert_text"

    # Default OFF; only literal `confirmed` (a real regression, not relay/API flake) may file.
    # Byte-count guarantees cover NUL-free text only; command substitution drops NULs and can undercount.
    if [ "$POST_DEPLOY_SMOKE_CREATE_ISSUE" = "confirmed" ] && [ -f "$draft_path" ]; then
        if command -v gh >/dev/null 2>&1; then
            if tmp_issue_stdout=$(mktemp "${TMPDIR:-/tmp}/agentdesk-issue-stdout.XXXXXX") \
                && tmp_issue_stderr=$(mktemp "${TMPDIR:-/tmp}/agentdesk-issue-stderr.XXXXXX"); then
                if python3 "$SCRIPT_DIR/ci-timeout.py" 10 gh issue create \
                    --repo itismyfield/AgentDesk \
                    --title "ops: post-deploy functional smoke regression (${node_name})" \
                    --body-file "$draft_path" > "$tmp_issue_stdout" 2> "$tmp_issue_stderr"; then
                    rc=0
                else
                    rc=$?
                fi
                issue_stderr=$(head -c "$((issue_capture_limit + 1))" "$tmp_issue_stderr" 2>/dev/null; printf x); issue_stderr=${issue_stderr%x}
                printf '%s' "${issue_stderr:0:issue_capture_limit}" >> "$POST_DEPLOY_SMOKE_EVIDENCE"
                [ "${#issue_stderr}" -le "$issue_capture_limit" ] || printf '\n[gh stderr truncated at %s bytes]\n' "$issue_capture_limit" >> "$POST_DEPLOY_SMOKE_EVIDENCE"
                if [ "$rc" -eq 0 ]; then
                    issue_url=$(head -c "$((issue_capture_limit + 1))" "$tmp_issue_stdout" 2>/dev/null; printf x)
                    issue_url=${issue_url%x}
                    if [ "${#issue_url}" -gt "$issue_capture_limit" ]; then
                        echo "⚠ Post-deploy smoke issue creation returned truncated stdout; draft retained: $draft_path"
                    elif issue_url=${issue_url%$'\n'}; [ -z "$issue_url" ]; then
                        echo "⚠ Post-deploy smoke issue creation returned empty stdout; draft retained: $draft_path"
                    elif [[ "$issue_url" =~ ^https://github\.com/itismyfield/AgentDesk/issues/[0-9]+$ ]]; then
                        echo "⚠ Post-deploy smoke issue created (confirmed mode): $issue_url"
                    else
                        echo "⚠ Post-deploy smoke issue creation returned invalid stdout; draft retained: $draft_path"
                    fi
                else
                    echo "⚠ Post-deploy smoke issue creation FAILED; draft retained: $draft_path"
                fi
                rm -f "$tmp_issue_stdout" "$tmp_issue_stderr"
            else
                rm -f "${tmp_issue_stdout:-}" "${tmp_issue_stderr:-}"
                echo "⚠ Post-deploy smoke issue creation FAILED: could not allocate output files; draft retained: $draft_path"
            fi
        else
            echo "⚠ Post-deploy smoke issue creation requested but gh is unavailable; draft retained: $draft_path"
        fi
    elif [ "$POST_DEPLOY_SMOKE_CREATE_ISSUE" != "off" ]; then
        echo "⚠ Ignoring AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE=${POST_DEPLOY_SMOKE_CREATE_ISSUE}; use literal 'confirmed' or 'off'"
    fi
    return 0
}

_run_post_deploy_smoke_stage() {
    local smoke_peer_failed="$1" smoke_phase_started="$SECONDS"
    POST_DEPLOY_SMOKE_STAMP="$(date -u '+%Y%m%dT%H%M%SZ' 2>/dev/null || printf 'unknown')-$$"
    POST_DEPLOY_SMOKE_EVIDENCE="$ADK_REL/logs/post-deploy-smoke-${POST_DEPLOY_SMOKE_STAMP}.log"
# >>> BEGIN smoke-disposition region (#5244)
    echo "▸ Running post-deploy functional smoke (#4262)..."
    # INVARIANT: the ENTIRE smoke block is fail-open. We are past DEPLOY_OK, so a
    # functional failure must degrade to a loud warning + channel alert + local
    # issue draft and let the script continue. It must NEVER roll back, exit 1,
    # poison the healthy deploy's exit code, or skip watchdog/PG-tunnel install,
    # _write_release_source_manifest, or peer verdict handling.
    #
    # The smoke function runs from an `if` guard, suspending `set -e` within it;
    # each fallible step is nevertheless explicitly guarded or carries `|| return`.
    if _run_post_deploy_functional_smoke "${smoke_peer_failed:-0}"; then
        if case "$POST_DEPLOY_SMOKE_WEDGE_COVERAGE:$POST_DEPLOY_SMOKE_DURABLE_COVERAGE" in
            "$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE:$POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE") true ;;
            *) false ;;
        esac
        then
            case "$POST_DEPLOY_SMOKE_WEDGE_COVERAGE" in
                "$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE")
                    echo "✓ Post-deploy functional smoke passed (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
                    ;;
                *)
                    echo "△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
                    ;;
            esac
            echo "  durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}"
            echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        else
            echo "△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
            echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        fi
    else
        echo "⚠ POST-DEPLOY FUNCTIONAL SMOKE FAILED — deploy remains healthy (fail-open)"
        echo "  relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}"
        echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        echo "  evidence: $POST_DEPLOY_SMOKE_EVIDENCE"
        if [ -n "$POST_DEPLOY_SMOKE_TMP_DIR" ]; then
            rm -rf "$POST_DEPLOY_SMOKE_TMP_DIR" 2>/dev/null || true
            POST_DEPLOY_SMOKE_TMP_DIR=""
        fi
        if [ "${#POST_DEPLOY_SMOKE_FAILURES[@]}" -eq 0 ]; then
            POST_DEPLOY_SMOKE_FAILURES+=("smoke harness failed before recording a functional finding")
        fi
        _report_post_deploy_smoke_failure || true
    fi
# <<< END smoke-disposition region (#5244)
    echo "▸ [timing] phase=smoke seconds=$((SECONDS - smoke_phase_started))"

    # Continuous E2E companion: dormant without its machine-local config, and never a deploy failure.
    bash "$SCRIPT_DIR/e2e/continuous/after_deploy.sh" "$REPO" "$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" \
        "$POST_DEPLOY_SMOKE_STAMP" || true
}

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

_write_release_source_manifest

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
echo "▸ [timing] phase=deploy-total seconds=$((SECONDS - DEPLOY_RUN_STARTED))"

echo "═══ Deploy Complete ═══"
