#!/usr/bin/env bash
set -euo pipefail

args=(dist --commit "$GITHUB_SHA" --version "$RELEASE_VERSION" --target "$RELEASE_TARGET")
if [ "$RUNNER_OS" = Linux ]; then
  sudo unshare --net -- bash -ec '
    ip link set lo up
    exec setpriv --reuid="$1" --regid="$2" --clear-groups --no-new-privs env -i \
      PATH=/usr/bin:/bin GITHUB_RUN_ID="$3" ADK_TEST_HC_BIN="$4/hc" \
      "$5" scripts/verify_release_candidate.py "${@:6}" --previous "$4/comparison"
  ' _ "$(id -u)" "$(id -g)" "$GITHUB_RUN_ID" "$RUNNER_TEMP" "$(command -v python)" "${args[@]}"
else
  python scripts/verify_release_candidate.py "${args[@]}"
fi
python scripts/verify_release_artifacts.py "${args[@]}" --profile release-fast --require-results
