#!/usr/bin/env bash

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
    if [ -n "${CAMPAIGN_LEDGER_OLD_BOOT:-}" ]; then
        printf ' AGENTDESK_CAMPAIGN_LEDGER_RUN=%q AGENTDESK_CAMPAIGN_LEDGER_STARTED=%q' \
            "$CAMPAIGN_LEDGER_RUN" "$CAMPAIGN_LEDGER_STARTED"
    fi
    local name value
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
        AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL \
        AGENTDESK_DEPLOY_HIGH_CPU_PCT \
        AGENTDESK_DEPLOY_TEST_MODE \
        AGENTDESK_REL_PORT \
        AGENTDESK_REPORT_CHANNEL_ID \
        AGENTDESK_REPORT_PROVIDER \
        AGENTDESK_POST_DEPLOY_SMOKE_SCOPE \
        AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS \
        AGENTDESK_BUNDLE_ID \
        AGENTDESK_DCSERVER_LABEL \
        AGENTDESK_PLIST_REL \
        AGENTDESK_DEPLOY_REPORT_SOURCE
    do
        value="${!name:-}"
        [ -n "$value" ] || continue
        printf ' %s=%q' "$name" "$value"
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
    grep -q '^CDHash=.' <<< "$details" || return 1
    grep -q '^Identifier=.' <<< "$details" || return 1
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
            rm -f "$directory/agentdesk" "$directory/manifest.json" "$directory/dashboard.zip" 2>/dev/null || true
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
    local dashboard="${DASHBOARD_SOURCE:-$REPO/dashboard/dist}"
    PEER_BINARY_FAILURE="dashboard or binary manifest creation failed"
    if ! python3 - "$DEPLOY_PEER_BINARY_SOURCE" "$local_dir/manifest.json" "$sha" "$platform" "$signature" "$DEPLOY_BUILD_PROFILE" "$SCRIPT_DIR" "$dashboard" <<'PY'
import hashlib
import json
import subprocess
import sys
import zipfile
from pathlib import Path

binary, output, sha, platform, signature, profile, scripts, dashboard = sys.argv[1:]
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
dist = Path(dashboard)
if not (dist / 'index.html').is_file():
    sys.exit(f"Missing dashboard: {dist}/index.html")
archive = Path(output).with_name("dashboard.zip")
with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
    for path in dist.rglob("*"):
        if path.is_symlink():
            sys.exit(f"Unexpected dashboard symlink: {path}")
        if path.is_file():
            bundle.write(path, path.relative_to(dist))
manifest["dashboard_sha256"] = hashlib.sha256(archive.read_bytes()).hexdigest()
Path(output).write_text(json.dumps(manifest) + '\n')
print(f"▸ [peer-binary] source={sha} sha256={manifest['sha256']} size={manifest['size']}")
PY
    then
        rm -f "$local_dir/manifest.json" "$local_dir/dashboard.zip"
        rmdir "$local_dir" 2>/dev/null || true
        return 2
    fi
    PEER_BINARY_FAILURE="transfer failed"
    command="mkdir -p $(printf '%q' "$peer_root/bin") && mktemp -d $(printf '%q' "$peer_root/bin/.peer-transfer.XXXXXX")"
    if remote_dir="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")")" \
        && [[ "$remote_dir" == "$peer_root/bin/.peer-transfer."?????? ]]; then
        started="$SECONDS"
        scp -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$DEPLOY_PEER_BINARY_SOURCE" "$peer:$remote_dir/agentdesk" \
            && scp -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$local_dir/manifest.json" "$peer:$remote_dir/manifest.json" || rc=1
        if [ "$rc" = 0 ] && ! scp -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$local_dir/dashboard.zip" "$peer:$remote_dir/dashboard.zip"; then
            PEER_BINARY_FAILURE="dashboard transfer failed"
            rc=2
        fi
        echo "▸ [timing] phase=peer-transfer peer=$peer seconds=$((SECONDS - started)) rc=$rc"
        if [ "$rc" = 0 ]; then
            PEER_BINARY_ENV="AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "$remote_dir")"
        else
            _cleanup_peer_binary_on_peer "$peer" "$peer_root" "AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "$remote_dir")"
        fi
    else
        rc=1
    fi
    rm -f "$local_dir/manifest.json" "$local_dir/dashboard.zip"
    rmdir "$local_dir" 2>/dev/null || true
    return "$rc"
}

