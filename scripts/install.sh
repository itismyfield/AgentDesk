#!/usr/bin/env bash
# ──────────────────────────────────────────────────────────────────────────────
# install.sh — AgentDesk installer bootstrap
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash
#
# What it does on macOS:
#   1. Downloads the latest release from GitHub
#   2. Installs to ~/.adk/release/
#   3. Registers launchd service (auto-start on boot)
#   4. Starts the AgentDesk server
#   5. Opens the web dashboard for onboarding
#
# ──────────────────────────────────────────────────────────────────────────────
set +x
set -euo pipefail

REPO="${AGENTDESK_INSTALL_REPO:-itismyfield/AgentDesk}"
DEFAULT_INSTALL_DIR="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"
INSTALL_DIR="${AGENTDESK_INSTALL_DIR:-$DEFAULT_INSTALL_DIR}"
LAUNCHD_LABEL="${AGENTDESK_LAUNCHD_LABEL:-}"
INSTALL_PORT="${AGENTDESK_INSTALL_PORT:-}"
CODESIGN_IDENTITY="${AGENTDESK_CODESIGN_IDENTITY:-}"
unset DATABASE_URL_INPUT DATABASE_CONFIG
DATABASE_URL_INPUT="${AGENTDESK_INSTALL_DATABASE_URL:-}"
unset AGENTDESK_INSTALL_DATABASE_URL
DATABASE_CONFIG=""
CONFIG_PATH="$INSTALL_DIR/config/agentdesk.yaml"
INSTALL_SUPPORT_REF="ac6caada966ad87e6c9678eb357cfabe3861fc0c"
INSTALL_SUPPORT_HELPER_SHA256="44d2f07680e9b81a04228d79797dd5f14021cfa31c7d7ac8acc7e6990d777438"
INSTALL_SUPPORT_CONTRACT_SHA256="cf881aa244ae01ce4c450caedecba352fcf1047744a00bbad7657676a42eb0d0"
READINESS_TIMEOUT_SECONDS=60

# ── Colors ────────────────────────────────────────────────────────────────────
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

info()  { echo -e "${CYAN}▸${NC} $1"; }
ok()    { echo -e "${GREEN}✓${NC} $1"; }
warn()  { echo -e "${YELLOW}⚠${NC} $1"; }
fail()  { echo -e "${RED}✗${NC} $1"; exit 1; }

launchd_domain() {
  local uid domain
  uid="$(id -u 2>/dev/null)" || return 1
  for domain in "gui/$uid" "user/$uid"; do
    if launchctl print "$domain" >/dev/null 2>&1; then
      printf '%s\n' "$domain"
      return 0
    fi
  done
  printf 'gui/%s\n' "$uid"
}

normalize_install_dir() {
  local raw="$1" dir base
  case "$raw" in
    /*) ;;
    *) raw="$(pwd -P)/$raw" ;;
  esac
  dir="$(dirname "$raw")"
  base="$(basename "$raw")"
  mkdir -p "$dir"
  (cd "$dir" 2>/dev/null && printf '%s/%s\n' "$(pwd -P)" "$base") || printf '%s\n' "$raw"
}

install_root_is_default() {
  [ "$INSTALL_DIR" = "$DEFAULT_INSTALL_DIR" ]
}

default_launchd_label() {
  if install_root_is_default; then
    printf '%s\n' "com.agentdesk.release"
    return
  fi

  local base slug checksum
  base="$(basename "$INSTALL_DIR")"
  slug="$(
    printf '%s' "$base" \
      | tr '[:upper:]' '[:lower:]' \
      | tr -cs '[:alnum:]' '-' \
      | sed 's/^-//;s/-$//;s/--*/-/g'
  )"
  [ -n "$slug" ] || slug="sandbox"
  checksum="$(printf '%s' "$INSTALL_DIR" | cksum | awk '{print $1}')"
  printf 'com.agentdesk.release.%s.%s\n' "$slug" "$checksum"
}

default_install_port() {
  if install_root_is_default; then
    printf '%s\n' "$DEFAULT_PORT"
    return
  fi

  local checksum
  checksum="$(printf '%s' "$INSTALL_DIR" | cksum | awk '{print $1}')"
  printf '%s\n' "$((18000 + checksum % 20000))"
}

print_native_runtime_help() {
  local os="$1" archive="$2"
  local docs_url="https://github.com/$REPO#windows-and-linux-native-runtime"

  echo ""
  if [ -n "$archive" ]; then
    info "Release archive: $archive (verify it with checksums.txt from the same release)"
  else
    warn "No prebuilt release for $os/$ARCH. Build from source."
  fi
  if [ "$os" = windows ]; then
    cat <<EOF
Recommended path:
  1. Use the listed archive if available, or build from source
     cargo build --release
  2. Initialize the runtime
     .\\target\\release\\agentdesk.exe onboarding
  3. Start the server and run diagnostics
     .\\target\\release\\agentdesk.exe dcserver
     .\\target\\release\\agentdesk.exe doctor

Run agentdesk.exe guide onboarding for JSON input on stdin and optional NSSM registration.
Docs: $docs_url
EOF
  else
    echo "Docs: $docs_url"
  fi
}

