#!/usr/bin/env bash
set -euo pipefail

export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cargo test -p agentdesk --test e2e --no-run
debug="${CARGO_TARGET_DIR:-target}/debug"
mapfile -t tests < <(find "$debug/deps" -maxdepth 1 -type f -executable -name 'e2e-*')
[[ ${#tests[@]} == 1 ]]
out="$RUNNER_TEMP/fake-e2e-bin"
install -Dm700 "${tests[0]}" "$out/e2e"
time cargo build -p agentdesk --bin agentdesk
install -m700 "$debug/agentdesk" "$out/agentdesk"
