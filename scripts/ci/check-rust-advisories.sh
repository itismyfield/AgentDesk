#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
config=.config/rust-advisories.toml

case "$*" in
  --pr)
    # The full-history PR checkout is GitHub's merge commit, with the base as
    # its first parent. Include manifests at any depth for future members.
    [[ "${GITHUB_EVENT_NAME:-}" == pull_request ]] || exit 0
    if git diff --quiet HEAD^1 HEAD -- Cargo.lock fuzz/Cargo.lock ':(glob)**/Cargo.toml' \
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

registry_manifest=$("${PYTHON:-python3}" - <<'PYTHON'
from pathlib import Path
import re
import tomllib

registry = "registry+https://github.com/rust-lang/crates.io-index"

def serenity(path):
    packages = [p for p in tomllib.loads(Path(path).read_text())["package"] if p["name"] == "serenity"]
    if len(packages) != 1:
        raise SystemExit(f"Expected one pinned Serenity package in {path}")
    return packages[0]

main = serenity("Cargo.lock")
if main.get("source") != registry:
    original = serenity("fuzz/Cargo.lock")
    if (not main.get("source", "").startswith("git+")
            or original.get("source") != registry
            or original["version"] != main["version"]
            or not re.fullmatch(r"[0-9a-f]{64}", original.get("checksum", ""))):
        raise SystemExit("Forked Serenity requires an identical locked registry version in fuzz/Cargo.lock")
    print("fuzz/Cargo.toml")
PYTHON
)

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
check_advisories() {
  RUSTC_WRAPPER="" "$tool" "$@" --config "$config" --workspace --all-features --locked check --warn unmaintained advisories
}
check_advisories
if [[ -n "$registry_manifest" ]]; then
  check_advisories --manifest-path "$registry_manifest"
fi