sign_binary_with_fallback() {
  local target="$1" previous="$2" input="$3" identity="$CODESIGN_IDENTITY"
  local bundle_id="${AGENTDESK_BUNDLE_ID:-}" details old_id old_signer candidate_id candidate_signer

  if [ -f "$previous" ]; then
    [ -n "$bundle_id" ] || fail "Set AGENTDESK_BUNDLE_ID to the existing signing identifier before upgrading"
    [ -n "$identity" ] || fail "Set AGENTDESK_CODESIGN_IDENTITY explicitly before upgrading"
    codesign -v --strict "$previous" 2>/dev/null || fail "Cannot verify the installed binary's signing identity"
    details=$(codesign -dvv "$previous" 2>&1) || fail "Cannot read the installed binary's signing identity"
    old_id=$(printf '%s\n' "$details" | sed -n 's/^Identifier=//p')
    old_signer=$(printf '%s\n' "$details" | sed -n 's/^Authority=//p' | head -1)
    [ "$old_id" = "$bundle_id" ] || fail "AGENTDESK_BUNDLE_ID does not match the installed binary"
    if [ -n "$old_signer" ]; then
      [ "$old_signer" = "$identity" ] || fail "Set AGENTDESK_CODESIGN_IDENTITY to the installed signing identity"
    else
      grep -qxF 'Signature=adhoc' <<< "$details" ||
        fail "Cannot classify the installed binary's signature"
    fi
  fi
  if [ -n "$bundle_id" ] && ! [[ "$bundle_id" =~ ^[A-Za-z0-9][A-Za-z0-9.-]*$ ]]; then
    fail "Invalid AGENTDESK_BUNDLE_ID"
  fi

  details=$(codesign -dvv "$target" 2>&1) || details=""
  candidate_id=$(printf '%s\n' "$details" | sed -n 's/^Identifier=//p')
  candidate_signer=$(printf '%s\n' "$details" | sed -n 's/^Authority=//p' | head -1)
  if [[ "$candidate_id" =~ ^[A-Za-z0-9][A-Za-z0-9.-]*$ ]] &&
    { [ -z "$bundle_id" ] || [ "$candidate_id" = "$bundle_id" ]; }; then
    if [[ "$candidate_signer" == "Developer ID Application: "* ]] &&
      { [ -z "$identity" ] || [ "$identity" = "$candidate_signer" ]; } &&
      verify_installer_developer_signature "$target" "$candidate_id" "$details"; then
      return 0
    fi
    if [ -z "$candidate_signer" ] && { [ -z "$identity" ] || [ "$identity" = "-" ]; } &&
      grep -qxF 'Signature=adhoc' <<< "$details" &&
      codesign -v --strict "$target" 2>/dev/null; then
      return 0
    fi
  fi

  if [ -z "$identity" ]; then
    [ "$input" = "source" ] || fail "No compatible release signature; set AGENTDESK_CODESIGN_IDENTITY explicitly"
    identity="-"
  fi
  bundle_id="${bundle_id:-org.agentdesk.cli}"
  if [ "$identity" = "-" ]; then
    [ -z "$candidate_signer" ] || fail "Refusing to replace a certificate signature with ad-hoc signing"
    codesign -s - --identifier "$bundle_id" --force "$target" ||
      fail "Ad-hoc signing failed"
  else
    [[ "$identity" == "Developer ID Application: "* ]] ||
      fail "Set AGENTDESK_CODESIGN_IDENTITY to the exact Developer ID Application identity"
    codesign -s "$identity" --options runtime --identifier "$bundle_id" --force "$target" ||
      fail "Configured Developer ID signing failed"
  fi

  details=$(codesign -dvv "$target" 2>&1) || fail "Cannot read the new signature"
  candidate_id=$(printf '%s\n' "$details" | sed -n 's/^Identifier=//p')
  candidate_signer=$(printf '%s\n' "$details" | sed -n 's/^Authority=//p' | head -1)
  [ "$candidate_id" = "$bundle_id" ] || fail "New signature identifier does not match AGENTDESK_BUNDLE_ID"
  if [ "$identity" = "-" ]; then
    [ -z "$candidate_signer" ] && grep -qxF 'Signature=adhoc' <<< "$details" &&
      codesign -v --strict "$target" 2>/dev/null || fail "Ad-hoc signature verification failed"
  else
    [ "$candidate_signer" = "$identity" ] &&
      verify_installer_developer_signature "$target" "$bundle_id" "$details" ||
      fail "Developer ID signature verification failed"
  fi
}

verify_installer_developer_signature() {
  local target="$1" bundle_id="$2" details="$3"
  grep -Eq 'flags=0x[[:xdigit:]]+\(([^)]*,)?runtime[,)]' <<< "$details" &&
    codesign -v --strict -R "=identifier \"$bundle_id\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists" "$target" 2>/dev/null
}

agentdesk_supports_emit_launchd_label() {
  "$1" emit-launchd-plist --help 2>&1 | grep -q -- "--label"
}

INSTALL_STAGE=""
INSTALL_SCRATCH=""
BINARY_REPLACED=0
OLD_BINARY_PRESENT=0
OLD_BINARY_LOCKED=0
INSTALL_COMMITTED=0
INSTALL_SUPPORT_DIR=""