_deploy_builder_host() {
    [ -f "$ADK_REL/config/deploy-builder.txt" ] || return 0
    sed -nE 's/[[:space:]]*#.*$//; s/^[[:space:]]+//; s/[[:space:]]+$//; /^$/d; p; q' \
        "$ADK_REL/config/deploy-builder.txt"
}

_send_shared_config_to_peer() {
    local peer="$1" remote_path="$2/runtime/shared-config.yaml" builder config payload command
    builder="$(_deploy_builder_host)" || return 1
    if [ -n "$builder" ] && [ "$(hostname -s)" != "$builder" ]; then
        echo "▸ [peer:$peer] shared config sync skipped: the canonical config is on $builder"
        return 0
    fi
    echo "▸ [peer:$peer] Sending shared agentdesk.yaml settings..."
    config="$(_release_config_path)" || return 1
    payload="$(ruby "$SCRIPT_DIR/sync_shared_config.rb" export "$config")" || return 1
    remote_path="$(printf '%q' "$remote_path")"
    command="umask 077 && mkdir -p ${remote_path%/*} && cat >${remote_path}.new && mv -f ${remote_path}.new ${remote_path}"
    ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")" <<<"$payload" || return 1
    shared_config_env=" AGENTDESK_DEPLOY_SHARED_CONFIG=$remote_path"
}

