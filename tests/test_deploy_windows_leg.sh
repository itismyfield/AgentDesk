#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")/../scripts" && pwd)"
. "$SCRIPT_DIR/lib/deploy_windows.sh"
ADK_REL="$(mktemp -d)"
trap 'rm -rf "$ADK_REL"' EXIT
mkdir "$ADK_REL"/{runtime,logs,config}
cd "$ADK_REL"
export DEPLOY_ALL_NODES=1 DEPLOY_PEER_INVOCATION=0 DEPLOY_SSH_CONNECT_TIMEOUT=1
DEPLOY_BUILT_SOURCE_SHA="$(printf '%040d' 1)"
advance=0
_migration_floor_may_advance() { [ "$advance" = 1 ]; }
ssh() {
    local frame cmd
    IFS= read -r frame && [[ $frame == *. ]] || { echo incomplete-script; return 1; }
    printf '%s' "${frame%.}" | base64 -d >sent.ps1
    cmd="$(sed -E 's/\$[[:alpha:]_][[:alnum:]_]*//g' <<<"${*: -1}")"
    if [[ $cmd == *' -EncodedCommand '* ]]; then
        cmd="$(base64 -d <<<"${cmd#* -EncodedCommand }" | iconv -f UTF-16LE -t UTF-8)" || return 1
    fi
    echo "$cmd" >>calls
    if [[ $mode != offline && $cmd =~ [\"\;][[:space:]]*= ]]; then echo ParserError; return 1; fi
    case "$mode" in
        offline) echo unreachable; return 255 ;;
        fail) if [[ $cmd == *-Activate* ]]; then printf '활성화 실패\r\n\r\n'; return 1; fi ;;
        late)
            if [[ $cmd == *-Activate* ]]; then
                read -r -t 10 _ <&3
            else
                mv sent.ps1 built.ps1
                echo changed >update-windows-runtime.ps1
            fi ;;
        slow) while [ ! -e release ]; do sleep .1; done ;;
    esac
}
run() {
    local -x mode="$1"
    : > calls
    _start_windows_leg
    if [ "$mode" = newer ]; then
        sleep 1
        [ "$(wc -l <calls)" -eq 1 ]
        kill -0 "$WINDOWS_LEG_PID"
    fi
    _start_windows_leg -Activate
    _finish_windows_leg >out
    cat out
}
export -f ssh run
quiet() { run "$1"; [ ! -s calls ] && [ ! -s out ]; }
quiet absent
echo 'win # alias' >config/deploy-windows-node.txt
DEPLOY_PEER_INVOCATION=1 quiet peer
DEPLOY_ALL_NODES=0 quiet local
DEPLOY_BUILT_SOURCE_SHA='' quiet unsigned
run offline
grep -q '^⚠ \[windows\].*unreachable' out
[ "$(wc -l <calls)" -eq 1 ]
run fail
grep -q "update failed: 활성화 실패$" out
[ "$(wc -l <calls)" -eq 2 ]
ln -s "$SCRIPT_DIR/lib" lib
cp "$SCRIPT_DIR/update-windows-runtime.ps1" .
export ADK_REL DEPLOY_BUILT_SOURCE_SHA
cat >deploy-release.sh <<'EOF'
set -euo pipefail
. ./lib/deploy_windows.sh
run late
echo "$WINDOWS_LEG_PID" >worker.pid
EOF
mkfifo resume
{
    SCRIPT_DIR="$ADK_REL" AGENTDESK_DEPLOY_WINDOWS_WAIT_SECS=1 bash deploy-release.sh 4>&1
    ps -ww -p "$(cat worker.pid)" -o command= | awk 'NF {print index($0, "deploy-release.sh")}' >matches
    echo resume >&3
} 3<>resume | cat
[ "$(wc -l <calls)" -eq 2 ] || { echo "FAIL: retry skipped after failed activation"; exit 1; }
grep -q "still updating" out
failed=0
grep -qx 0 matches || { echo "FAIL: remaining worker looks like deploy-release.sh"; failed=1; }
cmp built.ps1 sent.ps1 || { echo "FAIL: activation sent a different script"; failed=1; }
[ "$failed" = 0 ]
run recent; grep -q "skipped (recent successful update)" out
[ ! -s calls ]
advance=1 AGENTDESK_DEPLOY_WINDOWS_WAIT_SECS=1 run slow
grep -q 'still updating' out
[ "$(wc -l <calls)" -eq 1 ]
old="$(cat runtime/windows-generation)"
DEPLOY_BUILT_SOURCE_SHA="$(printf '%040d' 2)"
run newer
new="$(cat runtime/windows-generation)"
(( new > old ))
[ "$(grep -c -- "-Generation $new" calls)" -eq 2 ]
cmp sent.ps1 "$SCRIPT_DIR/update-windows-runtime.ps1"
grep -Fq 'while (!$cargo.WaitForExit(500)) { Assert-Current }' sent.ps1
grep -Fq 'taskkill.exe /F /T /PID $cargo.Id' sent.ps1
grep -q '^✓ \[windows\]' out
[ "$(wc -l <calls)" -eq 2 ]
grep -q -- "-Commit '$DEPLOY_BUILT_SOURCE_SHA'" calls
[[ "$(head -1 calls)" != *Activate* ]]
tail -1 calls | grep -q Activate
touch release
wait
[ "$(wc -l <calls)" -eq 2 ]
[ ! -e "runtime/windows-generation.$old.updated" ]
run recent; grep -q "skipped (recent successful update)" out
[ ! -s calls ]
advance=1 run schema
grep -q '^✓ \[windows\]' out
[ "$(wc -l <calls)" -eq 2 ]
echo 1 >"runtime/windows-generation.$(cat runtime/windows-generation).updated"
run expired
grep -q '^✓ \[windows\]' out
[ "$(wc -l <calls)" -eq 2 ]
order="$(grep -E '^(_stage_release_assets|DEPLOY_OK=1|_start_windows_leg.*|_finish_windows_leg)$' "$SCRIPT_DIR/deploy-release.sh" | paste -sd ' ' -)"
[ "$order" = "_stage_release_assets _start_windows_leg DEPLOY_OK=1 _start_windows_leg -Activate _finish_windows_leg" ]
echo "test_deploy_windows_leg: all assertions passed"