verify_install_support() {
  python3 -c '
import hashlib, pathlib, sys
root = pathlib.Path(sys.argv[1])
try:
    def digest(name):
        return hashlib.sha256((root / name).read_bytes()).hexdigest()

    valid = digest("install_runtime_assets.py") == sys.argv[2] and digest("runtime-assets.txt") == sys.argv[3]
except OSError:
    valid = False
sys.exit(0 if valid else 1)
' "$1" "$INSTALL_SUPPORT_HELPER_SHA256" "$INSTALL_SUPPORT_CONTRACT_SHA256"
}

prepare_install_support() {
  local installer="${BASH_SOURCE[0]:-}" local_support="" name
  INSTALL_SUPPORT_DIR="$INSTALL_SCRATCH/installer-support"
  mkdir -p "$INSTALL_SUPPORT_DIR"
  if [ -n "$installer" ]; then
    local_support=$(cd "$(dirname "$installer")" && pwd -P)
  fi
  if [ -n "$local_support" ] && verify_install_support "$local_support"; then
    cp "$local_support/install_runtime_assets.py" "$INSTALL_SUPPORT_DIR/"
    cp "$local_support/runtime-assets.txt" "$INSTALL_SUPPORT_DIR/"
  else
    for name in install_runtime_assets.py runtime-assets.txt; do
      curl -fSL --connect-timeout 10 --max-time 30 \
        "https://raw.githubusercontent.com/$REPO/$INSTALL_SUPPORT_REF/scripts/$name" \
        -o "$INSTALL_SUPPORT_DIR/$name" || fail "Cannot fetch installer support: $name"
    done
  fi
  verify_install_support "$INSTALL_SUPPORT_DIR" ||
    fail "Installer support checksum mismatch"
}

select_release_tag() {
  python3 - "$@" <<'PY_RELEASE'
import json
import re
import sys
from pathlib import Path

metadata, archive, status = sys.argv[1:]
try:
    release = json.loads(Path(metadata).read_text(encoding="utf-8"))
    if status == "404":
        sys.exit(0 if release["message"] == "Not Found" else 1)
    tag, assets = release["tag_name"], release["assets"]
    if (
        not isinstance(tag, str)
        or not re.fullmatch(r"v[0-9]+[.][0-9]+[.][0-9]+(?:[+][0-9A-Za-z-]+(?:[.][0-9A-Za-z-]+)*)?", tag)
        or not isinstance(assets, list)
        or release.get("draft") or release.get("prerelease")
    ):
        sys.exit(1)
    names = [asset["name"] for asset in assets]
    if any(not isinstance(name, str) or not name.strip() for name in names):
        sys.exit(1)
    if archive and (names.count(archive) != 1 or names.count("checksums.txt") != 1):
        sys.exit(f"Release must list exactly one {archive} and one checksums.txt")
    print(tag)
except (OSError, ValueError, KeyError, TypeError):
    sys.exit(1)
PY_RELEASE
}

release_archive_checksum() {
  python3 - "$@" <<'PY_CHECKSUM'
import re
import sys
from pathlib import Path

archive, checksums = sys.argv[1:]
try:
    expected = []
    rows = Path(checksums).read_text(encoding="ascii").removesuffix("\n").split("\n")
    for row in rows:
        entry = re.fullmatch(r"([0-9a-fA-F]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*)", row)
        if not entry:
            raise ValueError("Malformed checksums.txt")
        digest, name = entry.groups()
        if name == archive:
            expected.append(digest.lower())
    if len(expected) != 1:
        raise ValueError(f"Expected one checksum for {archive} in checksums.txt")
    print(expected[0])
except (OSError, ValueError) as error:
    sys.exit(str(error))
PY_CHECKSUM
}

verify_release_archive() {
  local archive="$1" expected actual
  expected=$(release_archive_checksum "${archive##*/}" "$2") || return 1
  if command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 < "$archive") || return 1
  elif command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum < "$archive") || return 1
  else
    fail "shasum or sha256sum is required to verify the release archive"
  fi
  if [ "${actual%% *}" != "$expected" ]; then
    printf 'Checksum mismatch for %s\n' "${archive##*/}" >&2
    return 1
  fi
}