_apply_shared_config() {
    local payload="${AGENTDESK_DEPLOY_SHARED_CONFIG:-}" config
    [ -n "$payload" ] || return 0
    echo "▸ Applying shared agentdesk.yaml settings..."
    config="$(_release_config_path)" || return 1
    AGENTDESK_ROOT_DIR="$ADK_REL" ruby "$SCRIPT_DIR/sync_shared_config.rb" apply "$config" "$STAGED_BINARY" \
        <"$payload" || return 1
    rm -f "$payload"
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
    local shared_config_env=""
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
        if [ "$expected_repo_head" != "$DEPLOY_TARGET_SHA" ]; then
            echo "✗ [peer:$peer] leader HEAD ($expected_repo_head) is not AGENTDESK_DEPLOY_TARGET_SHA ($DEPLOY_TARGET_SHA); refusing peer deploy"
            return 1
        fi
        remote_presync_command="set -e
${remote_cd_command}
target_sha=$(printf '%q' "$DEPLOY_TARGET_SHA")
git fetch --quiet --no-tags --no-write-fetch-head --refmap= origin +refs/heads/main:refs/agentdesk-deploy/peer-sync
main_sha=\$(git rev-parse --verify 'refs/agentdesk-deploy/peer-sync^{commit}')
git checkout --quiet main
if ! git merge-base --is-ancestor \"\$target_sha\" \"\$main_sha\"; then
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
git fetch --quiet --no-tags --no-write-fetch-head --refmap= origin +refs/heads/main:refs/agentdesk-deploy/peer-sync
main_sha=\$(git rev-parse --verify 'refs/agentdesk-deploy/peer-sync^{commit}')
git checkout --quiet main
git merge --quiet --ff-only \"\$main_sha\""
    fi
    if [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ]; then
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
    peer_info="${peer_info//$'\r'/}"
    peer_adk_rel="${peer_info%%$'\n'*}"
    peer_health_port="${peer_info##*$'\n'}"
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

    local routines="${ROUTINES_STAGED:-$ADK_REL/routines}"
    if [ -d "$routines" ]; then
        echo "▸ [peer:$peer] Syncing operator routine scripts..."
        if ! rsync -a --update -e "ssh -o ConnectTimeout=$DEPLOY_SSH_CONNECT_TIMEOUT" \
            "$routines/" "$peer:$peer_adk_rel/routines/"; then
            echo "✗ [peer:$peer] routine script sync failed"
            return 1
        fi
    fi

    if ! _send_shared_config_to_peer "$peer" "$peer_adk_rel"; then
        echo "✗ [peer:$peer] could not send the shared config; the peer was not deployed"
        return 1
    fi
    env_prelude="$env_prelude$shared_config_env"

    if _prepare_peer_binary "$peer" "$remote_cd_command" "$peer_adk_rel" "$expected_repo_head"; then
        env_prelude="$env_prelude $PEER_BINARY_ENV"
    else
        if [ "$?" = 2 ] || [ "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}" != 1 ]; then
            echo "✗ [peer:$peer] DEPLOY_FAILED_PEER: $PEER_BINARY_FAILURE" >&2
            return 1
        fi
        echo "▸ [peer-binary] fallback: $PEER_BINARY_FAILURE; building on peer $peer"
    fi
    remote_deploy_command="${remote_cd_command} && AGENTDESK_REPO_DIR=\"\$PWD\" ${env_prelude} AGENTDESK_DEPLOY_LOG=$(printf '%q' "$peer_log_path") bash scripts/deploy-release.sh${quoted_args}"

    # shellcheck disable=SC2034
    PEER_LEG_LAUNCHED=1
    echo "▸ [peer:$peer] Running deploy-release.sh..."
    if ! ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$remote_deploy_command")" \
        | sed '/^═══ Deploy Complete ═══$/s/^/[peer] /; /^═══ DEPLOY FAILED (exit=[0-9]*) ═══$/s/^/[peer] /'; then
        echo "✗ [peer:$peer] deploy-release.sh failed"
        if [ -n "$PEER_BINARY_ENV" ]; then
            _cleanup_peer_binary_on_peer "$peer" "$peer_adk_rel" "$PEER_BINARY_ENV"
        fi
        return 1
    fi

    echo "▸ [peer:$peer] deploy launched; waiting for observed verdict..."
    _wait_for_peer_deploy_verdict \
        "$peer" "$peer_log_path" "$peer_manifest_path" "$peer_health_port" "$expected_repo_head" || verdict_rc=$?
    if [ "$verdict_rc" = 0 ] && [ -n "${CAMPAIGN_LEDGER_OLD_BOOT:-}" ]; then
        campaign_ledger_peer_witness "$peer" "$peer_log_path" || true
    fi
    echo "▸ [timing] phase=peer-total peer=$peer seconds=$((SECONDS - peer_started)) rc=$verdict_rc"
    return "$verdict_rc"
}

_deploy_to_all_peers() {
    [ "$DEPLOY_PEER_INVOCATION" != "1" ] || {
        return 0
    }

    local peers
    peers=$(_resolve_deploy_peers)
    if [ -z "$peers" ]; then
        echo "▸ --all-nodes set but no peers resolved; skipping cluster deploy."
        echo "  configure peers via:"
        echo "    - $DEPLOY_PEERS_FILE  (one SSH alias per line, '#' comments allowed)"
        echo "    - AGENTDESK_DEPLOY_PEERS=worker-a,worker-b  (comma-separated env)"
        echo "    - --peer <ssh-alias>  (repeatable flag)"
        return 0
    fi

    echo "═══ Cluster Deploy → Peers ═══"
    local failures=0
    while IFS= read -r peer; do
        [ -n "$peer" ] || continue
        if ! _deploy_to_one_peer "$peer" "$@" </dev/null; then
            failures=$((failures + 1))
            [ "${PEERS_STOP_ON_FAILURE:-0}" != 1 ] || break
        fi
    done <<<"$peers"

    if [ "$failures" -gt 0 ]; then
        echo "✗ Cluster deploy: $failures peer(s) failed"
        return 1
    fi
}
