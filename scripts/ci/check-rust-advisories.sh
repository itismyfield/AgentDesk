#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
config=.config/rust-advisories.toml

case "$*" in
  --pr)
    # The full-history PR checkout is GitHub's merge commit, with the base as
    # its first parent. Include manifests at any depth for future members.
    [[ "${GITHUB_EVENT_NAME:-}" == pull_request ]] || exit 0
    if git diff --quiet HEAD^1 HEAD -- ':(glob)**/Cargo.lock' ':(glob)**/Cargo.toml' \
        .cargo/config .cargo/config.toml rust-toolchain rust-toolchain.toml \
        "$config" scripts/ci/check-rust-advisories.sh .github/workflows/rust-advisories.yml; then
      echo "Rust advisory inputs unchanged"
      exit 0
    fi
    # If the comparison is unavailable, run the check as well.
    ;;
  '') ;;
  *)
    echo "Usage: $0 [--pr]" >&2
    exit 2
    ;;
esac

version=0.22.2
tool=cargo-deny
if [[ "$(cargo-deny --version 2>/dev/null)" != "cargo-deny $version" ]]; then
  # Both CI entry points use GitHub's x86_64 Ubuntu runner.
  archive="cargo-deny-$version-x86_64-unknown-linux-musl.tar.gz"
  sha256=9f831cfb5d03a5093c0810091a7bd3b5e4724a1288cbe5718d8ce8cef2590adf
  tool_dir=$(mktemp -d)
  trap 'rm -rf -- "$tool_dir"' EXIT
  curl --fail --silent --show-error --location --proto '=https' \
    --retry 2 --connect-timeout 10 --max-time 60 \
    "https://github.com/EmbarkStudios/cargo-deny/releases/download/$version/$archive" \
    --output "$tool_dir/$archive"
  (cd "$tool_dir" && printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check)
  tar -xzf "$tool_dir/$archive" -C "$tool_dir" "${archive%.tar.gz}/cargo-deny"
  tool="$tool_dir/${archive%.tar.gz}/cargo-deny"
fi

# The PR guards job inherits RUSTC_WRAPPER=sccache without installing sccache.
for manifest in Cargo.toml fuzz/Cargo.toml; do
  RUSTC_WRAPPER="" "$tool" --manifest-path "$manifest" --config "$config" --workspace --all-features --locked check --warn unmaintained advisories
done