render_database_config() {
  AGENTDESK_INSTALL_DATABASE_URL="$DATABASE_URL_INPUT" python3 -I -B - "${1:-yaml}" <<'PY_DATABASE'
import json
import os
import re
import sys
from urllib.parse import unquote, urlsplit

url = os.environ["AGENTDESK_INSTALL_DATABASE_URL"]
try:
    parts = urlsplit(url)
    port = 5432 if parts.port is None else parts.port
    fields = {"host": parts.hostname or "", "port": port}
    for key, value in (("dbname", parts.path[1:]), ("user", parts.username), ("password", parts.password)):
        fields[key] = unquote(value or "", errors="strict")
except ValueError:
    sys.exit(1)
if (
    parts.scheme not in ("postgres", "postgresql")
    or not url.isprintable()
    or "?" in url
    or "#" in url
    or "/" in parts.path[1:]
    or re.search(r"%(?![0-9A-Fa-f]{2})", url)
    or not port
    or not re.fullmatch(r"(?:[A-Za-z0-9._-]+|\[[0-9A-Fa-f:.]+\])(?::[0-9]+)?", parts.netloc.rpartition("@")[2])
    or not fields["dbname"]
    or not fields["user"]
    or not all(str(value).isprintable() for value in fields.values())
):
    sys.exit(1)
if not fields["password"]:
    del fields["password"]
if sys.argv[1] == "input":
    print(json.dumps({"diagnose": "database", "database": fields}))
    sys.exit(0)
if sys.argv[1] == "connect":
    import ctypes as c
    for key in list(os.environ):
        if key.startswith("PG"):
            del os.environ[key]
    fields.update(connect_timeout=5, passfile=os.devnull)
    for library in ("libpq.so.5", "libpq.5.dylib", "/opt/homebrew/opt/libpq/lib/libpq.5.dylib", "/usr/local/opt/libpq/lib/libpq.5.dylib"):
        try:
            pq = c.CDLL(library)
            break
        except OSError:
            continue
    else:
        sys.exit("Cannot verify PostgreSQL. Make libpq available or use agentdesk onboarding --input - with the database diagnostic.")
    array = c.c_char_p * (len(fields) + 1)
    pq.PQconnectdbParams.restype = c.c_void_p
    conn = c.c_void_p(pq.PQconnectdbParams(array(*(k.encode() for k in fields)), array(*(str(v).encode() for v in fields.values())), 0))
    if not conn:
        sys.exit(1)
    try:
        sys.exit(0 if pq.PQstatus(conn) == 0 else 1)
    finally:
        pq.PQfinish(conn)
lines = ["database:", "  enabled: true"]
lines += [f"  {key}: {json.dumps(value, ensure_ascii=False)}" for key, value in fields.items()]
sys.stdout.buffer.write("\n".join(lines).encode("utf-8"))
PY_DATABASE
}

database_guidance() {
  fail "${1:-Could not verify the PostgreSQL connection.} Check the service, host, port, database and user. For an existing database set AGENTDESK_INSTALL_DATABASE_URL to postgres://user:password@host:port/dbname without options (percent-encode special characters). Otherwise manually prepare a dedicated local PostgreSQL service, role and database first. For existing installations check the saved database settings. Unset DATABASE_URL before checking. Re-run --diagnose."
}

check_database() {
  local binary="$1" input='{"diagnose":"database"}'
  if [ ! -f "$CONFIG_PATH" ]; then
    input=$(render_database_config input) || database_guidance
  fi
  local response rc=0 reason
  response=$(unset AGENTDESK_CONFIG
    AGENTDESK_ROOT_DIR="$INSTALL_DIR" "$binary" onboarding --input - <<< "$input" 2>/dev/null) || rc=$?
  reason=$(python3 -I -B -c '
import json, sys
try:
    result = json.load(sys.stdin)
except ValueError:
    result = {}
if not isinstance(result, dict):
    result = {}
field = result.get("field")
if field == "input":
    print("unsupported")
elif field == "database":
    if result.get("state") == "ready":
        print("ready")
    else:
        action = str(result.get("action"))
        for reason in ("Authentication failed", "Database does not exist", "Connection refused",
                       "Connection timed out", "Database schema is newer than this binary", "Connection failed",
                       "Unset DATABASE_URL"):
            if action.startswith(reason):
                print(reason + ".")
                break
        else:
            print("Check the PostgreSQL settings.")
' <<< "$response")
  case "$reason" in
    ready) [ "$rc" = 0 ] && return 0 ;;
    unsupported) fail "This AgentDesk binary rejected the database diagnostic. Update AgentDesk and re-run --diagnose." ;;
    "") ;;
    *) database_guidance "$reason" ;;
  esac
  fail "Cannot verify PostgreSQL with this binary. Check the installation, update AgentDesk and re-run --diagnose."
}

finish_install() {
  local status="$?" target="$INSTALL_DIR/bin/agentdesk"
  trap - EXIT
  if [ "$INSTALL_COMMITTED" = 0 ] && [ -n "$INSTALL_STAGE" ]; then
    if [ "$OLD_BINARY_PRESENT" = 1 ]; then
      if [ "$BINARY_REPLACED" = 1 ] && [ ! -f "$INSTALL_STAGE/agentdesk" ]; then
        [ ! -f "$target" ] || chflags nouchg "$target" || status=1
        if ! rm -f "$target.source.json" || ! mv -f "$INSTALL_STAGE/previous" "$target"; then
          [ ! -f "$target" ] || chflags uchg "$target"
          [ "$OLD_BINARY_LOCKED" = 0 ] || chflags uchg "$INSTALL_STAGE/previous"
          warn "Binary recovery failed; previous binary retained at $INSTALL_STAGE/previous"
          exit 1
        fi
        if [ -f "$INSTALL_STAGE/previous.source.json" ]; then
          mv -f "$INSTALL_STAGE/previous.source.json" "$target.source.json" || status=1
        fi
      fi
      if [ "$OLD_BINARY_LOCKED" = 1 ]; then
        chflags uchg "$target" || status=1
      fi
    elif [ "$BINARY_REPLACED" = 1 ] && [ -f "$target" ]; then
      chflags uchg "$target" || status=1
      warn "Installed binary retained after incomplete setup: $target"
    fi
  fi
  if [ -n "$INSTALL_STAGE" ]; then
    # Only installer-created staging files are removed.
    rm -f "$INSTALL_STAGE/agentdesk" "$INSTALL_STAGE/agentdesk.source.json" \
      "$INSTALL_STAGE/previous" "$INSTALL_STAGE/previous.source.json" || status=1
    rmdir "$INSTALL_STAGE" || status=1
  fi
  if [ -n "$INSTALL_SCRATCH" ]; then
    cd /
    rm -r "$INSTALL_SCRATCH" || status=1
  fi
  exit "$status"
}

