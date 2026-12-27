#!/usr/bin/env bash
set -euo pipefail
# CI's exact selected IDs run the same real server fixture on PR, main and nightly workers.
[[ "$#" -gt 0 ]]
expected=10efdba04b80f46be9c13a68fc28f9293084456f778f60c49f1ed0e4e6eedbee
if [[ -n "${ADK_TEST_HC_BIN:-}" ]]; then
  fixture_bin="$ADK_TEST_HC_BIN"
else
  : "${RUNNER_TEMP:?CI fixture directory required}"
  fixture_dir="$RUNNER_TEMP/missing-marker-hc"
  mkdir -p "$fixture_dir"
  chmod 700 "$fixture_dir"
  fixture_bin="$fixture_dir/hc-0.1.23"
  exec 9>"$fixture_dir/install.lock"
  flock 9
  if [[ ! -f "$fixture_bin" ]]; then
    download=$(mktemp "$fixture_dir/download.XXXXXX")
    trap '[[ -z ${download:-} ]] || unlink "$download"' EXIT
    curl --fail --location --retry 3 --silent --show-error --output "$download" https://releases.herdr.dev/core/0.1.23/herdr-core-linux-x86_64.tar.gz
    echo "c2779a183d8dae5183e08a3492b7fcb24e95d5da26386428365a884a9c02066d  $download" | sha256sum --check
    tar -xzOf "$download" herdr-core > "$download.bin"
    unlink "$download"
    download="$download.bin"
    chmod 700 "$download"
    mv "$download" "$fixture_bin"
    download=""
  fi
  flock -u 9
  exec 9>&-
fi
echo "$expected  $fixture_bin" | sha256sum --check
export ADK_TEST_HC_BIN="$fixture_bin"
exec "$@"
