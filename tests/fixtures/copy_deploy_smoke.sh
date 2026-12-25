#!/usr/bin/env bash
set -eu
source_dir="$(cd "$(dirname "$0")/../../scripts/e2e" && pwd)"
mkdir -p "$1/e2e"
cp "${2:-$source_dir/post_deploy_smoke.sh}" "$1/e2e/post_deploy_smoke.sh"
cp "$source_dir/post_deploy_smoke_log.sh" "$1/e2e/"