# The installer is also run standalone. Bind a verified archive record to the
# signed copy without executing code from that archive.
install_source_record() {
  python3 - "$@" <<'PY_RECORD'
import hashlib
import json
import sys
from pathlib import Path

operation, binary, record = sys.argv[1:]
binary = Path(binary)
digest = hashlib.sha256()
with binary.open("rb") as stream:
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
sha256 = digest.hexdigest()
if operation == "read":
    try:
        path = Path(record)
        if path.is_symlink() or not path.is_file():
            sys.exit(0)
        with path.open("rb") as stream:
            raw = stream.read(4097)
        data = json.loads(raw)
        if len(raw) <= 4096 and isinstance(data, dict) and data.get("sha256") == sha256:
            print(json.dumps(data))
    except (OSError, ValueError):
        pass
else:
    data = json.loads(record)
    data["sha256"] = sha256
    binary.with_name(binary.name + ".source.json").write_text(json.dumps(data) + "\n")
PY_RECORD
}

load_install_settings() {
  read -r DEFAULT_PORT DEFAULT_HOST DEFAULT_LOOPBACK < <(python3 -I -B - "$1/defaults.json" <<'PY_DEFAULTS'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
defaults = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}
loopback = defaults.get("loopback") or "127.0.0.1"
host = defaults.get("host") or "127.0.0.1"
print(defaults.get("port") or 8791, loopback if host == "0.0.0.0" else host, loopback)
PY_DEFAULTS
  )
  if [ -f "$CONFIG_PATH" ]; then
    command -v ruby >/dev/null || fail "Ruby is required to read the saved server settings."
    INSTALL_PORT=$(ruby -ryaml -e '
      config = YAML.safe_load(File.read(ARGV[0]), aliases: true)
      port = config.is_a?(Hash) && config.dig("server", "port")
      puts Integer(port || ARGV[1])
    ' "$CONFIG_PATH" "$DEFAULT_PORT" 2>/dev/null) || fail "Cannot read server.port from $CONFIG_PATH"
  fi
}

install_runtime() {
  local source="$1" binary="$2" target="$INSTALL_DIR/bin/agentdesk" flags witness=""
  local source_record="$2.source.json" input="${3:-release}"
  load_install_settings "$source"
  mkdir -p "$INSTALL_DIR"/{bin,config,data,logs}
  INSTALL_STAGE=$(mktemp -d "$INSTALL_DIR/bin/.agentdesk-install.XXXXXX")
  if [ -L "$target" ] || { [ -e "$target" ] && [ ! -f "$target" ]; }; then
    fail "Existing agentdesk binary is not a regular file"
  fi
  cp "$binary" "$INSTALL_STAGE/agentdesk"
  chmod +x "$INSTALL_STAGE/agentdesk"
  if [ -f "$source_record" ]; then
    witness=$(install_source_record read "$INSTALL_STAGE/agentdesk" "$source_record")
  fi
  sign_binary_with_fallback "$INSTALL_STAGE/agentdesk" "$target" "$input"
  if [ -n "$witness" ]; then
    install_source_record write "$INSTALL_STAGE/agentdesk" "$witness"
  fi
  "$INSTALL_STAGE/agentdesk" --version
  check_database "$INSTALL_STAGE/agentdesk"
  python3 "$INSTALL_SUPPORT_DIR/install_runtime_assets.py" "$source" "$INSTALL_DIR" \
    --contract "$INSTALL_SUPPORT_DIR/runtime-assets.txt"
  if [ -d "$source/dashboard/dist" ]; then
    mkdir -p "$INSTALL_DIR/dashboard/dist"
    cp -R "$source/dashboard/dist/." "$INSTALL_DIR/dashboard/dist/"
  fi
  if [ -f "$target" ]; then
    flags=$(stat -f '%Sf' "$target")
    case ",$flags," in *,uchg,*) OLD_BINARY_LOCKED=1 ;; esac
    cp -p "$target" "$INSTALL_STAGE/previous"
    if [ -f "$target.source.json" ]; then
      cp -p "$target.source.json" "$INSTALL_STAGE/previous.source.json"
    fi
    chflags nouchg "$INSTALL_STAGE/previous"
    OLD_BINARY_PRESENT=1
    chflags nouchg "$target"
  fi
  # Rename replaces the directory entry atomically; the saved binary remains available for rollback.
  rm -f "$target.source.json"
  BINARY_REPLACED=1
  mv -f "$INSTALL_STAGE/agentdesk" "$target"
  if [ -f "$INSTALL_STAGE/agentdesk.source.json" ]; then
    mv -f "$INSTALL_STAGE/agentdesk.source.json" "$target.source.json"
  fi
  chflags uchg "$target"
}

read_boot_incarnation() {
  local response timeout="${1:-5}"
  [ "$timeout" -gt 0 ] || return 1
  response=$(curl -sS --max-time "$timeout" \
    -H "Origin: http://${DEFAULT_LOOPBACK}:$INSTALL_PORT" \
    "http://${DEFAULT_LOOPBACK}:$INSTALL_PORT/api/health/detail") || return 1
  python3 -c '
import json, sys
value = json.load(sys.stdin).get("boot_incarnation")
if not isinstance(value, str) or not value:
    sys.exit(1)
print(value)
' <<< "$response"
}

wait_for_new_boot() {
  local deadline=$((SECONDS + READINESS_TIMEOUT_SECONDS)) current after remaining
  while [ "$SECONDS" -lt "$deadline" ]; do
    remaining=$((deadline - SECONDS))
    if current=$(read_boot_incarnation "$remaining" 2>/dev/null) \
      && [ "$current" != "$PREVIOUS_BOOT_INCARNATION" ]; then
        remaining=$((deadline - SECONDS))
        if [ "$remaining" -gt 0 ] && after=$(read_boot_incarnation "$remaining" 2>/dev/null) \
          && [ "$current" = "$after" ] && [ "$SECONDS" -lt "$deadline" ]; then
          return 0
        fi
    fi
    [ "$SECONDS" -ge "$deadline" ] || sleep 1
  done
  return 1
}

emit_launchd_plist() {
  local agentdesk_bin="$1" plist_path="$2"
  if [ "$LAUNCHD_LABEL" = "com.agentdesk.release" ]; then
    "$agentdesk_bin" emit-launchd-plist \
      --flavor release \
      --home "$HOME" \
      --root-dir "$INSTALL_DIR" \
      --agentdesk-bin "$agentdesk_bin" \
      --output "$plist_path"
    return
  fi

  if ! agentdesk_supports_emit_launchd_label "$agentdesk_bin"; then
    fail "Installed agentdesk binary does not support custom launchd labels; use the default install root or install a newer AgentDesk build."
  fi

  "$agentdesk_bin" emit-launchd-plist \
    --flavor release \
    --label "$LAUNCHD_LABEL" \
    --home "$HOME" \
    --root-dir "$INSTALL_DIR" \
    --agentdesk-bin "$agentdesk_bin" \
    --output "$plist_path"
}

# ── Detect OS and arch ────────────────────────────────────────────────────────
RAW_OS=$(uname -s | tr '[:upper:]' '[:lower:]')
case "$RAW_OS" in
  darwin) OS="darwin" ;;
  linux) OS="linux" ;;
  msys*|mingw*|cygwin*) OS="windows" ;;
  *) fail "Unsupported operating system: $RAW_OS" ;;
esac

ARCH=$(uname -m)
if [ "$ARCH" = "arm64" ]; then
  ARCH="aarch64"
fi
case "$OS:$ARCH" in
  darwin:aarch64) ARCHIVE="agentdesk-darwin-aarch64.tar.gz" ;;
  linux:x86_64)  ARCHIVE="agentdesk-linux-x86_64.tar.gz" ;;
  windows:x86_64) ARCHIVE="agentdesk-windows-x86_64.zip" ;;
  *) ARCHIVE="" ;;
esac

if [ "$OS" = windows ] || { [ "$OS" = linux ] && [ -z "$ARCHIVE" ]; }; then
  print_native_runtime_help "$OS" "$ARCHIVE"
  fail "Use the native runtime instructions above."
fi

if [ ! -f "$CONFIG_PATH" ] && [ -f "$INSTALL_DIR/agentdesk.yaml" ]; then
  fail "Move the root-level config to $CONFIG_PATH before installing."
fi

echo ""
echo -e "${BOLD}═══ AgentDesk Installer ═══${NC}"
echo ""

# ── Check dependencies ────────────────────────────────────────────────────────
if [ "${1:-}" != --diagnose ] && ! command -v curl &>/dev/null; then
  fail "curl is required but not found"
fi
if ! command -v python3 &>/dev/null; then
  fail "python3 is required for runtime asset installation"
fi

if [ -f "$CONFIG_PATH" ]; then
  info "Using the saved PostgreSQL settings. Install URL ignored."
elif [ "$OS" = darwin ] || [ "${1:-}" = --diagnose ]; then
  DATABASE_CONFIG=$(render_database_config) || database_guidance
fi
if [ "${1:-}" = --diagnose ]; then
  if [ -x "$INSTALL_DIR/bin/agentdesk" ]; then
    check_database "$INSTALL_DIR/bin/agentdesk"
  elif [ -x "$INSTALL_DIR/agentdesk" ]; then
    check_database "$INSTALL_DIR/agentdesk"
  elif [ -f "$CONFIG_PATH" ]; then
    fail "Cannot verify saved PostgreSQL settings without the installed binary. Run agentdesk onboarding --input - with the database diagnostic."
  else
    render_database_config connect || database_guidance
  fi
  ok "PostgreSQL connection verified. Next check AI installation and sign-in in setup."
  exit 0
fi

INSTALL_DIR="$(normalize_install_dir "$INSTALL_DIR")"
trap finish_install EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
if [ "$OS" = darwin ]; then
  DEFAULT_INSTALL_DIR="$(normalize_install_dir "$DEFAULT_INSTALL_DIR")"
  CONFIG_PATH="$INSTALL_DIR/config/agentdesk.yaml"
  LAUNCHD_LABEL="${LAUNCHD_LABEL:-$(default_launchd_label)}"
  INSTALL_SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-install.XXXXXX")
  prepare_install_support
else
  umask 077
  INSTALL_SCRATCH=$(mktemp -d "$(dirname "$INSTALL_DIR")/agentdesk-install.XXXXXX")
fi

# ── Download latest release ───────────────────────────────────────────────────
info "Checking latest release..."
LATEST_JSON="$INSTALL_SCRATCH/latest-release.json"
if ! LATEST_STATUS=$(curl -sSL --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 30 \
  -o "$LATEST_JSON" -w '%{http_code}' "https://api.github.com/repos/$REPO/releases/latest"); then
  fail "Cannot query latest GitHub release"
fi
case "$LATEST_STATUS" in
  200|404)
    LATEST_TAG=$(select_release_tag "$LATEST_JSON" "$ARCHIVE" "$LATEST_STATUS") ||
      fail "Invalid latest release metadata"
    ;;
  *) fail "GitHub release lookup failed (HTTP $LATEST_STATUS)" ;;
esac

if [ -z "$ARCHIVE" ] || [ -z "$LATEST_TAG" ]; then
  if [ "$OS" = linux ]; then
    fail "No stable release found. See https://github.com/$REPO#build-from-source"
  fi
  if [ -z "$ARCHIVE" ]; then
    warn "No prebuilt release for $OS/$ARCH. Falling back to source build..."
  else
    warn "No GitHub release found. Falling back to source build..."
  fi
  SOURCE_REF="refs/heads/main"
  if [ -n "$LATEST_TAG" ]; then
    SOURCE_REF="refs/tags/$LATEST_TAG"
  fi

  if ! command -v cargo &>/dev/null; then
    echo ""
    echo -e "${YELLOW}Rust toolchain required for source build:${NC}"
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    echo ""
    fail "Install Rust first, then re-run this script"
  fi

  if ! command -v git &>/dev/null; then
    fail "git is required for source build"
  fi

  TMPDIR_BUILD="$INSTALL_SCRATCH/source"
  info "Fetching $SOURCE_REF for a source build..."
  git init --quiet "$TMPDIR_BUILD"
  git -C "$TMPDIR_BUILD" fetch --quiet --depth 1 --no-tags "https://github.com/$REPO.git" "$SOURCE_REF" ||
    fail "Cannot fetch source ref: $SOURCE_REF"
  git -C "$TMPDIR_BUILD" checkout --quiet --detach FETCH_HEAD

  info "Building from source (this may take a few minutes)..."
  cd "$TMPDIR_BUILD"
  # #2301 follow-up: opt into sccache if installed so the bootstrap build
  # doesn't pay the ~5–10 min cold-cache cost on every install. The
  # repo's `.cargo/config.toml` deliberately sets `rustc-wrapper = ""`
  # (so bare `cargo` works without sccache installed), so we must export
  # the env explicitly when the helper is available. Safe to skip when
  # sccache is missing — `setup_sccache_env` returns non-zero and the
  # `if` guard falls through.
  if [ -f "$TMPDIR_BUILD/scripts/_defaults.sh" ]; then
    # shellcheck disable=SC1091
    . "$TMPDIR_BUILD/scripts/_defaults.sh"
    if command -v setup_sccache_env >/dev/null 2>&1; then
      setup_sccache_env >/dev/null 2>&1 || true
    fi
  fi
  cargo build --locked --release 2>&1 | tail -3

  # A source install must include the dashboard. Fail closed when the checked-in
  # Node/lockfile contract cannot be satisfied instead of reporting success
  # with no dashboard/dist.
  if [ -d "dashboard" ]; then
    info "Building dashboard..."
    bash scripts/check-dashboard-toolchain.sh "$PWD"
    bash scripts/install-dashboard-dependencies.sh "$PWD/dashboard"
    (cd dashboard && npm run lint && npm run build)
    if [ ! -f "dashboard/dist/index.html" ]; then
      fail "Dashboard build completed without dashboard/dist/index.html"
    fi
  fi

  install_runtime "$TMPDIR_BUILD" "$TMPDIR_BUILD/target/release/agentdesk" source
  cd /
  ok "Built and installed from source"
else
  if ! command -v tar &>/dev/null; then
    fail "tar is required but not found"
  fi
  ARTIFACT="${ARCHIVE%.tar.gz}"
  RELEASE_URL="https://github.com/$REPO/releases/download/$LATEST_TAG"
  DOWNLOAD_URL="$RELEASE_URL/$ARCHIVE"
  info "Downloading $LATEST_TAG..."

  if ! curl -fSL --proto '=https' --proto-redir '=https' "$DOWNLOAD_URL" -o "$INSTALL_SCRATCH/$ARCHIVE"; then
    fail "Download failed. URL: $DOWNLOAD_URL"
  fi
  if ! curl -fSL --proto '=https' --proto-redir '=https' "$RELEASE_URL/checksums.txt" -o "$INSTALL_SCRATCH/checksums.txt"; then
    fail "Checksum download failed. URL: $RELEASE_URL/checksums.txt"
  fi
  verify_release_archive "$INSTALL_SCRATCH/$ARCHIVE" "$INSTALL_SCRATCH/checksums.txt" ||
    fail "Release archive verification failed"

  info "Extracting..."
  cd "$INSTALL_SCRATCH"
  tar xzf "$ARCHIVE"

  if [ "$OS" = linux ]; then
    "$INSTALL_SCRATCH/$ARTIFACT/agentdesk" --version
    mv -T -- "$INSTALL_SCRATCH/$ARTIFACT" "$INSTALL_DIR" ||
      fail "Choose an empty directory with AGENTDESK_INSTALL_DIR."
    ok "Installed $LATEST_TAG in $INSTALL_DIR"
    printf 'cd %q && export AGENTDESK_ROOT_DIR="$PWD"\n' "$INSTALL_DIR"
    echo "./agentdesk guide onboarding"
    exit 0
  fi
  install_runtime "$INSTALL_SCRATCH/$ARTIFACT" "$INSTALL_SCRATCH/$ARTIFACT/agentdesk"
  cd /
  ok "Installed $LATEST_TAG"
fi

# ── Code signing (macOS) ──────────────────────────────────────────────────────
if [ "$OS" = "darwin" ]; then
  # Register with firewall
  FW=/usr/libexec/ApplicationFirewall/socketfilterfw
  if [ -f "$FW" ]; then
    sudo "$FW" --add "$INSTALL_DIR/bin/agentdesk" 2>/dev/null || true
  fi
fi

if [ ! -f "$CONFIG_PATH" ]; then
  INSTALL_PORT="${INSTALL_PORT:-$(default_install_port)}"
  mkdir -p "$(dirname "$CONFIG_PATH")"
  (
    umask 077
    cat > "$CONFIG_PATH" << YAML
# AgentDesk Configuration
# Edit this file to add Discord bot tokens and customize settings.
# Run the web onboarding wizard for guided setup: http://${DEFAULT_LOOPBACK}:${INSTALL_PORT}

server:
  port: ${INSTALL_PORT}
  host: "${DEFAULT_HOST}"

discord:
  bots: {}

memory:
  backend: auto

${DATABASE_CONFIG}
YAML
  )
  ok "Created default config: $CONFIG_PATH"
else
  ok "Using existing config: $CONFIG_PATH"
fi

# ── Register launchd service ──────────────────────────────────────────────────
info "Setting up launchd service..."

PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_PATH="$PLIST_DIR/$LAUNCHD_LABEL.plist"
mkdir -p "$PLIST_DIR"
emit_launchd_plist "$INSTALL_DIR/bin/agentdesk" "$PLIST_PATH"

ok "Launchd plist: $PLIST_PATH"

# ── Start dcserver ────────────────────────────────────────────────────────────
info "Starting AgentDesk..."
LAUNCHD_DOMAIN="$(launchd_domain)"
PREVIOUS_BOOT_INCARNATION=$(read_boot_incarnation 2>/dev/null || true)

# Stop existing instance if running
launchctl bootout "$LAUNCHD_DOMAIN/$LAUNCHD_LABEL" 2>/dev/null || true
sleep 1

# Remove quarantine flag if present
xattr -d com.apple.quarantine "$PLIST_PATH" 2>/dev/null || true

# Start
if ! launchctl bootstrap "$LAUNCHD_DOMAIN" "$PLIST_PATH" 2>/dev/null; then
  fail "launchd bootstrap failed. Check logs: $INSTALL_DIR/logs/"
fi

wait_for_new_boot || fail "Could not verify a new AgentDesk process within ${READINESS_TIMEOUT_SECONDS}s. Check the database settings in $CONFIG_PATH and logs: $INSTALL_DIR/logs/"
ok "AgentDesk API is ready on port $INSTALL_PORT"
INSTALL_COMMITTED=1

# ── Open browser ──────────────────────────────────────────────────────────────
DASHBOARD_URL="http://${DEFAULT_LOOPBACK}:$INSTALL_PORT"

echo ""
echo -e "${BOLD}═══ Installation Complete ═══${NC}"
echo ""
echo -e "  Dashboard:  ${CYAN}$DASHBOARD_URL${NC}"
echo -e "  Config:     $CONFIG_PATH"
echo -e "  Logs:       $INSTALL_DIR/logs/"
echo -e "  Data:       $INSTALL_DIR/data/"
echo ""

# Auto-open browser
if command -v open &>/dev/null; then
  info "Opening dashboard in browser..."
  open "$DASHBOARD_URL"
fi

echo -e "${GREEN}${BOLD}Complete the setup in the web onboarding wizard.${NC}"
echo ""
