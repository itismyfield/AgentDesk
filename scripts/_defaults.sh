#!/usr/bin/env bash
# ── Shared defaults loader ──────────────────────────────────────────────────
# Sources port/host from the project-root defaults.json (single source of truth).
# Intended to be sourced by other scripts: . "$SCRIPT_DIR/_defaults.sh"

_DEFAULTS_JSON="${_DEFAULTS_JSON:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/defaults.json}"

_read_default() {
  # Simple JSON value reader — no jq required.
  # Usage: _read_default key fallback
  local key="$1" fallback="$2"
  if [ -f "$_DEFAULTS_JSON" ]; then
    local val
    val=$(sed -n "s/.*\"$key\"[[:space:]]*:[[:space:]]*\"\{0,1\}\([^,\"]*\)\"\{0,1\}.*/\1/p" "$_DEFAULTS_JSON" | head -1)
    [ -n "$val" ] && echo "$val" && return
  fi
  echo "$fallback"
}

ADK_DEFAULT_PORT=$(_read_default port 8791)
ADK_DEFAULT_HOST=$(_read_default host "0.0.0.0")
ADK_DEFAULT_LOOPBACK=$(_read_default loopback "127.0.0.1")
export ADK_DEFAULT_PORT ADK_DEFAULT_HOST ADK_DEFAULT_LOOPBACK

setup_sccache_env() {
  local homebrew_bin="/opt/homebrew/bin"
  local sccache_bin=""

  case ":${PATH:-}:" in
    *":$homebrew_bin:"*) ;;
    *)
      if [ -x "$homebrew_bin/sccache" ]; then
        export PATH="$homebrew_bin:${PATH:-}"
      fi
      ;;
  esac

  if command -v sccache >/dev/null 2>&1; then
    sccache_bin="$(command -v sccache)"
  else
    return 1
  fi

  export SCCACHE_DIR="${SCCACHE_DIR:-$HOME/.cache/sccache}"
  export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-15G}"
  export SCCACHE_IDLE_TIMEOUT="${SCCACHE_IDLE_TIMEOUT:-0}"
  export RUSTC_WRAPPER="$sccache_bin"
  mkdir -p "$SCCACHE_DIR"
}

_trim_whitespace() {
  local value="$1"
  value="${value#"${value%%[![:space:]]*}"}"
  value="${value%"${value##*[![:space:]]}"}"
  printf '%s' "$value"
}

_parse_launchd_env_line() {
  local line="$1"
  local key value first last

  line="${line//$'\r'/}"
  line=$(_trim_whitespace "$line")
  [ -n "$line" ] || return 1

  case "$line" in
    \#*) return 1 ;;
  esac

  if [[ "$line" == export[[:space:]]* ]]; then
    line="${line#export }"
    line=$(_trim_whitespace "$line")
  fi

  [[ "$line" == *=* ]] || return 1

  key="${line%%=*}"
  value="${line#*=}"
  key=$(_trim_whitespace "$key")
  value=$(_trim_whitespace "$value")

  [ -n "$key" ] || return 1
  [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || return 1

  if [ "${#value}" -ge 2 ]; then
    first="${value:0:1}"
    last="${value: -1}"
    if { [ "$first" = '"' ] && [ "$last" = '"' ]; } || { [ "$first" = "'" ] && [ "$last" = "'" ]; }; then
      value="${value:1:${#value}-2}"
    fi
  fi

  printf '%s\t%s\n' "$key" "$value"
}

_plistbuddy_escape_string() {
  local value="$1"
  value="${value//\\/\\\\}"
  value="${value//\"/\\\"}"
  printf '%s' "$value"
}

sync_launchd_plist_environment_from_file() {
  local plist_path="$1"
  local env_file="$2"
  local plistbuddy="/usr/libexec/PlistBuddy"
  local raw_line parsed key value escaped_value

  [ -f "$plist_path" ] || return 0
  [ -f "$env_file" ] || return 0
  [ -x "$plistbuddy" ] || return 0

  "$plistbuddy" -c "Print :EnvironmentVariables" "$plist_path" >/dev/null 2>&1 \
    || "$plistbuddy" -c "Add :EnvironmentVariables dict" "$plist_path" >/dev/null

  while IFS= read -r raw_line || [ -n "$raw_line" ]; do
    parsed=$(_parse_launchd_env_line "$raw_line") || continue
    key="${parsed%%$'\t'*}"
    value="${parsed#*$'\t'}"
    escaped_value=$(_plistbuddy_escape_string "$value")
    "$plistbuddy" -c "Delete :EnvironmentVariables:$key" "$plist_path" >/dev/null 2>&1 || true
    "$plistbuddy" -c "Add :EnvironmentVariables:$key string \"$escaped_value\"" "$plist_path" >/dev/null
  done < "$env_file"
}

_apply_launchd_env_file_to_shell() {
  local env_file="$1"
  local raw_line parsed key value

  [ -f "$env_file" ] || return 0

  while IFS= read -r raw_line || [ -n "$raw_line" ]; do
    parsed=$(_parse_launchd_env_line "$raw_line") || continue
    key="${parsed%%$'\t'*}"
    value="${parsed#*$'\t'}"
    export "$key=$value"
  done < "$env_file"
}

_launchd_domain() {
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

_launchd_service_target() {
  local label="$1"
  local domain
  domain="$(_launchd_domain)" || return 1
  printf '%s/%s\n' "$domain" "$label"
}

_launchd_job_state() {
  local label="$1"
  local target output state
  target="$(_launchd_service_target "$label")" || return 0
  if ! output="$(launchctl print "$target" 2>/dev/null)"; then
    # `launchctl print` exits non-zero when the job is unloaded. Treat that
    # state as stopped explicitly; returning an empty string makes restart
    # drain callers wait for an acknowledgement that no process can publish.
    printf '%s\n' "not running"
    return 0
  fi
  state="$(printf '%s\n' "$output" \
    | sed -n 's/^[[:space:]]*state = //p' \
    | head -n 1)"
  printf '%s\n' "${state:-unknown}"
}

_kickstart_launchd_job_if_needed() {
  local label="$1"
  local state
  state=$(_launchd_job_state "$label")
  if [ "$state" = "not running" ]; then
    echo "  ▸ launchd reports $label not running — kickstart"
    launchctl kickstart -k "$(_launchd_service_target "$label")" >/dev/null 2>&1 || true
    return 0
  fi
  return 1
}

_health_json_has_jq() {
  command -v jq >/dev/null 2>&1
}

_health_json_compact() {
  printf '%s' "$1" | tr -d '\n'
}

_health_json_get_string_field() {
  local health_json="$1"
  local key="$2"
  local match

  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -r ".$key // empty" 2>/dev/null
    return
  fi

  # #4348 review finding #2: match the TOP-LEVEL field only (jq's `.key` is
  # top-level), so a nested `"status":"..."` cannot shadow the root value.
  match=$(
    _health_json_top_level_compact "$health_json" \
      | grep -Eo "\"$key\"[[:space:]]*:[[:space:]]*\"[^\"]*\"" \
      | head -n 1 \
      || true
  )
  [ -n "$match" ] || return 0
  printf '%s' "$match" | sed -E 's/^[^:]*:[[:space:]]*"//; s/"$//'
}

_health_json_get_string_array_csv() {
  # Joins a top-level string array with commas after reading every element whole: an element
  # holding a comma or control character, or an unparseable array, yields nothing at all.
  local health_json="$1"
  local key="$2"
  local raw

  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -r --arg key "$key" '
      (.[$key] // []) as $a
      | if ($a | type) == "array"
          and all($a[]; type == "string" and all(explode[]; . >= 32 and . != 44))
        then $a | join(",") else "" end' 2>/dev/null
    return
  fi

  # #4348 review finding #4: read the TOP-LEVEL array only (jq evaluates the
  # root `.${key}`). A naive grep over the whole compacted body would pick up a
  # same-named array nested inside another object (e.g. subsystem.degraded_reasons),
  # accepting reconcile-only reasons that jq — reading the ABSENT top-level array
  # as `[]` — correctly rejects.
  raw=$(_health_json_top_level_field_raw "$key" "$(_health_json_compact "$health_json")")
  _health_json_string_array_csv "$raw"
}

_health_json_string_array_csv() (
  # Pure-bash reader for one raw JSON array token with the same element rule as the jq path;
  # anything but an array of such strings (absent, null, scalar, object) prints nothing.
  export LC_ALL=C
  local raw="$1" n i ch hex code low fmt expect=first in_string=0 elem="" out="" count=0
  case "$raw" in \[*\]) ;; *) exit 0 ;; esac
  raw="${raw:1:${#raw}-2}"
  n=${#raw}
  for (( i = 0; i < n; i++ )); do
    ch="${raw:i:1}"
    if [ "$in_string" -eq 1 ]; then
      if [ "$ch" = '"' ]; then
        in_string=0
        expect=comma
        [ "$count" -gt 0 ] && out+=","
        out+="$elem"
        count=$((count + 1))
        continue
      fi
      if [ "$ch" = '\' ]; then
        i=$((i + 1))
        ch="${raw:i:1}"
        case "$ch" in
          '"'|'\'|/) ;;
          u)
            hex="${raw:i+1:4}"
            case "$hex" in [0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]) ;; *) exit 0 ;; esac
            i=$((i + 4))
            code=$((16#$hex))
            # A surrogate pair joins into one code point; a lone low half reads as U+FFFD, as in jq.
            if [ "$code" -ge 55296 ] && [ "$code" -lt 56320 ]; then
              hex="${raw:i+1:6}"
              case "$hex" in '\u'[dD][c-fC-F][0-9a-fA-F][0-9a-fA-F]) ;; *) exit 0 ;; esac
              low=$((16#${hex:2}))
              i=$((i + 6))
              code=$((65536 + (code - 55296) * 1024 + low - 56320))
            elif [ "$code" -ge 56320 ] && [ "$code" -lt 57344 ]; then
              code=65533
            fi
            { [ "$code" -ge 32 ] && [ "$code" -ne 44 ]; } || exit 0
            # UTF-8 bytes as printf octal escapes, the encoding jq prints the decoded element in.
            if [ "$code" -lt 128 ]; then
              fmt=$(printf '\\%03o' "$code")
            elif [ "$code" -lt 2048 ]; then
              fmt=$(printf '\\%03o\\%03o' $((192 | code >> 6)) $((128 | (code & 63))))
            elif [ "$code" -lt 65536 ]; then
              fmt=$(printf '\\%03o\\%03o\\%03o' $((224 | code >> 12)) \
                $((128 | (code >> 6 & 63))) $((128 | (code & 63))))
            else
              fmt=$(printf '\\%03o\\%03o\\%03o\\%03o' $((240 | code >> 18)) \
                $((128 | (code >> 12 & 63))) $((128 | (code >> 6 & 63))) $((128 | (code & 63))))
            fi
            printf -v ch "$fmt"
            ;;
          *) exit 0 ;;
        esac
      else
        case "$ch" in [$'\001'-$'\037']) exit 0 ;; esac
      fi
      [ "$ch" = ',' ] && exit 0
      elem+="$ch"
      continue
    fi
    case "$ch" in
      ' '|$'\t'|$'\r') ;;
      '"')
        [ "$expect" = comma ] && exit 0
        in_string=1
        elem=""
        ;;
      ',')
        [ "$expect" = comma ] || exit 0
        expect=value
        ;;
      *) exit 0 ;;
    esac
  done
  { [ "$in_string" -eq 0 ] && [ "$expect" != value ]; } || exit 0
  printf '%s' "$out"
)

_health_json_top_level_only() {
  # #4348 review finding #2: the jq-less field checks below must interrogate the
  # ROOT object only — jq's `.field` / `has("field")` are top-level, so the
  # grep fallback has to match top-level too. A naive grep over the compacted
  # body matches ANY occurrence, so a nested object carrying `"server_up":true`
  # (malformed / future-shape body) would satisfy a top-level `server_up` check
  # that jq correctly REJECTS — a false-ready deploy path.
  #
  # This helper emits ONLY the brace-depth-1 portion of the root object: the
  # contents of any nested object/array are elided while the top-level scalar
  # key:value pairs (and their `,`/`}` delimiters) are preserved, so the
  # existing grep patterns keep working but can no longer see nested keys. It is
  # a pure-bash scan (no jq/python) that tracks JSON string state so braces or
  # brackets inside string values never skew the depth count. NOTE: because
  # nested containers are elided, callers that need ARRAY/object contents (e.g.
  # degraded_reasons via _health_json_get_string_array_csv, or the legitimately
  # nested latest_startup_doctor.skipped_reason) must NOT route through here.
  local compact="$1"
  local n=${#compact}
  local i ch out="" depth=0 in_string=0 escaped=0

  for (( i = 0; i < n; i++ )); do
    ch="${compact:i:1}"
    if [ "$in_string" -eq 1 ]; then
      [ "$depth" -eq 1 ] && out+="$ch"
      if [ "$escaped" -eq 1 ]; then
        escaped=0
      elif [ "$ch" = '\' ]; then
        escaped=1
      elif [ "$ch" = '"' ]; then
        in_string=0
      fi
      continue
    fi
    case "$ch" in
      '{'|'[')
        depth=$((depth + 1))
        [ "$depth" -eq 1 ] && out+="$ch"
        ;;
      '}'|']')
        [ "$depth" -eq 1 ] && out+="$ch"
        depth=$((depth - 1))
        ;;
      '"')
        in_string=1
        [ "$depth" -eq 1 ] && out+="$ch"
        ;;
      *)
        [ "$depth" -eq 1 ] && out+="$ch"
        ;;
    esac
  done

  printf '%s' "$out"
}

_health_json_top_level_compact() {
  # Compact + top-level-only, in one place so every scalar field check shares
  # the same top-level view of the body (#4348 review finding #2).
  local health_json="$1"
  _health_json_top_level_only "$(_health_json_compact "$health_json")"
}

_health_json_top_level_field_raw() {
  # #4348 review findings #3/#4: emit the RAW top-level value token for <key>
  # from the root object (or nothing if <key> is absent at the top level),
  # preserving the value's own nested contents INTACT — unlike
  # _health_json_top_level_only, which elides all nested contents. This is what
  # lets the jq-less path read `.degraded_reasons` (a top-level array whose
  # elements matter) and `.latest_startup_doctor` (a top-level object we then
  # descend into for skipped_reason) at the SAME paths jq uses, so a same-named
  # key buried in some other nested object cannot shadow the root value.
  #
  # Pure-bash scan: finds a string that sits in KEY position at brace-depth 1
  # (a depth-1 string immediately followed by `:`) and, on a name match,
  # captures the following value up to the next depth-1 `,` / `}` / `]`. JSON
  # string state is tracked throughout so punctuation inside string values never
  # confuses key detection, depth accounting, or the value boundary. The
  # returned token is whitespace-TRIMMED (both ends) so insignificant JSON
  # whitespace before the delimiter — e.g. `"degraded_reasons":[...] }` — never
  # trails into the value; the downstream array/scalar cleanups can then rely on
  # the value ending exactly at `]`/`"`, matching jq (#4348 R2 whitespace fix).
  local key="$1"
  local compact="$2"
  local n=${#compact}
  local i ch
  local depth=0 in_string=0 escaped=0
  local cur_str="" pending_key="" awaiting_colon=0
  local capturing=0 value="" cap_base=0

  for (( i = 0; i < n; i++ )); do
    ch="${compact:i:1}"

    if [ "$capturing" -eq 1 ]; then
      if [ "$in_string" -eq 1 ]; then
        value+="$ch"
        if [ "$escaped" -eq 1 ]; then
          escaped=0
        elif [ "$ch" = '\' ]; then
          escaped=1
        elif [ "$ch" = '"' ]; then
          in_string=0
        fi
        continue
      fi
      case "$ch" in
        '"') in_string=1; value+="$ch" ;;
        '{'|'[') depth=$((depth + 1)); value+="$ch" ;;
        '}'|']')
          if [ "$depth" -le "$cap_base" ]; then
            printf '%s' "$(_trim_whitespace "$value")"
            return 0
          fi
          depth=$((depth - 1)); value+="$ch"
          ;;
        ',')
          if [ "$depth" -eq "$cap_base" ]; then
            printf '%s' "$(_trim_whitespace "$value")"
            return 0
          fi
          value+="$ch"
          ;;
        *) value+="$ch" ;;
      esac
      continue
    fi

    if [ "$in_string" -eq 1 ]; then
      if [ "$escaped" -eq 1 ]; then
        escaped=0; cur_str+="$ch"
      elif [ "$ch" = '\' ]; then
        escaped=1; cur_str+="$ch"
      elif [ "$ch" = '"' ]; then
        in_string=0
        if [ "$depth" -eq 1 ]; then
          pending_key="$cur_str"
          awaiting_colon=1
        fi
      else
        cur_str+="$ch"
      fi
      continue
    fi

    case "$ch" in
      '"') in_string=1; cur_str=""; awaiting_colon=0 ;;
      ':')
        if [ "$awaiting_colon" -eq 1 ] && [ "$depth" -eq 1 ] && [ "$pending_key" = "$key" ]; then
          capturing=1; cap_base="$depth"; value=""
        fi
        awaiting_colon=0
        ;;
      '{'|'[') depth=$((depth + 1)); awaiting_colon=0 ;;
      '}'|']') depth=$((depth - 1)); awaiting_colon=0 ;;
      ' '|$'\t') ;;
      *) awaiting_colon=0 ;;
    esac
  done

  return 0
}

_health_json_field_is_true() {
  local health_json="$1"
  local key="$2"

  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e ".$key == true" >/dev/null 2>&1
    return
  fi

  _health_json_top_level_compact "$health_json" \
    | grep -Eq "\"$key\"[[:space:]]*:[[:space:]]*true([[:space:]]*[,}])"
}

_health_json_field_is_false() {
  local health_json="$1"
  local key="$2"

  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e ".$key == false" >/dev/null 2>&1
    return
  fi

  _health_json_top_level_compact "$health_json" \
    | grep -Eq "\"$key\"[[:space:]]*:[[:space:]]*false([[:space:]]*[,}])"
}

_health_json_field_exists() {
  local health_json="$1"
  local key="$2"

  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e "has(\"$key\")" >/dev/null 2>&1
    return
  fi

  _health_json_top_level_compact "$health_json" \
    | grep -Eq "\"$key\"[[:space:]]*:"
}

_health_json_status() {
  local health_json="$1"
  _health_json_get_string_field "$health_json" "status"
}

_health_json_reasons() {
  local health_json="$1"
  _health_json_get_string_array_csv "$health_json" "degraded_reasons"
}

_health_json_tui_gateway_verified_providers() {
  # Verify every entry for each provider: complete, channels > 0, and an allowed role.
  # The optional role filter restricts proof to standby; the default also accepts workers.
  local health_json="$1" roles="${2:-worker|standby}" csv entry name verified="" refused="" out=""
  local entry_ere="^[a-z][a-z0-9_-]*:($roles):complete:[1-9][0-9]*$"
  csv=$(_health_json_get_string_array_csv "$health_json" "tui_output_gateway_channels" || true)
  _health_json_reasons_csv_is_well_formed "$csv" || return 0
  local IFS=','
  for entry in $csv; do
    name="${entry%%:*}"
    if [[ "$entry" =~ $entry_ere ]] && [ "$name" != "unsupported" ]; then
      verified="$verified,$name,"
    else
      refused="$refused,$name,"
    fi
  done
  for entry in $csv; do
    name="${entry%%:*}"
    case "$refused" in *",$name,"*) continue ;; esac
    case "|$out|" in *"|$name|"*) continue ;; esac
    case "$verified" in *",$name,"*) out="${out:+$out|}$name" ;; esac
  done
  printf '%s' "$out"
}

_health_json_gateway_standby_only() {
  local health_json="$1" tui ere='^(gateway_standby|provider:[^:]+:gateway_standby'
  _health_json_field_is_true "$health_json" "server_up" || return 1
  _health_json_field_is_true "$health_json" "cluster_standby" || return 1
  tui=$(_health_json_tui_gateway_verified_providers "$health_json")
  [ -n "$tui" ] && ere="$ere|provider:($tui):tui_output_requires_gateway"
  _health_json_degraded_reasons_all_match "$health_json" "$ere)\$"
}

_health_json_reconcile_only() {
  _health_json_degraded_reasons_all_match "$1" '^provider:[^:]+:reconcile_in_progress$'
}

_health_json_has_reconcile_stalled() {
  # #5071 S0 r2 F3: TRUE when the body names at least one provider whose
  # reconcile outlived `health::RECONCILE_STALL_AFTER` and was therefore promoted
  # from `reconcile_in_progress` to `reconcile_stalled`. Unlike
  # `_health_json_reconcile_only` this is an ANY test, not an ONLY test: one
  # stalled provider blocks the deploy however many other reasons ride along.
  #
  # `<name>` is matched with `.*` rather than `[^:]+` because an operator-chosen
  # `ProviderKind::Unsupported(_)` id may itself contain `:` and /api/health/detail
  # re-emits it verbatim (the public body collapses it to `unsupported`).
  local health_json="$1"
  local reasons_csv
  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e '
      any((.degraded_reasons // [])[];
          type == "string" and test("^provider:.*:reconcile_stalled$"))
    ' >/dev/null 2>&1
    return
  fi

  # #5071 S0 r3 F1: test the reasons ELEMENT-WISE across the whole CSV.
  # `read` with a SINGLE target variable assigns the entire line whatever IFS
  # says, so the previous `while IFS=, read -r reason` ran exactly ONCE with the
  # WHOLE CSV in `$reason`; the `^`-anchored match then fired only when the
  # stalled reason happened to be the array's LAST element AND the first element
  # already began with `provider:`. A body shaped
  # ["disk_low_free_bytes:123","provider:codex:reconcile_stalled"] therefore read
  # as clean here while jq — an ANY test over the array — blocked it, so the
  # deploy gate in `health_json_is_ready` fell OPEN on every node without jq.
  # Nothing orders provider reasons first, either: `snapshot.rs` pushes the
  # non-provider `relay_verdict_*` reason (via `apply_relay_verdict_polarity`)
  # BEFORE it extends with the provider probe's reasons. Anchoring the element
  # boundaries to `^` / `,` / `$` reproduces jq's per-element ANY test in one
  # match.
  #
  # `.*` spans commas on purpose, so a `<name>` that itself contains one (the
  # same operator-chosen `Unsupported(_)` id the `:` note above covers — the CSV
  # join is lossy for it in either direction) still matches. The residual
  # ambiguity that buys resolves toward MATCHING, i.e. deploy BLOCKED, which is
  # the safe direction for a deny test.
  reasons_csv=$(_health_json_reasons "$health_json" || true)
  [ -n "$reasons_csv" ] || return 1

  [[ "$reasons_csv" =~ (^|,)provider:.*:reconcile_stalled(,|$) ]]
}

_health_json_names_a_provider_runtime() {
  # #5071 S0 r2 F2: TRUE when the body ITSELF proves at least one provider
  # runtime is registered — which makes the #4348 no-provider rescue's premise
  # false. Two independent markers, because the fact surfaces differently on the
  # two bodies a caller can be holding:
  #   • a `degraded_reasons` entry shaped `provider:<name>:<reason>`. Those are
  #     emitted per REGISTERED provider by `health::provider_probe`
  #     (`classify_provider`); the unauthenticated /api/health body keeps the
  #     `provider:` prefix and only rewrites an unrecognised `<name>` to
  #     `unsupported` (`sanitize_public_degraded_reasons`), so the prefix survives
  #     on the public body as well as on /api/health/detail. No other reason
  #     producer uses the `provider:` prefix (the non-provider axes are
  #     `db_unavailable`, `dispatch_outbox_oldest_pending_age:<n>`,
  #     `disk_low_free_bytes:<n>`, `pipeline_override_warnings:<n>`, the opencode
  #     warm-pool reasons and `no_providers_registered`).
  #   • a non-empty top-level `providers` array, which /api/health/detail carries
  #     and the public projection omits.
  # A genuinely provider-less node matches NEITHER — its registry-empty axis is
  # the reason-less `no_providers_registered` — so the #4348 rescue still applies
  # to exactly the topology it was written for.
  local health_json="$1"
  local reasons_csv providers_raw
  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e '
      (any((.degraded_reasons // [])[]; type == "string" and startswith("provider:")))
      or (((.providers // []) | length) > 0)
    ' >/dev/null 2>&1
    return
  fi

  # jq-less fallback. Same two paths jq reads, both top-level only.
  #
  # #5071 S0 r3 F2: the reason scan carried the same defect
  # `_health_json_has_reconcile_stalled` did — `while IFS=, read -r reason` ran
  # ONCE with the whole CSV in `$reason`, so `case $reason in provider:*)` only
  # ever inspected the FIRST element and a body shaped
  # ["disk_low_free_bytes:123","provider:codex:disconnected"] read as
  # provider-LESS. jq (a `startswith` ANY test) refuses the #4348 rescue on that
  # body; the fallback granted it, keeping the exact stale-skip bug this
  # predicate exists to close alive on every node without jq. Provider-first
  # ordering is not an invariant that could have covered for it: `snapshot.rs`
  # pushes the non-provider `relay_verdict_*` reason via
  # `apply_relay_verdict_polarity` before extending with the provider probe's
  # reasons. Anchoring the prefix to an element boundary (`^` / `,`) tests every
  # element in one match, and resolves toward MATCHING — rescue REFUSED — which
  # is the strict direction.
  reasons_csv=$(_health_json_reasons "$health_json" || true)
  if [[ "$reasons_csv" =~ (^|,)provider: ]]; then
    return 0
  fi

  providers_raw=$(_health_json_top_level_field_raw "providers" "$(_health_json_compact "$health_json")")
  case "$providers_raw" in
    '[]'|'') ;;
    '['*']') return 0 ;;
  esac

  return 1
}

_health_json_reasons_csv_is_well_formed() {
  # jq rejects an empty reason element; bash word splitting would drop it,
  # so reject the list shapes that produce one.
  case "$1" in ''|,*|*,|*,,*) return 1 ;; esac
  return 0
}

_health_json_degraded_reasons_all_match() {
  # Membership, not homogeneity: a body whose reasons span two accepted classes
  # must still pass. Requiring one class per predicate is what failed a landed
  # deploy that reported relay and queue reasons together.
  local health_json="$1" ere="$2"
  local reasons_csv reason
  [ -n "$health_json" ] || return 1

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e --arg ere "$ere" '
      .status == "degraded"
      and (.db == true)
      and ((.degraded_reasons // []) | length > 0)
      and all((.degraded_reasons // [])[]; type == "string" and test($ere))
    ' >/dev/null 2>&1
    return
  fi

  [ "$(_health_json_status "$health_json")" = "degraded" ] || return 1
  _health_json_field_is_true "$health_json" "db" || return 1
  reasons_csv=$(_health_json_reasons "$health_json" || true)
  _health_json_reasons_csv_is_well_formed "$reasons_csv" || return 1
  local IFS=','
  for reason in $reasons_csv; do
    [[ "$reason" =~ $ere ]] || return 1
  done
  return 0
}
_health_json_deploy_nonblocking_ere() {
  # $1 allow_reconcile_degraded, $2 deploy verdict, $3 cluster_standby proven,
  # $4 providers whose TUI gateway restriction the body verifies (alternation).
  # A relay verdict label cycles with placeholder state, so it cannot judge a
  # deploy (2026-09-07 measurement). Queue and deferred-hook depths are backlog,
  # so they only stop counting for a deploy verdict. Standby tokens join the set
  # once the body proves the node or the individual provider is standby. A TUI gateway reason is
  # accepted only for a provider whose role the body verifies. A TUI O channel
  # released to Legacy before any store write keeps its output there, so it never
  # blocks. A missing binding keeps ownership without a writer until reconfigured.
  # Everything else, including an unrecognised reason, blocks. No comma:
  # the fallback splits on one.
  # $5 joins smoke E2E and pre-existing reader alarm channel ids; only their
  # reader-count reason is accepted, and only for a deploy verdict.
  # $6 is the smoke E2E channel ids alone: a held source start there is the
  # smoke's own known failure, so it does not block a deploy verdict either.
  local ere='^(relay_verdict_[^,]+|tui_o:released:[0-9]+|tui_o:binding_missing:[0-9]+|turn_presence_unknown:(claude|codex):(~|([A-Za-z0-9_.-]|%[0-9A-F]{2})+):[a-z][a-z0-9_]*:[a-z][a-z0-9_]*:[1-9][0-9]*:[0-9]+' ids_re='^[0-9]+([|][0-9]+)*$'
  [ "${1:-0}" = "1" ] && ere="$ere|provider:[^:,]+:reconcile_in_progress"
  [ "${2:-0}" = "1" ] && ere="$ere|provider:[^:,]+:pending_queue_depth:[0-9]+"
  [ "${2:-0}" = "1" ] && ere="$ere|provider:[^:,]+:deferred_hooks_backlog:[1-9][0-9]*"
  [ "${2:-0}" = "1" ] && [[ "${5:-}" =~ $ids_re ]] && ere="$ere|tui_o:too_many_readers:(${5})"
  [ "${2:-0}" = "1" ] && [[ "${6:-}" =~ $ids_re ]] && ere="$ere|tui_o:boundary_pending:(${6})"
  [ "${3:-0}" = "1" ] && ere="$ere|gateway_standby|provider:[^:,]+:gateway_standby"
  # $8 is the body's providers with complete standby proof, independent of the node flag.
  [ -n "${8:-}" ] && ere="$ere|provider:(${8}):gateway_standby"
  [ -n "${4:-}" ] && ere="$ere|provider:(${4}):tui_output_requires_gateway"
  [ "${2:-0}:${AGENTDESK_DEPLOY_ALLOW_DEGRADED+x}" = '1:x' ] || { printf '%s)$' "$ere"; return; }
  . "$(dirname "${BASH_SOURCE[0]}")/lib/deploy_allow_degraded.sh" || return 2
  _deploy_allow_degraded_ere "${2:-0}" "$ere)$" "${7:-}"
}
_health_json_deploy_nonblocking_ere_for_body() {
  # Structural proof comes from this body; deploy-release supplies the smoke
  # channels and the local reader alarms observed before restart.
  local health_json="$1" standby=0 tui standby_tui reader_ids="" smoke_ids="" ids ids_re='^[0-9]+([|][0-9]+)*$'
  _health_json_field_is_true "$health_json" "cluster_standby" && standby=1
  tui=$(_health_json_tui_gateway_verified_providers "$health_json")
  standby_tui=$(_health_json_tui_gateway_verified_providers "$health_json" standby)
  for ids in "${DEPLOY_E2E_SMOKE_CHANNEL_IDS:-}" "${DEPLOY_PREEXISTING_READER_CHANNEL_IDS:-}"; do
    if [[ "$ids" =~ $ids_re ]]; then
      reader_ids="${reader_ids:+$reader_ids|}$ids"
    fi
  done
  [[ "${DEPLOY_E2E_SMOKE_CHANNEL_IDS:-}" =~ $ids_re ]] && smoke_ids="$DEPLOY_E2E_SMOKE_CHANNEL_IDS"
  _health_json_deploy_nonblocking_ere "${2:-0}" "${3:-0}" "$standby" "$tui" \
    "$reader_ids" "$smoke_ids" "$health_json" "$standby_tui"
}

_deploy_e2e_smoke_channel_ids() {
  # $1 repo, $2 agentdesk.yaml, $3.. smoke E2E cells. Prints their channel ids
  # `|`-joined via the smoke's own resolver; a cell that does not resolve adds none.
  local repo="$1" config="$2"
  shift 2
  python3 - "$repo" "$config" "$@" 2>/dev/null <<'PY' || true
import re
import sys
from pathlib import Path

repo, config, *cells = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
import run_tui_relay as cell_driver
from post_deploy_relay_continuity import load_channel_id_from_config

ids = []
for cell in cells:
    # A moved cell's previous agent keeps its reader exemption here only; the smoke never targets it.
    replaced = cell_driver.cell_replaced_agent(cell)
    owners = [c for c in cell_driver.SUPPORTED_CELLS if replaced and cell_driver.cell_default_agent(c) == replaced]
    for resolved_cell in (cell, *owners):
        try:
            channel_id = load_channel_id_from_config(Path(config), resolved_cell)
        except Exception:
            continue
        if re.fullmatch(r"[0-9]+", channel_id) and channel_id not in ids:
            ids.append(channel_id)
print("|".join(ids))
PY
}

_health_json_deploy_blocking_reasons() {
  local health_json="$1" ere="$2"
  local reasons_csv reason out=""
  reasons_csv=$(_health_json_reasons "$health_json" || true)
  # A list this cannot read is itself blocking, not an absence of blockers.
  if ! _health_json_reasons_csv_is_well_formed "$reasons_csv"; then
    printf 'unreadable_degraded_reasons'
    return 0
  fi
  local IFS=','
  for reason in $reasons_csv; do
    [[ "$reason" =~ $ere ]] || out="${out:+$out,}$reason"
  done
  printf '%s' "$out"
}

_health_json_degraded_only_relay_verdict() {
  local health_json="$1"
  _health_json_field_is_true "$health_json" "server_up" || return 1
  _health_json_degraded_reasons_all_match "$health_json" '^relay_verdict_[^,]+$'
}

_health_json_unhealthy_only_no_provider_runtimes() {
  # #4348 DEPLOY/RESTART readiness rescue — NOT a runtime /health change.
  # Returns 0 when the node is provably SERVING the new binary (server_up + db +
  # dashboard all true) and its ONLY deploy-BLOCKING condition is that no
  # provider runtimes are registered (leader-only / no-agent-session topology):
  # providers.is_empty() emits `no_providers_registered`, the startup doctor is
  # skipped with skipped_reason=no_provider_runtimes_registered, and status is
  # pinned to `unhealthy` forever even though the server is fully up.
  #
  # NAME/SCOPE NOTE (#4348 review finding #1): the `_only_` here means the only
  # deploy-BLOCKING cause is no-providers — it does NOT claim no-providers is
  # the *sole* condition on the node. A serving no-provider node may ALSO carry
  # a DEGRADED-severity axis (disk-low / stale outbox / pipeline warnings /
  # opencode), and it still reports status=unhealthy (severity never downgrades
  # Unhealthy→Degraded) with server_up=true, so this predicate still fires. That
  # is INTENTIONAL and SAFE, not a false-ready:
  #   • server_up && db && dashboard already prove the new binary is serving, so
  #     no broken node is green-lit;
  #   • those extra axes are DEGRADED severity = NON-BLOCKING for deploy — a
  #     provider-present node with the same axis reports status=degraded and
  #     PASSES the deploy gate today, so rescuing a no-provider node with a
  #     co-existing degraded axis is CONSISTENT with the existing gate, not a
  #     new risk.
  # The runtime /health endpoint intentionally keeps reporting unhealthy for
  # monitoring; only the deploy/rollback readiness gate opts in to this rescue,
  # and only for this EXACT deploy-blocking cause (server_up=false /
  # db_unavailable / any other unhealthy DEPLOY-BLOCKING reason must still fail
  # the gate).
  local health_json="$1"
  [ -n "$health_json" ] || return 1

  # #5071 S0 r2 F2: the `startup_status` / `skipped_reason` evidence this rescue
  # rests on is a STARTUP artifact — it records what the registry looked like when
  # the reconcile barrier released, not what it looks like now. A provider runtime
  # that registers after that decision leaves the skip behind as a stale claim, so
  # `startup_status == doctor_skipped` alone let a node with a real but UNHEALTHY
  # provider (e.g. `provider:codex:disconnected`) pass this gate. Cross-check the
  # live body first: if it names a provider runtime, the skip's premise is false
  # and no-provider is not the blocking cause, so the rescue must not apply.
  #
  # The runtime self-heals this inside the startup-doctor rearm window
  # (`RECONCILE_STALL_AFTER`, 180s) by replacing the skip; a registration that
  # lands after the window closes keeps the stale skip for the rest of the boot,
  # and this cross-check is the only thing that stops it here.
  #
  # (An earlier revision of this comment claimed the public /api/health body
  # STRIPS degraded_reasons. That stopped being true in #4382, which carries the
  # live, name-sanitized reasons onto the public projection — which is what makes
  # the cross-check below possible without moving the gate to the detailed body.)
  if _health_json_names_a_provider_runtime "$health_json"; then
    return 1
  fi

  if _health_json_has_jq; then
    printf '%s' "$health_json" | jq -e '
      (.server_up == true)
      and (.db == true)
      and (.dashboard == true)
      and (.status == "unhealthy")
      and (.startup_status == "doctor_skipped")
      and (.latest_startup_doctor.skipped_reason == "no_provider_runtimes_registered")
    ' >/dev/null 2>&1
    return
  fi

  # jq-less fallback. Every predicate must hold, at the SAME paths jq reads.
  _health_json_field_is_true "$health_json" "server_up" || return 1
  _health_json_field_is_true "$health_json" "db" || return 1
  _health_json_field_is_true "$health_json" "dashboard" || return 1
  [ "$(_health_json_status "$health_json")" = "unhealthy" ] || return 1
  # startup_status is a TOP-LEVEL field (jq: .startup_status).
  [ "$(_health_json_get_string_field "$health_json" "startup_status")" = "doctor_skipped" ] || return 1
  # #4348 review finding #3: skipped_reason must be read from the TOP-LEVEL
  # latest_startup_doctor object specifically (jq:
  # .latest_startup_doctor.skipped_reason), NOT grepped anywhere in the body —
  # a decoy `skipped_reason` in some OTHER nested object must not satisfy this
  # while the real latest_startup_doctor.skipped_reason differs. Extract the
  # top-level object, then read its own top-level skipped_reason.
  local lsd
  lsd=$(_health_json_top_level_field_raw "latest_startup_doctor" "$(_health_json_compact "$health_json")")
  [ -n "$lsd" ] || return 1
  [ "$(_health_json_get_string_field "$lsd" "skipped_reason")" = "no_provider_runtimes_registered" ]
}

_migration_seq_from_name() {
  # "0079_relay_dead_letter.sql" -> "79". Strips leading zeros so the result is a
  # base-10 integer (avoids octal interpretation in `-gt` tests). Returns
  # non-zero when the name has no leading numeric prefix. See #4348.
  local name="$1" num
  [ -n "$name" ] || return 1
  num=$(printf '%s' "$name" | sed -E 's/^0*([0-9]+).*/\1/')
  case "$num" in
    ''|*[!0-9]*) return 1 ;;
  esac
  printf '%s' "$num"
}

_migration_advanced() {
  # #4348: TRUE (return 0) when the new deploy's latest migration is strictly
  # AHEAD of the rollback target's latest migration — i.e. rolling back would
  # strand the old binary behind an already-applied migration and brick it.
  # Fails CLOSED: if EITHER name cannot be resolved to a sequence number, treat
  # it as advanced (unsafe to roll back) rather than gamble the node. Returns 1
  # (safe to roll back) only when both resolve AND new <= old.
  local new_name="$1" old_name="$2" new_seq old_seq
  new_seq=$(_migration_seq_from_name "$new_name") || return 0
  old_seq=$(_migration_seq_from_name "$old_name") || return 0
  [ "$new_seq" -gt "$old_seq" ] && return 0
  return 1
}

_health_json_standby_contradicts() {
  # A standby is not the gateway, so it must read degraded; only a healthy body the server marks
  # standby_expected (a configured runner, never a failed-over hub) is consistent.
  local health_json="$1" status="$2"
  [ "$status" = "degraded" ] && return 1
  [ "$status" = "healthy" ] && _health_json_field_is_true "$health_json" "standby_expected" && return 1
  return 0
}

health_json_is_ready() {
  local health_json="$1"
  local require_dashboard="${2:-0}"
  local allow_reconcile_degraded="${3:-1}"
  # 1 accepts a serving node whose only blocking cause is no registered
  # provider runtimes. 0 keeps every non-deploy caller unchanged.
  local allow_no_provider_runtimes="${4:-0}"
  # 1 additionally accepts causes that only a deploy verdict must not fail on,
  # such as a provider backlog. Default 0 keeps every other caller unchanged.
  local allow_deploy_nonblocking="${5:-0}"
  local status="" nonblocking_ere="" blocking="" standby_proven=0

  [ -n "$health_json" ] || return 1
  _health_json_field_is_true "$health_json" "db" || return 1

  # A profile that never runs the dashboard (runner) reports dashboard_required
  # false; only that explicit false waives it, anything else still requires it.
  if [ "$require_dashboard" = "1" ] \
    && ! _health_json_field_is_false "$health_json" "dashboard_required"; then
    _health_json_field_is_true "$health_json" "dashboard" || return 1
  fi

  status=$(_health_json_status "$health_json")

  if _health_json_field_exists "$health_json" "server_up"; then
    _health_json_field_is_true "$health_json" "server_up" || return 1
    if [ "$status" = "unhealthy" ]; then
      # A serving leader-only node whose sole blocking cause is "no provider
      # runtimes registered" is still deploy-ready.
      if [ "$allow_no_provider_runtimes" = "1" ] \
        && _health_json_unhealthy_only_no_provider_runtimes "$health_json"; then
        return 0
      fi
      return 1
    fi
    _health_json_field_is_true "$health_json" "cluster_standby" && standby_proven=1
    [ "$standby_proven" = 1 ] && _health_json_standby_contradicts "$health_json" "$status" && return 1
    [ "$status" = "healthy" ] && return 0
    # Membership decides: every reason must be one a deploy cannot clear. An
    # unrecognised reason is not in that set, so a newly added one fails closed.
    nonblocking_ere=$(_health_json_deploy_nonblocking_ere_for_body \
      "$health_json" "$allow_reconcile_degraded" "$allow_deploy_nonblocking") || return 1
    if _health_json_degraded_reasons_all_match "$health_json" "$nonblocking_ere"; then
      echo "  ▸ degraded only for causes a deploy cannot clear ($(_health_json_reasons "$health_json")) — deploy proceeds; health still reports degraded"
      return 0
    fi
    blocking=$(_health_json_deploy_blocking_reasons "$health_json" "$nonblocking_ere")
    if [ -n "$blocking" ]; then
      echo "  ▸ deploy-blocking degraded causes: $blocking"
      return 1
    fi
    return 1
  fi

  _health_json_field_is_true "$health_json" "cluster_standby" && standby_proven=1
  [ "$standby_proven" = 1 ] && _health_json_standby_contradicts "$health_json" "$status" && return 1

  if [ "$status" = "healthy" ]; then
    return 0
  fi

  nonblocking_ere=$(_health_json_deploy_nonblocking_ere_for_body \
    "$health_json" "$allow_reconcile_degraded" "$allow_deploy_nonblocking") || return 1
  _health_json_degraded_reasons_all_match "$health_json" "$nonblocking_ere"
}

wait_for_http_service_health() {
  local label="$1"
  local port="$2"
  local retries="$3"
  local delay_secs="$4"
  local require_dashboard="${5:-0}"
  local allow_reconcile_degraded="${6:-1}"
  # #4348: opt-in — accept a serving node whose only deploy-BLOCKING condition
  # is no registered provider runtimes (co-existing degraded/non-blocking axes
  # permitted). Default 0 preserves existing callers.
  local allow_no_provider_runtimes="${7:-0}"
  local allow_deploy_nonblocking="${8:-0}"

  # shellcheck disable=SC2034 # Read by callers after the function returns.
  WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON=""

  local i health_json status reasons
  for i in $(seq 1 "$retries"); do
    health_json=$(curl -s --max-time 5 "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/health" 2>/dev/null || true)
    # shellcheck disable=SC2034 # Read by callers after the function returns.
    WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON="$health_json"

    if health_json_is_ready "$health_json" "$require_dashboard" "$allow_reconcile_degraded" \
      "$allow_no_provider_runtimes" "$allow_deploy_nonblocking"; then
      return 0
    fi

    _kickstart_launchd_job_if_needed "$label" || true

    status=$(_health_json_status "$health_json" || true)
    reasons=$(_health_json_reasons "$health_json" || true)
    if [ -n "$status" ]; then
      if [ -n "$reasons" ]; then
        echo "  ▸ Attempt $i/$retries — status=$status reasons=$reasons"
      else
        echo "  ▸ Attempt $i/$retries — status=$status"
      fi
    else
      echo "  ▸ Attempt $i/$retries — not healthy yet"
    fi

    if [ "$i" -lt "$retries" ]; then
      sleep "$delay_secs"
    fi
  done

  return 1
}

health_turn_snapshot() {
  local port="$1"
  local health_json
  # Use /api/health/detail (auth-aware via _curl_health_auth_args) so that
  # global_active / global_finalizing are present even when restart_pending
  # is armed — public_health_json strips the counters from the redacted
  # /api/health body (#1447 review iteration 4 P2). We also drop `-f` so the
  # 503 body served while restart_pending is armed remains observable.
  health_json=$(curl -s --max-time 3 -H "$(_health_origin_header "$port")" \
    "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/health/detail" 2>/dev/null) || return 1
  [ -n "$health_json" ] || return 1

  # #8339 S0: 5th field = in-flight antigravity turns. `agy -p` runs as a
  # dcserver pipe child with no session to reattach, so a restart kills it.
  # A self-hosted deploy's own channel is excluded (it can never drain).
  local self_channel=""
  if [ "${AGENTDESK_DEPLOY_DETACHED_CHILD:-0}" = "1" ]; then
    self_channel="${AGENTDESK_REPORT_CHANNEL_ID:-}"
  fi

  if _health_json_has_jq; then
    # Require global_active and global_finalizing to be PRESENT (not just
    # non-zero). If the body is missing them — for instance because we hit
    # the auth shim or a redacted endpoint — fail closed instead of letting
    # AGENTDESK_SKIP_TURN_DRAIN=0 callers incorrectly conclude "no turns".
    if ! printf '%s\n' "$health_json" | jq -e '
      (has("global_active")) and (has("global_finalizing"))
    ' >/dev/null 2>&1; then
      return 1
    fi
    printf '%s\n' "$health_json" | jq -r --arg self "$self_channel" '
      def mailbox_in_flight:
        (.has_cancel_token == true)
        or (.inflight_state_present == true)
        or (.relay_stall_state == "active_foreground_stream");
      def agy_mine:
        select((.provider == "antigravity")
          and (($self == "") or ((.channel_id | tonumber? // -1) != ($self | tonumber? // -2))));
      # -1 = unknown: no in-flight agy seen, but an agy mailbox read went unanswered.
      def agy_active:
        ([(.mailboxes // [])[] | agy_mine | select(mailbox_in_flight)] | length) as $n
        | if $n == 0 and ([(.mailbox_observation_failures // [])[] | agy_mine] | length) > 0
          then -1 else $n end;
      def provider_active:
        [(.providers // [])[] | (.active_turns // 0)] | add // 0;
      def mailbox_active:
        [(.mailboxes // [])[] | select(
          (.has_cancel_token == true)
          or (.inflight_state_present == true)
          or (.relay_health.bridge_inflight_present == true)
          or (.relay_health.mailbox_has_cancel_token == true)
          or (.relay_stall_state == "active_foreground_stream")
        )] | length;
      [
        (.global_active // 0),
        (.global_finalizing // 0),
        (.queue_depth // 0),
        (if (provider_active + mailbox_active) > 0 then 1 else 0 end),
        agy_active
      ] | @tsv
    ' 2>/dev/null | tr '\t' ' '
    return
  fi

  # jq-less fallback: require the field markers to be present in the body,
  # otherwise return 1 so callers do not silently default to "0 active".
  if ! printf '%s' "$health_json" | grep -Eq '"global_active"[[:space:]]*:[[:space:]]*[0-9]'; then
    return 1
  fi
  if ! printf '%s' "$health_json" | grep -Eq '"global_finalizing"[[:space:]]*:[[:space:]]*[0-9]'; then
    return 1
  fi
  local active finalizing queue_depth runtime_active
  active=$(printf '%s' "$health_json" | grep -Eo '"global_active"[[:space:]]*:[[:space:]]*[0-9]*' | head -1 | cut -d: -f2 | tr -d '[:space:]')
  finalizing=$(printf '%s' "$health_json" | grep -Eo '"global_finalizing"[[:space:]]*:[[:space:]]*[0-9]*' | head -1 | cut -d: -f2 | tr -d '[:space:]')
  queue_depth=$(printf '%s' "$health_json" | grep -Eo '"queue_depth"[[:space:]]*:[[:space:]]*[0-9]*' | head -1 | cut -d: -f2 | tr -d '[:space:]')
  runtime_active=0
  if printf '%s' "$health_json" | grep -Eq '"active_turns"[[:space:]]*:[[:space:]]*[1-9][0-9]*|"has_cancel_token"[[:space:]]*:[[:space:]]*true|"inflight_state_present"[[:space:]]*:[[:space:]]*true|"bridge_inflight_present"[[:space:]]*:[[:space:]]*true|"mailbox_has_cancel_token"[[:space:]]*:[[:space:]]*true|"relay_stall_state"[[:space:]]*:[[:space:]]*"active_foreground_stream"'; then
    runtime_active=1
  fi
  # jq-less agy count, same meaning as the jq path: walk each array element and
  # keep only its top-level text, so key order and nested objects do not matter.
  local agy_active
  agy_active=$(printf '%s' "$health_json" | awk -v self="$self_channel" '
    function agy(m, inflight,   id) {
      if (m !~ /"provider"[[:space:]]*:[[:space:]]*"antigravity"/) return 0
      if (self != "" && match(m, /"channel_id"[[:space:]]*:[[:space:]]*"?[0-9]+/)) {
        id = substr(m, RSTART, RLENGTH); sub(/^[^:]*:[[:space:]]*"?/, "", id)
        if (id == self) return 0
      }
      return !inflight || m ~ /"has_cancel_token"[[:space:]]*:[[:space:]]*true|"inflight_state_present"[[:space:]]*:[[:space:]]*true|"relay_stall_state"[[:space:]]*:[[:space:]]*"active_foreground_stream"/
    }
    function scan(key, inflight,   s, n, i, c, d, q, e, top, hits) {
      if (!match(body, "\"" key "\"[[:space:]]*:[[:space:]]*\\[")) return 0
      s = substr(body, RSTART + RLENGTH); n = length(s)
      for (i = 1; i <= n; i++) {
        c = substr(s, i, 1)
        if (q) { if (e) e = 0; else if (c == "\\") e = 1; else if (c == "\"") q = 0 }
        else if (c == "\"") q = 1
        else if (c == "{" || c == "[") { if (++d == 1) top = ""; continue }
        else if (c == "}" || c == "]") { if (d == 0) break; if (--d == 0) hits += agy(top, inflight); continue }
        if (d == 1) top = top c
      }
      return hits
    }
    { body = body $0 "\n" }
    END { n = scan("mailboxes", 1); if (n == 0 && scan("mailbox_observation_failures", 0) > 0) n = -1; print n + 0 }')
  echo "${active:-0} ${finalizing:-0} ${queue_depth:-0} ${runtime_active:-0} ${agy_active:-0}"
}

assert_restart_helpers_loaded() {
  # Preflight contract for scripts that source _defaults.sh expecting the
  # restart-drain helpers. Returns non-zero (so callers can `if !` and exit 1)
  # instead of letting a missing function silently `command not found`. See
  # #1447: silent fail of agentdesk-restart when these helpers were absent.
  # Public entry points only. Internal marker/CAS helpers are deliberately not
  # listed: this contract is checked against a possibly older
  # mirror of this file (restart_agentdesk.sh sources the release workspace copy),
  # and such a copy is self-consistent — listing them would make the restart skill
  # hard-fail on an un-updated node for no correctness gain.
  local missing=()
  local fn
  for fn in \
    request_restart_drain_mode_or_fail \
    wait_for_restart_persistence_or_fail \
    wait_for_live_turns_to_drain_or_fail \
    clear_restart_drain_mode; do
    if ! declare -F "$fn" >/dev/null 2>&1; then
      missing+=("$fn")
    fi
  done
  if [ "${#missing[@]}" -gt 0 ]; then
    echo "✗ [gate] required restart helper(s) missing from _defaults.sh: ${missing[*]}" >&2
    echo "  Refusing restart to avoid bypassing live-turn drain protection (#1447)." >&2
    return 1
  fi
  return 0
}

# --- #5245 Phase 2A-S: one canonical restart-marker root ---
#
# `$AGENTDESK_ROOT_DIR` / `$ADK_REL` is the long-established watched root. All
# shipped runtimes and shell callers agree on it, so widening publication to a
# second root would create split authority rather than an upgrade bridge.
_set_restart_marker_root() {
  local root="$1"
  [ -n "$root" ] || return 1
  RESTART_MARKER_ROOT="$root"
  return 0
}

_restart_nonce_is_path_safe() {
  local nonce="${1-}"
  case "$nonce" in
    ''|.|..) return 1 ;;
    *[!A-Za-z0-9._-]*) return 1 ;;
  esac
  [ "${#nonce}" -le 128 ] || return 1
  return 0
}

_restart_request_artifact_path() {
  local root="$1"
  local artifact="$2"
  local nonce="$3"
  [ -n "$root" ] || return 1
  _restart_nonce_is_path_safe "$nonce" || return 1
  printf '%s/%s.%s' "$root" "$artifact" "$nonce"
}

_restart_artifact_nonce_matches() {
  local artifact="$1"
  local expected_nonce="$2"
  [ -n "$expected_nonce" ] || return 1
  [ -f "$artifact" ] \
    && grep -Fqx -- "nonce=${expected_nonce}" "$artifact" 2>/dev/null
}

_restart_terminal_witness_class() {
  local root="$1"
  local expected_nonce="$2"
  local artifact identity

  _restart_nonce_is_path_safe "$expected_nonce" || return 1
  for artifact in restart_persisted restart_cancelled; do
    identity="$(_restart_request_artifact_path "$root" "$artifact" "$expected_nonce")" \
      || continue
    if _restart_artifact_nonce_matches "$identity" "$expected_nonce"; then
      printf 'identity:%s' "$artifact"
      return 0
    fi
    if [ "${AGENTDESK_RESTART_LEGACY_INDEX_COMPAT:-1}" != "0" ] \
      && _restart_artifact_nonce_matches "$root/$artifact" "$expected_nonce"; then
      printf 'legacy-index:%s' "$artifact"
      return 0
    fi
  done
  return 1
}

_restart_reclaim_terminal_witnessed_marker() {
  local root="$1"
  local marker="$root/restart_pending"
  local nonce witness

  [ -f "$marker" ] || return 0
  nonce="$(grep -m1 '^nonce=' "$marker" 2>/dev/null || true)"
  nonce="${nonce#nonce=}"
  _restart_nonce_is_path_safe "$nonce" || return 0
  witness="$(_restart_terminal_witness_class "$root" "$nonce")" || return 0
  case "$witness" in
    legacy-index:*)
      echo "⚠ [gate] restart-marker-reclaim root=${root} nonce=${nonce} proof=legacy-index decision=dispose" >&2
      ;;
  esac
  _restart_dispose_marker_by_own_nonce "$root" "$nonce"
}

_purge_restart_artifacts_by_own_nonce() {
  local root="$1"
  local expected_nonce="$2"
  shift 2
  local artifact artifact_name expected_path
  local rc=0

  _restart_nonce_is_path_safe "$expected_nonce" || return 1
  for artifact in "$@"; do
    artifact_name="${artifact##*/}"
    expected_path="$(_restart_request_artifact_path "$root" "${artifact_name%%.*}" "$expected_nonce")" \
      || return 1
    [ "$artifact" = "$expected_path" ] || continue
    if [ ! -e "$artifact" ]; then
      # Another sweep already reached the same idempotent terminal state.
      continue
    fi
    # An existing but unreadable or mismatched body is unexplained. Preserve it.
    _restart_artifact_nonce_matches "$artifact" "$expected_nonce" || {
      rc=1
      continue
    }
    rm -f "$artifact" 2>/dev/null || rc=1
  done
  return "$rc"
}

# stat dialect probe: BSD stat (darwin) takes -f FORMAT; GNU stat (linux CI)
# takes -c FORMAT and treats -f as "filesystem status", which SUCCEEDS with
# mount-level values — an || fallback chain would silently compare mount
# constants and collapse every identity check, so the dialect is probed once.
if stat -c '%d:%i' / >/dev/null 2>&1; then
  _restart_stat_identity() { stat -c '%d:%i:%Y' "$1" 2>/dev/null; }
  _restart_stat_inode() { stat -c '%d:%i' "$1" 2>/dev/null; }
  _restart_stat_size() { stat -c %s "$1" 2>/dev/null; }
else
  _restart_stat_identity() { stat -f '%d:%i:%m' "$1" 2>/dev/null; }
  _restart_stat_inode() { stat -f '%d:%i' "$1" 2>/dev/null; }
  _restart_stat_size() { stat -f %z "$1" 2>/dev/null; }
fi

_restart_artifact_age_allows_reclaim() {
  local root="$1"
  local artifact="$2"
  local grace="$3"
  local label="$4"
  local now identity size age

  case "$grace" in
    ''|*[!0-9]*) return 1 ;;
  esac
  now="$(date +%s 2>/dev/null)" || return 1
  identity="$(_restart_stat_identity "$artifact")" || return 1
  size="$(_restart_stat_size "$artifact")" || return 1
  case "$now:$identity:$size" in
    *[!0-9:]*) return 1 ;;
  esac
  age=$((now - ${identity##*:}))
  if [ "$age" -lt 0 ]; then
    echo "⚠ [gate] restart-artifact-future-mtime root=${root} size=${size} mtime=${identity##*:} age=${age} grace=${grace} decision=preserve artifact=${artifact} class=${label}" >&2
    return 1
  fi
  [ "$age" -ge "$grace" ] || return 1
  echo "▸ [gate] restart-artifact-reclaim root=${root} size=${size} mtime=${identity##*:} age=${age} grace=${grace} decision=delete artifact=${artifact} class=${label}" >&2
  printf '%s' "$identity"
}

_restart_sweep_deadline_ok() {
  local started="$1"
  local grace="$2"
  local now

  now="$(date +%s 2>/dev/null)" || return 1
  [ $((now - started)) -lt $((grace / 2)) ]
}

_restart_reclaim_legacy_marker_if_stale() {
  local root="$1"
  local marker="$root/restart_pending"
  local grace="${AGENTDESK_RESTART_LEGACY_MARKER_GRACE_SECS:-60}"
  local witness

  [ -f "$marker" ] || return 0
  grep -q '^nonce=' "$marker" 2>/dev/null && return 0
  witness="$(_restart_artifact_age_allows_reclaim \
    "$root" "$marker" "$grace" legacy-marker)" || return 0
  # S4 remains: the adjacent inode/content recheck narrows but cannot make
  # pathname replacement and unlink atomic.
  if [ "$(_restart_stat_identity "$marker")" = "$witness" ] \
    && ! grep -q '^nonce=' "$marker" 2>/dev/null \
    && ! rm -f "$marker" 2>/dev/null; then
    return 1
  fi
  return 0
}

_restart_sweep_marker_identities() {
  local root="$1"
  local grace="${AGENTDESK_RESTART_MARKER_IDENTITY_GRACE_SECS:-600}"
  local canonical="$root/restart_pending"
  local artifact base witness observed
  local started

  started="$(date +%s 2>/dev/null)" || return 0
  [ -e "$canonical" ] && return 0
  for artifact in "$root"/restart_pending.*; do
    [ -e "$artifact" ] || continue
    base="${artifact##*/}"
    case "$base" in
      *.tmp) continue ;;
      restart_pending.*) : ;;
      *) continue ;;
    esac
    witness="$(_restart_artifact_age_allows_reclaim \
      "$root" "$artifact" "$grace" marker-identity)" || continue
    observed="$(_restart_stat_identity "$artifact")" || continue
    [ "$observed" = "$witness" ] || continue
    [ ! -e "$canonical" ] || continue
    _restart_sweep_deadline_ok "$started" "$grace" || return 0
    # M-d: recheck again adjacent to unlink; this narrows but does not close S1.
    _restart_sweep_deadline_ok "$started" "$grace" && rm -f "$artifact" 2>/dev/null \
      || return 0
    if [ "$(_restart_stat_inode "$canonical")" = "${witness%:*}" ]; then
      ln "$canonical" "$artifact" 2>/dev/null || true
    fi
  done
}

_restart_sweep_terminal_identities() {
  local root="$1"
  local grace="${AGENTDESK_RESTART_TERMINAL_RETENTION_SECS:-3600}"
  local marker_grace="${AGENTDESK_RESTART_MARKER_IDENTITY_GRACE_SECS:-600}"
  local canonical="$root/restart_pending"
  local artifact base nonce witness observed lock lockid fixed
  local started

  started="$(date +%s 2>/dev/null)" || return 0
  for artifact in "$root"/restart_persisted.* "$root"/restart_cancelled.*; do
    [ -e "$artifact" ] || continue
    base="${artifact##*/}"
    case "$base" in
      *.tmp) continue ;;
      restart_persisted.*) nonce="${base#restart_persisted.}" ;;
      restart_cancelled.*) nonce="${base#restart_cancelled.}" ;;
      *) continue ;;
    esac
    fixed="$root/${base%%.*}"
    lock="$(_restart_request_artifact_path "$root" restart_pending "$nonce" 2>/dev/null)" \
      || continue
    _restart_artifact_nonce_matches "$canonical" "$nonce" && continue
    witness="$(_restart_artifact_age_allows_reclaim \
      "$root" "$artifact" "$grace" terminal-identity)" || continue
    _restart_stage_marker_identity "$root" "$nonce" restart-sweep sweep lock-hold \
      || continue
    lockid="$(_restart_stat_identity "$lock")" || lockid=""
    observed="$(_restart_stat_identity "$artifact")"
    if [ "$observed" = "$witness" ] \
      && ! _restart_artifact_nonce_matches "$canonical" "$nonce" \
      && _restart_sweep_deadline_ok "$started" "$marker_grace"; then
      # T-f: S2 remains; bind each unlink to its adjacent inode observation.
      _restart_sweep_deadline_ok "$started" "$marker_grace" \
        && [ "$(_restart_stat_inode "$artifact")" \
          = "$(_restart_stat_inode "$fixed")" ] \
        && rm -f "$fixed" 2>/dev/null || true
      _restart_sweep_deadline_ok "$started" "$marker_grace" \
        && rm -f "$artifact" 2>/dev/null || true
    fi
    # T-g: the adjacent check narrows but does not close the S3 replacement seam.
    if [ -n "$lockid" ] \
      && _restart_sweep_deadline_ok "$started" "$marker_grace" \
      && [ "$(_restart_stat_identity "$lock")" = "$lockid" ]; then
      _restart_sweep_deadline_ok "$started" "$marker_grace" \
        && rm -f "$lock" 2>/dev/null || true
    fi
    # Deadline exhaustion does not stop iteration; later terminals may acquire
    # fresh reservations that remain for class M to reclaim after marker grace.
  done
}

_restart_sweep_terminal_indexes() {
  local root="$1"
  local grace="${AGENTDESK_RESTART_TERMINAL_RETENTION_SECS:-3600}"
  local canonical="$root/restart_pending"
  local artifact nonce witness

  for artifact in "$root/restart_persisted" "$root/restart_cancelled"; do
    [ -f "$artifact" ] || continue
    nonce="$(grep -m1 '^nonce=' "$artifact" 2>/dev/null || true)"
    nonce="${nonce#nonce=}"
    _restart_nonce_is_path_safe "$nonce" || continue
    _restart_artifact_nonce_matches "$canonical" "$nonce" && continue
    witness="$(_restart_artifact_age_allows_reclaim \
      "$root" "$artifact" "$grace" terminal-index)" || continue
    # Fixed terminal names are compatibility indexes, not request authority.
    # The canonical-marker guard plus this unlink-adjacent identity/body recheck
    # narrows but does not close the pathname replacement seam.
    [ ! -e "$canonical" ] || continue
    [ "$(_restart_stat_identity "$artifact")" = "$witness" ] || continue
    _restart_artifact_nonce_matches "$artifact" "$nonce" || continue
    rm -f "$artifact" 2>/dev/null || true
  done
}

_restart_sweep_artifacts() {
  local root="$1"

  _restart_sweep_marker_identities "$root"
  _restart_sweep_terminal_identities "$root"
  _restart_sweep_terminal_indexes "$root"
}

# Generate a path-safe entropy suffix, preferring uuidgen and falling back to
# four bytes from /dev/urandom when uuidgen is absent or fails.
_restart_nonce_entropy() {
  local entropy=""
  if command -v uuidgen >/dev/null 2>&1; then
    entropy="$(uuidgen 2>/dev/null || true)"
  fi
  if [ -z "$entropy" ] && [ -r /dev/urandom ] && command -v od >/dev/null 2>&1; then
    entropy="$(od -An -N4 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
  fi
  _restart_nonce_is_path_safe "$entropy" || return 1
  printf '%s' "$entropy"
}

# Reserve nonce N for a drain requester or a sweep. Sweep reservations use
# source=restart-sweep/scope=sweep/label=lock-hold; EEXIST (rc=4) is the sole
# same-nonce exclusion mechanism.
_restart_stage_marker_identity() {
  local root="$1"
  local nonce="$2"
  local source="$3"
  local scope="$4"
  local label="$5"
  local stage identity

  _restart_nonce_is_path_safe "$nonce" || return 3
  identity="$(_restart_request_artifact_path "$root" restart_pending "$nonce")" || return 3
  stage="$root/.restart_pending.stage.${nonce}.$$"
  if ! {
    printf 'nonce=%s\n' "$nonce"
    printf 'source=%s\n' "$source"
    printf 'scope=%s\n' "$scope"
    printf 'label=%s\n' "$label"
    date -u '+requested_at=%Y-%m-%dT%H:%M:%SZ'
  } >"$stage"; then
    rm -f "$stage" 2>/dev/null || true
    return 2
  fi

  if ! ln "$stage" "$identity" 2>/dev/null; then
    rm -f "$stage" 2>/dev/null || true
    [ -f "$identity" ] && return 4
    return 2
  fi
  rm -f "$stage" 2>/dev/null || true
  return 0
}

_restart_link_canonical_marker() {
  local root="$1"
  local nonce="$2"
  local identity

  identity="$(_restart_request_artifact_path "$root" restart_pending "$nonce")" || return 3
  if ln "$identity" "$root/restart_pending" 2>/dev/null; then
    return 0
  fi
  rm -f "$identity" 2>/dev/null || true
  [ -f "$root/restart_pending" ] && return 1
  return 2
}

_restart_stage_and_link_marker() {
  _restart_stage_marker_identity "$@" || return $?
  _restart_link_canonical_marker "$1" "$2"
}

_restart_dispose_marker_by_own_nonce() {
  local root="$1"
  local expected_nonce="$2"
  local marker="$root/restart_pending"
  local identity disposal found
  local rc=0

  identity="$(_restart_request_artifact_path "$root" restart_pending "$expected_nonce")" || return 1
  disposal="$root/.restart_pending.dispose.${expected_nonce}.$$.${RANDOM:-0}"

  if mv "$marker" "$disposal" 2>/dev/null; then
    if _restart_artifact_nonce_matches "$disposal" "$expected_nonce"; then
      rm -f "$disposal" 2>/dev/null || rc=1
    elif ln "$disposal" "$marker" 2>/dev/null; then
      rm -f "$disposal" 2>/dev/null || rc=1
    elif [ -e "$marker" ]; then
      # A newer actor filled the canonical name. Preserve the claimed inode as
      # recovery-visible residue; deleting it here loses the middle request.
      found="$(grep -m1 '^nonce=' "$disposal" 2>/dev/null || true)"
      found="${found#nonce=}"
      [ -n "$found" ] || found="unknown"
      echo "⚠ [gate] restart-dispose-restore-eexist root=${root} expected=${expected_nonce} found=${found}" >&2
    else
      echo "✗ [gate] failed to restore foreign restart marker at ${marker}; preserving ${disposal}" >&2
      rc=1
    fi
  fi

  # The request-specific name is its own deletion authority. This is idempotent
  # and cannot select another request's artifact.
  rm -f "$identity" 2>/dev/null || rc=1
  return "$rc"
}

_restart_terminal_publish() {
  local root="$1"
  local artifact="$2"
  local nonce="$3"
  shift 3
  local identity tmp index_tmp

  identity="$(_restart_request_artifact_path "$root" "$artifact" "$nonce")" || return 1
  tmp="$root/.${artifact}.${nonce}.$$.${RANDOM:-0}.tmp"
  index_tmp="$root/.${artifact}.idx.${nonce}.$$.${RANDOM:-0}"
  if ! {
    printf 'nonce=%s\n' "$nonce"
    printf '%s\n' "$@"
  } >"$tmp"; then
    rm -f "$tmp" 2>/dev/null || true
    return 1
  fi
  if ! mv "$tmp" "$identity" 2>/dev/null; then
    rm -f "$tmp" 2>/dev/null || true
    return 1
  fi

  # The immutable request name is authoritative. The fixed name is only a
  # same-inode compatibility index, so an index update failure is non-fatal.
  if ! ln "$identity" "$index_tmp" 2>/dev/null \
    || ! mv "$index_tmp" "$root/$artifact" 2>/dev/null; then
    rm -f "$index_tmp" 2>/dev/null || true
    echo "⚠ [gate] restart terminal index update failed: ${root}/${artifact}" >&2
  fi
  return 0
}

_restart_marker_consumed_root() {
  local root="$1"
  [ ! -e "$root/restart_pending" ] || return 1
  printf '%s' "$root"
}

_restart_persistence_proof_class() {
  local root="$1"
  local expected_nonce="$2"
  local identity

  identity="$(_restart_request_artifact_path \
    "$root" restart_persisted "$expected_nonce")" || return 1
  if _restart_artifact_nonce_matches "$identity" "$expected_nonce"; then
    printf 'identity'
    return 0
  fi
  if [ "${AGENTDESK_RESTART_LEGACY_INDEX_COMPAT:-1}" != "0" ] \
    && _restart_artifact_nonce_matches "$root/restart_persisted" "$expected_nonce"; then
    printf 'legacy-index'
    return 0
  fi
  # Snapshot only a failed check; diagnostics cannot change proof authority.
  # shellcheck source=/dev/null
  ( . "$(dirname "${BASH_SOURCE[0]}")/lib/restart_persistence_diag.sh" \
    && _restart_persistence_failure_snapshot "$root" "$expected_nonce" ) 2>/dev/null || true
  return 1
}

# The gate's proof check without its refusal, for callers that have already
# decided to proceed and only need to report which situation they are in.
_restart_persistence_proof_exists() {
  local runtime_root="$1"
  local expected_nonce="$2"
  _set_restart_marker_root "$runtime_root" || return 1
  _restart_persistence_proof_class "$RESTART_MARKER_ROOT" "$expected_nonce" >/dev/null 2>&1
}

clear_restart_drain_mode() {
  local runtime_root="$1"
  local nonce="${2:-${AGENTDESK_RESTART_REQUEST_NONCE:-}}"
  local root
  local rc=0
  if [ -z "$runtime_root" ]; then
    echo "✗ [gate] runtime root is required to clear restart drain mode" >&2
    return 1
  fi
  if ! _restart_nonce_is_path_safe "$nonce"; then
    echo "✗ [gate] restart cancellation requires a path-safe request nonce" >&2
    return 1
  fi
  _set_restart_marker_root "$runtime_root" || return 1
  root="$RESTART_MARKER_ROOT"

  # Terminal-first is the crash contract: cancellation must be visible before
  # either the canonical lease or its request-specific identity is disposed.
  if ! _restart_terminal_publish "$root" restart_cancelled "$nonce" \
    "cancelled_at=$(date -u '+%Y-%m-%dT%H:%M:%SZ')"; then
    return 1
  fi
  _restart_dispose_marker_by_own_nonce "$root" "$nonce" || rc=1
  return "$rc"
}

_health_origin_header() {
  # Local maintenance requests use a genuine loopback socket and an Origin
  # matching the API listener port. Remote requests still require a bearer.
  local port="$1"
  printf 'Origin: http://%s:%s' "${ADK_DEFAULT_LOOPBACK}" "$port"
}

_restart_pending_snapshot() {
  local port="$1"
  curl -s --max-time 3 -H "$(_health_origin_header "$port")" \
    "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/health/detail" 2>/dev/null
}

_restart_pending_acknowledged() {
  local port="$1"
  local detail_json
  # NOTE: do NOT pass `-f`. The runtime serves /api/health/detail as HTTP 503
  # the moment `restart_pending` flips to true (build_health_snapshot returns
  # `unhealthy` for restart-pending — see src/services/discord/health.rs), and
  # `-f` would drop the body and report failure exactly when we need to read
  # the body to confirm the gate is armed (#1447 review P1, iteration 2).
  detail_json=$(_restart_pending_snapshot "$port") || return 1
  [ -n "$detail_json" ] || return 1

  # restart_pending is per-provider. Require EVERY provider that exposes
  # the field to report true — otherwise a multi-provider runtime can
  # accept new turns on an unsynced provider while we proceed to bootout
  # (#1447 review P2).
  if _health_json_has_jq; then
    printf '%s\n' "$detail_json" | jq -e '
      (.providers // [])
      | map(select(.restart_pending != null))
      | (length > 0) and all(.restart_pending == true)
    ' >/dev/null 2>&1
    return $?
  fi

  # jq-less fallback: every restart_pending occurrence must be true. If any
  # is false we fail closed; if none are present we cannot confirm and fail.
  if printf '%s' "$detail_json" | grep -q '"restart_pending":false'; then
    return 1
  fi
  printf '%s' "$detail_json" | grep -q '"restart_pending":true'
}

_release_runtime_is_serving() {
    # A crash loop keeps a fresh pid but never binds, so probe the port. Only
    # curl 7 means absent; a 5xx, a timeout or an unknown port proves nothing.
    local port="$1" rc=0
    [ -n "$port" ] || return 0
    curl -s -o /dev/null --max-time 3 \
        -H "$(_health_origin_header "$port")" \
        "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/health" >/dev/null 2>&1 || rc=$?
    [ "$rc" != "7" ]
}

# Prints absent, booting or up. A booting runtime has bound its port but has not
# registered a provider yet, so its restart-marker poller cannot acknowledge.
_release_runtime_boot_state() {
    local port="$1" body="" rc=0 reasons
    body=$(curl -s --max-time 3 \
        "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/health" 2>/dev/null) || rc=$?
    if [ "$rc" = "7" ]; then
        printf 'absent\n'
        return 0
    fi
    if [ -z "$body" ] || [ -z "$(_health_json_status "$body" || true)" ]; then
        printf 'booting\n'
        return 0
    fi
    reasons=$(_health_json_reasons "$body" || true)
    case ",${reasons}," in
        *,no_providers_registered,*)
            # A leader-only node stays provider-less once its startup doctor skips.
            if ! _health_json_unhealthy_only_no_provider_runtimes "$body"; then
                printf 'booting\n'
                return 0
            fi
            ;;
    esac
    printf 'up\n'
}

# Waits at most max_wait seconds for the runtime to finish booting. Returns 0
# when up, 2 when no runtime is running, 1 when it is still booting at the deadline.
wait_for_release_runtime_boot() {
    local scope="$1" port="$2" label="$3" max_wait="$4"
    local started="$SECONDS" state="" announced=0
    case "$max_wait" in
        ''|*[!0-9]*)
            echo "✗ [gate] ${scope} invalid runtime boot wait: ${max_wait}" >&2
            return 1
            ;;
    esac
    if [ -z "$port" ]; then
        echo "✗ [gate] ${scope} runtime boot wait needs the release port" >&2
        return 1
    fi
    while :; do
        state=$(_release_runtime_boot_state "$port")
        if [ "$state" = "up" ]; then
            [ "$announced" = 0 ] \
                || echo "▸ [gate] ${scope} runtime on :${port} finished booting after $((SECONDS - started))s"
            return 0
        fi
        if [ "$state" = "absent" ] && [ "$(_launchd_job_state "$label")" = "not running" ]; then
            echo "▸ [gate] ${scope} runtime is not running on :${port}; nothing is booting"
            return 2
        fi
        [ $((SECONDS - started)) -lt "$max_wait" ] || break
        if [ "$announced" = 0 ]; then
            echo "▸ [gate] ${scope} runtime on :${port} is ${state}; waiting up to ${max_wait}s before requesting a restart"
            announced=1
        fi
        sleep 1
    done
    if [ "$state" = "absent" ]; then
        echo "⚠ [gate] ${scope} runtime never bound :${port} within ${max_wait}s; proceeding as a stopped runtime" >&2
        return 2
    fi
    echo "✗ [gate] ${scope} runtime on :${port} was still booting after ${max_wait}s; no restart was requested" >&2
    return 1
}

wait_for_restart_persistence_or_fail() {
  local scope="$1"
  local runtime_root="$2"
  local expected_nonce="$3"
  local max_wait="${4:-30}"
  local waited=0
  local root proof_class

  if [ -z "$runtime_root" ]; then
    echo "✗ [gate] ${scope} runtime root is required for restart persistence" >&2
    return 1
  fi
  if ! _restart_nonce_is_path_safe "$expected_nonce"; then
    echo "✗ [gate] ${scope} restart persistence requires this request's path-safe nonce" >&2
    return 1
  fi
  _set_restart_marker_root "$runtime_root" || return 1
  root="$RESTART_MARKER_ROOT"

  while [ "$waited" -lt "$max_wait" ]; do
    if proof_class="$(_restart_persistence_proof_class "$root" "$expected_nonce")"; then
      case "$proof_class" in
        identity)
          echo "✓ [gate] ${scope} restart persistence acknowledged by runtime at ${root} proof=identity"
          ;;
        legacy-index)
          echo "⚠ [gate] ${scope} restart persistence acknowledged by rollback-compatible fixed index at ${root} proof=legacy-index" >&2
          ;;
      esac
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done

  clear_restart_drain_mode "$runtime_root" "$expected_nonce" || true
  echo "✗ [gate] ${scope} restart persistence was not acknowledged within ${max_wait}s" >&2
  echo "  Cleared restart_pending and refused bootout: the in-flight delivery frontier is not durable." >&2
  printf '  restart persistence marker_root=%q nonce=%s\n%s\n' "$root" "$expected_nonce" \
    "${proof_class:-  last proof observation: unavailable (no completed check or diagnostic helper failed)}" >&2 || true
  return 1
}

_foreign_active_turns_or_empty() {
  # Prints one session_key per line for sessions whose status is
  # turn_active/turn_busy/active AND whose channel_id is NOT in the
  # exempt list. Used to block restart_pending from triggering a
  # dcserver bounce that would wipe an unrelated channel's inflight
  # anchor (2026-05-26 adk-cdx incident). Best-effort: returns empty on
  # API failure so this is purely an additive guard, never blocks a
  # legitimate restart when the API is unreachable.
  local port="$1"
  local exempt_csv="$2"
  local origin
  origin="$(_health_origin_header "$port")"
  curl -fsS --max-time 5 -H "$origin" "http://${ADK_DEFAULT_LOOPBACK}:${port}/api/sessions?restart_gate=1" 2>/dev/null \
    | python3 -c '
import json, os, subprocess, sys
try:
    data = json.loads(sys.stdin.read())
except Exception:
    sys.exit(0)
items = data.get("sessions") if isinstance(data, dict) else data
exempt = {c.strip() for c in os.environ.get("EXEMPT_CSV", "").split(",") if c.strip()}
tmux_sessions = None
tmux_probed = False
for s in items or []:
    status = str(s.get("status", "")).lower()
    if status not in {"turn_active", "turn_busy", "active"}:
        continue
    key = str(s.get("session_key") or "")
    chan = str(s.get("channel_id") or s.get("channelId") or "")
    if chan in exempt:
        continue
    if any(cid and cid in key for cid in exempt):
        continue
    # Only API-confirmed local tmux rows may be disproven by a local snapshot.
    owner = s.get("owner")
    if s.get("restart_gate_local_tmux") is True and isinstance(owner, dict) and owner.get("is_local") is True:
        if not tmux_probed:
            tmux_probed = True
            try:
                probe_env = {k: v for k, v in os.environ.items() if k not in {"TMUX", "TMUX_PANE"}}
                probe = subprocess.run(["tmux", "-u", "list-sessions", "-F", "#{session_name}"],
                                       capture_output=True, text=True, timeout=5, env=probe_env)
                if probe.returncode == 0:
                    tmux_sessions = set(probe.stdout.splitlines())
            except (OSError, UnicodeError, subprocess.TimeoutExpired):
                pass
        name = key.rpartition(":")[2] if ":" in key else ""
        if name and tmux_sessions is not None and name not in tmux_sessions:
            continue
    print(key or chan or "<unknown>")
' 2>/dev/null \
    || true
}

guard_no_foreign_active_turns_or_warn() {
  # Returns 0 (allow restart) when no foreign live turns are detected OR
  # when AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS=1 is set. Returns 1 (refuse)
  # only when foreign live turns exist AND the operator did not opt-in to
  # override. Logs the busy sessions to stderr in either case so the
  # incident is observable in deploy logs.
  local port="$1"
  local exempt_csv="${2:-}"
  local busy
  busy="$(EXEMPT_CSV="$exempt_csv" _foreign_active_turns_or_empty "$port" "$exempt_csv")"
  if [ -z "$busy" ]; then
    return 0
  fi
  echo "⚠ [gate] live turn(s) outside exempt channels (exempt=[${exempt_csv:-none}]):" >&2
  printf '    - %s\n' $busy >&2
  if [ "${AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS:-0}" = "1" ]; then
    echo "▸ [gate] AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS=1 set — proceeding anyway" >&2
    return 0
  fi
  echo "✗ [gate] refusing restart_pending — set AGENTDESK_RESTART_ALLOW_FOREIGN_TURNS=1 to override" >&2
  return 1
}

# AGENTDESK_RESTART_REQUEST_NONCE, AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED
# and AGENTDESK_RESTART_DRAIN_VERDICT are out-parameters read by deploy-release.sh
# (shellcheck cannot see that, hence SC2034). The operator input
# AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED=1 is never written here; deploy-release
# skips its durability gate when either that input or this function's result is 1.
# shellcheck disable=SC2034
request_restart_drain_mode_or_fail() {
  local scope="$1"
  local label="$2"
  local port="$3"
  local runtime_root="$4"
  local source="${5:-agentdesk-restart}"
  local exempt_csv="${6:-${AGENTDESK_RESTART_EXEMPT_CHANNELS:-}}"
  local ack_wait="${AGENTDESK_RESTART_DRAIN_ACK_WAIT:-20}"
  local waited=0
  local root
  local consumed_root
  local proof_class
  local health_observed=0
  local consumption_observed=0
  local job_state
  local nonce entropy marker_rc terminal_path

  AGENTDESK_RESTART_REQUEST_NONCE=""
  AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED=0
  # Honest sentinel for exits before a terminal drain observation. Protocol
  # verdicts are assigned only at the sites that prove them.
  AGENTDESK_RESTART_DRAIN_VERDICT="not evaluated: no terminal drain verdict reached"
  export AGENTDESK_RESTART_DRAIN_VERDICT

  if [ -z "$runtime_root" ]; then
    echo "✗ [gate] ${scope} runtime root is required for restart drain mode" >&2
    return 1
  fi
  _set_restart_marker_root "$runtime_root" || return 1
  root="$RESTART_MARKER_ROOT"

  # 2026-05-26 adk-cdx incident: block restart_pending when any non-exempt
  # channel has a live turn. Without this, destructive E2E that restart
  # release dcserver from a bot-driven channel orphans the bot's own
  # in-flight response. Callers (e.g. e2e wrappers) pass their E2E
  # channels via `exempt_csv` or AGENTDESK_RESTART_EXEMPT_CHANNELS so the
  # E2E scenarios themselves still work.
  [ "$source" != "deploy-release" ] || _recheck_agy_pipe_turns_before_restart "$scope" "$port"
  if ! guard_no_foreign_active_turns_or_warn "$port" "$exempt_csv"; then
    return 1
  fi

  mkdir -p "$root" || {
    echo "✗ [gate] failed to create ${scope} runtime root: $root" >&2
    return 1
  }
  _restart_reclaim_terminal_witnessed_marker "$root" || {
    echo "✗ [gate] failed to reclaim terminal-witnessed restart marker at ${root}" >&2
    return 1
  }
  _restart_reclaim_legacy_marker_if_stale "$root" || {
    echo "✗ [gate] failed to reclaim legacy restart marker at ${root}" >&2
    return 1
  }
  if [ "${AGENTDESK_RESTART_SWEEP_ON_DRAIN:-1}" != "0" ]; then
    _restart_sweep_artifacts "$root"
  fi

  entropy="$(_restart_nonce_entropy)" || {
    echo "✗ [gate] failed to generate restart nonce entropy" >&2
    return 1
  }
  # nonce = 54+len(pid)+len(RANDOM) with uuidgen (at most 64), or
  # 26+len(pid)+len(RANDOM) with the urandom fallback (at most 36 = design M6).
  # The longest basename is at most 101 (.restart_pending.dispose.*), terminal
  # tmp basenames are at most 99, and both remain below NAME_MAX 255.
  nonce="$(date -u '+%Y%m%dT%H%M%S')-$$-${RANDOM:-0}-${entropy}"
  if ! _restart_nonce_is_path_safe "$nonce"; then
    echo "✗ [gate] refused:marker-nonce-unsafe" >&2
    return 1
  fi

  # Reserve the immutable identity before clearing stale same-nonce terminal
  # identities, then publish the sole canonical watched lease.
  if _restart_stage_marker_identity "$root" "$nonce" "$source" "$scope" "$label"; then
    marker_rc=0
  else
    marker_rc=$?
  fi
  if [ "$marker_rc" -eq 0 ]; then
    for terminal_path in \
      "$(_restart_request_artifact_path "$root" restart_persisted "$nonce")" \
      "$(_restart_request_artifact_path "$root" restart_cancelled "$nonce")"; do
      if [ -e "$terminal_path" ]; then
        _purge_restart_artifacts_by_own_nonce "$root" "$nonce" "$terminal_path" || {
          echo "✗ [gate] failed to clear stale terminal artifact: $terminal_path" >&2
          rm -f "$(_restart_request_artifact_path "$root" restart_pending "$nonce")" 2>/dev/null || true
          return 1
        }
      fi
    done
    if _restart_link_canonical_marker "$root" "$nonce"; then
      marker_rc=0
    else
      marker_rc=$?
    fi
  fi
  case "$marker_rc" in
    0) : ;;
    1) echo "✗ [gate] refused:restart-lease-held root=$root" >&2 ;;
    2) echo "✗ [gate] refused:marker-create-failed root=$root" >&2 ;;
    3) echo "✗ [gate] refused:marker-nonce-unsafe root=$root" >&2 ;;
    4) echo "✗ [gate] refused:marker-nonce-reused root=$root" >&2 ;;
    *) echo "✗ [gate] refused:marker-create-failed root=$root rc=$marker_rc" >&2 ;;
  esac
  [ "$marker_rc" -eq 0 ] || return 1

  while [ "$waited" -lt "$ack_wait" ]; do
    if proof_class="$(_restart_persistence_proof_class "$root" "$nonce")"; then
      case "$proof_class" in
        identity)
          echo "✓ [gate] ${scope} restart persistence acknowledged for this request at ${root} proof=identity"
          AGENTDESK_RESTART_DRAIN_VERDICT="acknowledged:identity"
          ;;
        legacy-index)
          echo "⚠ [gate] ${scope} restart persistence acknowledged by rollback-compatible fixed index at ${root} proof=legacy-index" >&2
          AGENTDESK_RESTART_DRAIN_VERDICT="acknowledged:legacy-index"
          ;;
      esac
      AGENTDESK_RESTART_REQUEST_NONCE="$nonce"
      return 0
    fi
    if [ "$health_observed" -eq 0 ] && _restart_pending_acknowledged "$port"; then
      echo "▸ [gate] ${scope} restart admission fence observed on :${port}; waiting for request-specific persistence"
      health_observed=1
    fi
    # Marker consumption can precede terminal publication. Record it, but keep
    # waiting: disappearance alone is not attributable to this request's nonce.
    if [ "$consumption_observed" -eq 0 ] \
      && consumed_root="$(_restart_marker_consumed_root "$root")"; then
      echo "▸ [gate] ${scope} restart drain marker consumed at ${consumed_root}; waiting for request-specific persistence"
      consumption_observed=1
    fi
    sleep 1
    waited=$((waited + 1))
  done

  # Close the final sleep/timeout edge before applying weaker launchd and caller
  # timeout policies.
  if proof_class="$(_restart_persistence_proof_class "$root" "$nonce")"; then
    case "$proof_class" in
      identity)
        echo "✓ [gate] ${scope} restart persistence acknowledged for this request at ${root} proof=identity"
        AGENTDESK_RESTART_DRAIN_VERDICT="acknowledged:identity"
        ;;
      legacy-index)
        echo "⚠ [gate] ${scope} restart persistence acknowledged by rollback-compatible fixed index at ${root} proof=legacy-index" >&2
        AGENTDESK_RESTART_DRAIN_VERDICT="acknowledged:legacy-index"
        ;;
    esac
    AGENTDESK_RESTART_REQUEST_NONCE="$nonce"
    return 0
  fi

  job_state=$(_launchd_job_state "$label")
  if [ "$job_state" = "not running" ]; then
    # #1447 review iter 4 P2: leaving the marker on disk causes the next
    # cold boot to enter drain mode, observe zero turns, delete the marker,
    # and call exit(0) — flapping under KeepAlive. The service is not
    # running, so there is nothing to drain; dispose only this request's marker
    # through the nonce CAS so a newer actor's canonical lease survives.
    _restart_dispose_marker_by_own_nonce "$root" "$nonce" || true
    AGENTDESK_RESTART_REQUEST_NONCE="$nonce"
    AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED=1
    AGENTDESK_RESTART_DRAIN_VERDICT="not evaluated: launchd job is not running"
    echo "▸ [gate] ${scope} launchd job is not running; cleared restart drain marker (no in-flight turns to drain)"
    return 0
  fi
  # Drain condition removed: a stuck/hung turn that never drains must not
  # permanently block a deploy. #4735 durable restart relay reattaches turns
  # after restart (silent reattach + inflight rebind), so an unacknowledged
  # drain is no longer fatal — clear the marker and proceed. The only cost is a
  # possible mid-stream truncation in the SIGTERM window. Set
  # AGENTDESK_RESTART_STRICT_DRAIN=1 to restore the classic refuse-on-timeout
  # behaviour when chunk-level stream integrity is required.
  if [ "${AGENTDESK_RESTART_STRICT_DRAIN:-0}" = "1" ]; then
    echo "✗ [gate] ${scope} restart drain mode was not acknowledged within ${ack_wait}s" >&2
    echo "  Refusing restart (AGENTDESK_RESTART_STRICT_DRAIN=1)." >&2
    clear_restart_drain_mode "$runtime_root" "$nonce" || true
    return 1
  fi
  echo "⚠ [gate] ${scope} restart drain mode not acknowledged within ${ack_wait}s — proceeding anyway (drain condition removed; durable relay reattaches turns)" >&2
  clear_restart_drain_mode "$runtime_root" "$nonce" || true
  AGENTDESK_RESTART_REQUEST_NONCE="$nonce"
  # deploy-release has a request-specific phase-2 durability gate. Do not let
  # this phase-1 timeout disable its own downstream authority. The restart skill
  # has no phase 2, so its established permissive timeout remains unchanged.
  if [ "$source" = "deploy-release" ]; then
    AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED=0
  else
    AGENTDESK_RESTART_DRAIN_PERSISTENCE_NOT_REQUIRED=1
  fi
  AGENTDESK_RESTART_DRAIN_VERDICT="not evaluated: restart drain acknowledgement timed out"
  return 0
}

# #8339 S0 (temporary; remove when S5 lands): skip=1 relies on silent reattach,
# but an `agy -p` turn is a dcserver pipe child with nothing to reattach.
# Wait for in-flight antigravity turns only, bounded so a stuck turn cannot
# block the deploy. Reuses the caller's snapshot locals (dynamic scope).
ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS=3600

_wait_for_agy_pipe_turns_to_drain() {
  local scope="$1" port="$2" poll_secs="$3"
  local agy_waited=0 snap a f q r g
  [ "${agy_active:-0}" -gt 0 ] 2>/dev/null || return 0
  echo "DEPLOY_AGY_DRAIN_WAIT scope=${scope} agy_turns=${agy_active} max_wait=${ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS}s"
  while [ "${agy_active:-0}" -gt 0 ] && [ "$agy_waited" -lt "$ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS" ]; do
    sleep "$poll_secs"
    agy_waited=$(( agy_waited + poll_secs ))
    # A failed read or an unanswered agy mailbox (-1) is "unknown", not "ended".
    snap=$(health_turn_snapshot "$port") || continue
    read -r a f q r g <<EOF
$snap
EOF
    case "$g" in ''|*[!0-9]*) continue ;; esac
    active=$a finalizing=$f queue_depth=$q runtime_active=$r agy_active=$g
  done
  if [ "${agy_active:-0}" -gt 0 ]; then
    echo "DEPLOY_AGY_DRAIN_TIMEOUT scope=${scope} agy_turns=${agy_active} waited=${agy_waited}s — treating as stuck, proceeding"
  else
    echo "▸ [gate] ${scope} in-flight agy turns ended (${agy_waited}s)"
  fi
  return 0
}

# An agy turn started after the first gate (e.g. during migrations) would be cut
# by restart_pending; recheck right before requesting it, with the same wait.
_recheck_agy_pipe_turns_before_restart() {
  local active=0 finalizing=0 queue_depth=0 runtime_active=0 agy_active=0
  read -r active finalizing queue_depth runtime_active agy_active <<EOF || return 0
$(health_turn_snapshot "$2")
EOF
  _wait_for_agy_pipe_turns_to_drain "$1" "$2" 2
}

wait_for_live_turns_to_drain_or_fail() {
  local scope="$1"
  local label="$2"
  local port="$3"
  local max_wait="${4:-120}"
  local poll_secs="${5:-2}"
  # Turns themselves are preserved across restart via silent reattach (#43e3cacc);
  # this flag only skips the drain wait, at the cost of possibly truncating a
  # mid-stream Discord response during the SIGTERM window.
  #
  # #899: default is `1` (bypass). #1686: skip=1 now exits immediately after
  # a single snapshot instead of running the full max_wait timer — the prior
  # behaviour wasted the entire timeout on every self-hosted promote because
  # the operator agent's own turn is always live (it's the parent of the
  # deploy script). Set `AGENTDESK_SKIP_TURN_DRAIN=0` to force the classic
  # drain-wait when chunk-level integrity matters (external host, scheduled
  # maintenance window, post-incident strict mode).
  local skip_drain="${AGENTDESK_SKIP_TURN_DRAIN:-1}"
  local waited=0
  local active=0 finalizing=0 queue_depth=0 runtime_active=0 agy_active=0 live_turns=0 job_state=""

  if ! read -r active finalizing queue_depth runtime_active agy_active <<EOF
$(health_turn_snapshot "$port")
EOF
  then
    job_state=$(_launchd_job_state "$label")
    if [ "$job_state" = "not running" ]; then
      echo "▸ [gate] ${scope} launchd job already not running — skipping live-turn drain check"
      return 0
    fi
    if [ "$skip_drain" = "1" ]; then
      echo "⚠ [gate] Unable to read ${scope} health on :${port} (launchd state: ${job_state:-unknown}) — proceeding due to AGENTDESK_SKIP_TURN_DRAIN=1"
      return 0
    fi
    echo "✗ [gate] Unable to confirm ${scope} turn drain on :${port} (launchd state: ${job_state:-unknown})"
    echo "  Refusing restart to avoid truncating mid-stream output."
    echo "  You opted into strict drain via AGENTDESK_SKIP_TURN_DRAIN=0;"
    echo "  remove that override (default=1) if a brief stream hiccup is acceptable."
    return 1
  fi

  if [ "$skip_drain" = "1" ]; then
    _wait_for_agy_pipe_turns_to_drain "$scope" "$port" "$poll_secs"
  fi

  live_turns=$(( active + finalizing ))

  # #1686: self-hosted promote topology — when the deploy script is the
  # detached child of an operator agent's turn, that turn will never drain
  # during this run because IT is the deploy parent. Subtract one from the
  # live count so the strict path doesn't deadlock against itself, and so
  # the bypass path can report a meaningful "0 effective live" snapshot.
  local self_hosted_self_turn=0
  if [ "${AGENTDESK_DEPLOY_DETACHED_CHILD:-0}" = "1" ] && [ -n "${AGENTDESK_REPORT_CHANNEL_ID:-}" ]; then
    self_hosted_self_turn=1
  fi
  local effective_live=$(( live_turns - self_hosted_self_turn ))
  if [ "$effective_live" -lt 0 ]; then
    effective_live=0
  fi
  if [ "$effective_live" -eq 0 ] && [ "$live_turns" -eq 0 ] && [ "${runtime_active:-0}" -gt 0 ]; then
    effective_live="${runtime_active:-0}"
  fi

  if [ "$effective_live" -eq 0 ]; then
    if [ "$live_turns" -gt 0 ]; then
      echo "▸ [gate] ${scope} has ${live_turns} live turn(s) all attributable to the operator's own deploy turn — safe to restart (queued=${queue_depth})"
    elif [ "${queue_depth:-0}" -gt 0 ]; then
      echo "▸ [gate] ${scope} has ${queue_depth} queued intervention(s) only — safe to restart"
    else
      echo "▸ [gate] ${scope} has no active/finalizing turns"
    fi
    return 0
  fi

  # #1686: skip=1 → single snapshot, no wait loop. The earlier implementation
  # waited the full max_wait before warning + proceeding, which wasted 120s
  # per self-hosted promote (the operator turn never drains in-process).
  if [ "$skip_drain" = "1" ]; then
    echo "⚠ [gate] ${scope} has ${effective_live} active/finalizing/runtime-evidence turn(s) (live=${live_turns}, runtime=${runtime_active:-0}, self=${self_hosted_self_turn}, queued=${queue_depth}) — proceeding due to AGENTDESK_SKIP_TURN_DRAIN=1; silent reattach will preserve turn state"
    return 0
  fi

  echo "▸ [gate] Waiting for ${scope} active/finalizing turns to drain (${effective_live} live, runtime=${runtime_active:-0}, self=${self_hosted_self_turn}; queued=${queue_depth})..."
  while [ "$effective_live" -gt 0 ] && [ "$waited" -lt "$max_wait" ]; do
    sleep "$poll_secs"
    waited=$(( waited + poll_secs ))
    if ! read -r active finalizing queue_depth runtime_active agy_active <<EOF
$(health_turn_snapshot "$port")
EOF
    then
      job_state=$(_launchd_job_state "$label")
      echo "✗ [gate] Lost ${scope} health during drain wait after ${waited}s (launchd state: ${job_state:-unknown})"
      echo "  Refusing restart to avoid truncating mid-stream output."
      echo "  You opted into strict drain via AGENTDESK_SKIP_TURN_DRAIN=0;"
      echo "  remove that override (default=1) if a brief stream hiccup is acceptable."
      return 1
    fi
    live_turns=$(( active + finalizing ))
    effective_live=$(( live_turns - self_hosted_self_turn ))
    if [ "$effective_live" -lt 0 ]; then
      effective_live=0
    fi
    if [ "$effective_live" -eq 0 ] && [ "$live_turns" -eq 0 ] && [ "${runtime_active:-0}" -gt 0 ]; then
      effective_live="${runtime_active:-0}"
    fi
  done

  if [ "$effective_live" -gt 0 ]; then
    echo "✗ [gate] ${scope} still has ${effective_live} active/finalizing/runtime-evidence turn(s) after ${max_wait}s (live=${live_turns}, runtime=${runtime_active:-0}, self=${self_hosted_self_turn}, queued=${queue_depth})"
    echo "  Refusing restart to avoid truncating mid-stream output."
    echo "  You opted into strict drain via AGENTDESK_SKIP_TURN_DRAIN=0;"
    echo "  retry after work finishes or remove that override (default=1) when a brief stream hiccup is acceptable."
    return 1
  fi

  echo "✓ [gate] ${scope} active/finalizing turns drained (${waited}s, queued=${queue_depth})"
  return 0
}

# ── #4255 deploy pre-flight: resource-contention guard ──────────────────────
# Two release deploys were KILLED mid-build by resource contention that this
# guard exists to catch BEFORE an expensive `cargo build --release` starts:
#   • 2026-07-05: a concurrent Unreal Engine build oversubscribed CPU/RAM.
#   • 2026-07-07: a runaway `ugrep` pegged a core and starved the build.
# Design: every probe FAILS OPEN — a metric that cannot be read is skipped, never
# manufactured into a finding — so a clean machine is always a no-op and only a
# positively-observed contention signal blocks. Builder detection uses exact
# process-name matching (`pgrep -x`), NEVER `pgrep -f <pattern>`: `pgrep -f
# deploy-release.sh` self-matches this very script and any monitoring wrapper
# whose argv contains that string, which previously wedged a build gate into a
# deadlock that never cleared. Exact-name matching also means the ssh client,
# sshd, and a peer's remote deploy shell (all `ssh`/`sshd`/`bash`, never
# `cargo`/`rustc`) can never be mistaken for a concurrent builder on the cluster
# path. The one process the gate must NEVER refuse on is this node's release
# dcserver — the deploy restarts it, so a busy target is the subject of the
# deploy, not contention to wait out. It is exempted by launchd PID, or by exact
# executable path AND a `dcserver` argv subcommand: never by basename (a dev-tree
# build would match) and never by path alone (the release binary is multi-command,
# so `agentdesk codex-tmux-wrapper` shares that path). See #4255.

_preflight_cpu_count() {
  # Logical CPU count, used to scale the default load-average ceiling so one
  # default is sane on both the mac-mini (more cores) and the mac-book (fewer).
  # Prints NOTHING when the count is unreadable — it must NEVER fabricate a value,
  # because a guessed count fed into the load ceiling would fail CLOSED and
  # falsely block a high-core host whose hw.ncpu happens to be unreadable. The
  # load probe skips itself instead when no count is available (#4255 review).
  local n=""
  if command -v sysctl >/dev/null 2>&1; then
    n="$(sysctl -n hw.ncpu 2>/dev/null || true)"
  fi
  if [ -z "$n" ] && command -v nproc >/dev/null 2>&1; then
    n="$(nproc 2>/dev/null || true)"
  fi
  case "$n" in
    ''|*[!0-9]*) return 0 ;;   # unreadable → print nothing so the caller skips
  esac
  printf '%s' "$n"
}

_preflight_default_max_loadavg() {
  # Default 1-min load-average ceiling = 1.5 × logical CPUs. Before OUR build
  # starts the machine should be near-idle, so a load already at 1.5× core count
  # means other work is saturating it (the 07-05 concurrent-UE-build incident).
  # Prints NOTHING when the CPU count is unreadable, so the load probe is skipped
  # rather than evaluated against a fabricated ceiling (#4255 review finding 2).
  local ncpu
  ncpu="$(_preflight_cpu_count)"
  [ -n "$ncpu" ] || return 0
  awk -v n="$ncpu" 'BEGIN { printf "%.2f", (n + 0) * 1.5 }'
}

_preflight_loadavg_1min() {
  # 1-minute load average as a bare number, or nothing when unreadable.
  # `sysctl -n vm.loadavg` → "{ 3.70 3.15 3.03 }"; the first token is the 1-min.
  local raw field
  if command -v sysctl >/dev/null 2>&1; then
    raw="$(sysctl -n vm.loadavg 2>/dev/null || true)"
    field="$(printf '%s' "$raw" | awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+\.[0-9]+$/) { print $i; exit } }')"
    if [ -n "$field" ]; then
      printf '%s' "$field"
      return 0
    fi
  fi
  # Fallback: parse `uptime` — macOS "load averages: 3.70 3.15 3.03" or
  # GNU "load average: 3.70, 3.15, 3.03".
  if command -v uptime >/dev/null 2>&1; then
    uptime 2>/dev/null | sed -E 's/.*load averages?:[[:space:]]*//; s/,//g' | awk '{ print $1 }'
    return 0
  fi
  return 0
}

_preflight_mem_pressure_level() {
  # macOS memory-pressure level: 1 = normal, 2 = warn, 4 = critical
  # (kern.memorystatus_vm_pressure_level). Prints the integer, or nothing when
  # the sysctl is unavailable (e.g. Linux CI) so the memory gate is skipped.
  command -v sysctl >/dev/null 2>&1 || return 0
  local lvl
  lvl="$(sysctl -n kern.memorystatus_vm_pressure_level 2>/dev/null || true)"
  case "$lvl" in
    ''|*[!0-9]*) return 0 ;;
  esac
  printf '%s' "$lvl"
}

_preflight_num_gt() {
  # Float-aware "a > b": returns 0 (true) only when both parse as numbers AND
  # a > b. A non-numeric operand → return 1 (NOT greater) so an unreadable
  # metric can never trip a gate.
  local a="$1" b="$2"
  case "$a" in ''|*[!0-9.]*) return 1 ;; esac
  case "$b" in ''|*[!0-9.]*) return 1 ;; esac
  awk -v a="$a" -v b="$b" 'BEGIN { exit !((a + 0) > (b + 0)) }'
}

_preflight_builder_pids() {
  # Space-joined PIDs of an EXACT-named build tool. `pgrep -x <name>` only — see
  # the header note: `pgrep -f` would self-match the deploy script/wrapper.
  local name="$1"
  command -v pgrep >/dev/null 2>&1 || return 0
  pgrep -x "$name" 2>/dev/null | tr '\n' ' ' | sed -E 's/[[:space:]]+$//' || true
}

_preflight_self_pgid() {
  ps -o pgid= -p "$$" 2>/dev/null | tr -d '[:space:]' || true
}

_preflight_high_cpu_processes() {
  # Emit "pid<TAB>cpu<TAB>etime<TAB>time<TAB>comm" for each process whose ps %CPU
  # (a ~1-minute decaying average on macOS) is >= the threshold, EXCLUDING this
  # deploy's own process group so neither the deploy script, its lock wrapper,
  # nor a peer's ssh-invoked shell is ever counted as contention. etime (wall
  # ELAPSED) and time (cumulative CPU) let the caller tell a sustained runaway
  # (the 07-07 zombie ugrep, pegged for its whole life) from a legitimate burst
  # (#4255 review round 2). Neither duration contains spaces, so comm — which
  # may be a path with spaces — stays the final, greedily-joined column.
  local threshold="$1"
  case "$threshold" in ''|*[!0-9.]*) return 0 ;; esac
  command -v ps >/dev/null 2>&1 || return 0
  local self_pgid
  self_pgid="$(_preflight_self_pgid)"
  ps -Ao pid=,pgid=,%cpu=,etime=,time=,comm= 2>/dev/null | awk -v thr="$threshold" -v spg="$self_pgid" '
    {
      pid = $1; pgid = $2; cpu = $3; etime = $4; cputime = $5;
      comm = $6;
      for (i = 7; i <= NF; i++) comm = comm " " $i;
      if (spg != "" && pgid == spg) next;
      if ((cpu + 0) >= (thr + 0)) printf "%s\t%s\t%s\t%s\t%s\n", pid, cpu, etime, cputime, comm;
    }' || true
}

_preflight_ps_duration_to_seconds() {
  # Convert a ps etime/time duration ("[[DD-]HH:]MM:SS[.frac]") to whole seconds.
  # Prints NOTHING on an unparseable value so the caller SKIPS the probe (fail
  # OPEN — never synthesize a default; #4255 review). etime looks like
  # "MM:SS" / "HH:MM:SS" / "DD-HH:MM:SS"; time looks like "MM:SS.CC" / "HH:MM:SS".
  local raw="$1" days=0 rest a b c extra hh=0 mm=0 ss=0 field
  raw="$(_trim_whitespace "$raw")"
  [ -n "$raw" ] || return 0
  case "$raw" in
    *-*) days="${raw%%-*}"; rest="${raw#*-}" ;;
    *)   rest="$raw" ;;
  esac
  case "$days" in ''|*[!0-9]*) return 0 ;; esac
  rest="${rest%%.*}"   # drop fractional seconds — sub-second precision is moot
  IFS=':' read -r a b c extra <<EOF
$rest
EOF
  [ -z "$extra" ] || return 0   # more than three colon fields → malformed
  if [ -n "$c" ]; then
    hh="$a"; mm="$b"; ss="$c"
  elif [ -n "$b" ]; then
    mm="$a"; ss="$b"
  else
    ss="$a"
  fi
  for field in "$hh" "$mm" "$ss"; do
    case "$field" in ''|*[!0-9]*) return 0 ;; esac
  done
  printf '%s' "$(( 10#$days * 86400 + 10#$hh * 3600 + 10#$mm * 60 + 10#$ss ))"
}

_preflight_is_sustained_runaway() {
  # Returns 0 when a hot process has been CPU-pegged for its ENTIRE (long) life —
  # cumulative-CPU / elapsed >= ratio AND elapsed >= min_elapsed. That is the
  # zombie/runaway signature (spins its whole life on one core, so it never moves
  # loadavg on a many-core box) as opposed to a legitimate burst (mdworker, a
  # fresh rust-analyzer reindex). Fails OPEN (return 1 = not classified) on any
  # unparseable/missing duration — never hard-refuse on data we cannot trust.
  local etime="$1" cputime="$2" ratio="$3" min_elapsed="$4"
  local elapsed cpu
  elapsed="$(_preflight_ps_duration_to_seconds "$etime")"
  cpu="$(_preflight_ps_duration_to_seconds "$cputime")"
  [ -n "$elapsed" ] && [ -n "$cpu" ] || return 1
  case "$min_elapsed" in ''|*[!0-9]*) return 1 ;; esac
  [ "$elapsed" -ge "$min_elapsed" ] 2>/dev/null || return 1
  awk -v c="$cpu" -v e="$elapsed" -v r="$ratio" 'BEGIN { exit !((e + 0) > 0 && (c + 0) >= (r + 0) * (e + 0)) }'
}

_preflight_release_binary() {
  # Absolute path of the release dcserver binary this deploy is about to replace.
  # Mirrors deploy-release.sh's ADK_REL derivation (which is already set by the
  # time the gate runs, but recompute so the helper stands alone in tests).
  local rel_root="${ADK_REL:-${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}}"
  printf '%s' "${rel_root}/bin/agentdesk"
}

_preflight_deploy_target_pids() {
  # Newline-separated PIDs of the release dcserver — the process this deploy
  # RESTARTS. A busy deploy target is not contention to refuse; it is the target.
  # Authoritative source: the launchd job's own PID, so a dev-tree `agentdesk`
  # (same basename, different path) is never mistaken for the release daemon.
  # `pgrep -x agentdesk` matches basename ONLY and would whitelist that dev
  # build, so it is deliberately NOT used here. Prints nothing when launchctl is
  # unavailable or the job is loaded-but-not-running ("PID" absent) — the caller
  # then falls back to the exact executable-path match, and if that also misses,
  # the guard keeps its pre-existing behavior (no silent widening).
  command -v launchctl >/dev/null 2>&1 || return 0
  local label="${AGENTDESK_DCSERVER_LABEL:-${AGENTDESK_PLIST_REL:-com.agentdesk.release}}"
  # `launchctl list <label>` emits a plist dump containing `"PID" = 1234;`.
  launchctl list "$label" 2>/dev/null \
    | awk -F'= *' '/"PID"[[:space:]]*=/ { gsub(/[^0-9]/, "", $2); if ($2 != "") print $2 }' \
    || true
}

_preflight_process_is_release_dcserver() {
  # True when <pid>'s argv is the release binary running the `dcserver`
  # subcommand. The release binary is MULTI-COMMAND (`agentdesk dcserver`,
  # `agentdesk codex-tmux-wrapper`, …) and `ps -o comm=` reports the SAME
  # executable path for every subcommand, so the path alone must never grant the
  # deploy-target exemption — a runaway `agentdesk codex-tmux-wrapper` would ride
  # in on it and starve the build (#4255 review round 4). `-ww` defeats ps's
  # terminal-width argv truncation. Fails CLOSED (return 1 = not the target) on
  # any unreadable argv: a process we cannot identify never earns the exemption.
  local pid="$1" rel_binary="$2" args argv0 rest sub
  [ -n "$pid" ] && [ -n "$rel_binary" ] || return 1
  command -v ps >/dev/null 2>&1 || return 1
  args="$(ps -ww -o args= -p "$pid" 2>/dev/null || true)"
  [ -n "$args" ] || return 1
  argv0="${args%% *}"
  [ "$argv0" = "$rel_binary" ] || return 1
  rest="${args#* }"
  [ "$rest" != "$args" ] || return 1   # no argument → no subcommand → not dcserver
  sub="${rest%% *}"
  [ "$sub" = "dcserver" ]
}

_preflight_is_deploy_target() {
  # _preflight_is_deploy_target <pid> <comm> <target_pids_newline_list> <rel_binary>
  # True when the hot process IS the release dcserver being deployed. Two narrow
  # matchers (#4255 review r3 self-lock, tightened in r4):
  #   (a) the launchd job's PID — launchd only ever runs the dcserver job;
  #   (b) exact executable path AND an argv whose subcommand is `dcserver` —
  #       covers a tmux-fallback dcserver launchd does not own, without
  #       exempting the binary's other subcommands.
  # Never `pgrep -x agentdesk`: that matches basename only and would also
  # whitelist a dev-tree build.
  local pid="$1" comm="$2" target_pids="$3" rel_binary="$4" tp
  [ -n "$pid" ] || return 1
  if [ -n "$target_pids" ]; then
    # Heredoc, not a pipe: a pipe would run the loop in a subshell where `return`
    # cannot escape the function.
    while IFS= read -r tp; do
      [ -n "$tp" ] || continue
      if [ "$tp" = "$pid" ]; then
        return 0
      fi
    done <<EOF
$target_pids
EOF
  fi
  if [ -n "$rel_binary" ] && [ "$comm" = "$rel_binary" ]; then
    if _preflight_process_is_release_dcserver "$pid" "$rel_binary"; then
      return 0
    fi
  fi
  return 1
}

_preflight_resource_contention() {
  # #4255: refuse an expensive release build when the machine is already under
  # resource contention that has twice killed a mid-flight deploy. Prints every
  # detected cause with its pid / metric-vs-threshold and returns 1 (refuse)
  # when any finding exists; returns 0 on a clean machine. Escape hatch:
  # AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=1 proceeds anyway (findings are
  # still printed, downgraded to warnings), consistent with the
  # AGENTDESK_DEPLOY_FORCE_ROLLBACK force-through style.
  # Queue entry only: the caller rechecks without exemption inside build_token.py.
  # Dashboard builds and the in-token recheck retain builder rejection.
  local build_serialization="${1:-}"
  local force="${AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT:-0}"
  local max_load="${AGENTDESK_DEPLOY_MAX_LOADAVG:-}"
  local max_pressure="${AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL:-4}"
  local high_cpu_pct="${AGENTDESK_DEPLOY_HIGH_CPU_PCT:-90}"
  local runaway_ratio="${AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO:-0.8}"
  local runaway_min_elapsed="${AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED:-600}"
  local load_is_override=0 system_pressured=0
  local -a findings=()
  local -a advisory_hot=()
  local name pids loadavg pressure ncpu
  local hpid hcpu hetime hcputime hcomm hp f desc
  local rel_binary target_pids

  case "$max_pressure" in ''|*[!0-9]*) max_pressure=4 ;; esac
  case "$high_cpu_pct" in ''|*[!0-9.]*) high_cpu_pct=90 ;; esac
  case "$runaway_ratio" in ''|*[!0-9.]*) runaway_ratio=0.8 ;; esac
  case "$runaway_min_elapsed" in ''|*[!0-9]*) runaway_min_elapsed=600 ;; esac
  if [ -n "$max_load" ]; then
    load_is_override=1
  else
    # Empty when the CPU count is unreadable → the load probe skips itself below
    # (fail OPEN), never blocking on a fabricated core count (#4255 review #2).
    max_load="$(_preflight_default_max_loadavg)"
  fi
  ncpu="$(_preflight_cpu_count)"

  # (1) Concurrent build tools — EXACT-name match only (never `pgrep -f`). These
  # remain hard refusals except Cargo on the canonical serialized build path.
  # Actual load, memory pressure and sustained CPU contention stay independent.
  for name in cargo rustc UnrealEditor UnrealEditor-Cmd UnrealBuildTool ShaderCompileWorker; do
    case "$build_serialization:$name" in
      canonical-build-token:cargo|canonical-build-token:rustc) continue ;;
    esac
    pids="$(_preflight_builder_pids "$name" || true)"
    if [ -n "$pids" ]; then
      findings+=("concurrent build tool '${name}' running (pid ${pids}) — would oversubscribe CPU/RAM against the release build")
    fi
  done

  # (2) Load average vs ceiling. SKIPPED entirely when the ceiling is unknown
  # (unreadable CPU count AND no explicit override) — fail OPEN (#4255 review #2).
  loadavg="$(_preflight_loadavg_1min || true)"
  if [ -n "$loadavg" ] && [ -n "$max_load" ] && _preflight_num_gt "$loadavg" "$max_load"; then
    if [ "$load_is_override" = "1" ]; then
      findings+=("1-min load average ${loadavg} exceeds ceiling ${max_load} (AGENTDESK_DEPLOY_MAX_LOADAVG override)")
    else
      findings+=("1-min load average ${loadavg} exceeds ceiling ${max_load} (default 1.5×${ncpu} cores; set AGENTDESK_DEPLOY_MAX_LOADAVG)")
    fi
    system_pressured=1
  fi

  # (3) Memory pressure vs ceiling (macOS kern.memorystatus_vm_pressure_level).
  pressure="$(_preflight_mem_pressure_level || true)"
  if [ -n "$pressure" ] && [ "$pressure" -ge "$max_pressure" ] 2>/dev/null; then
    findings+=("memory pressure level ${pressure} >= ceiling ${max_pressure} (1=normal 2=warn 4=critical; AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL)")
    system_pressured=1
  fi

  # (4) Other high-CPU processes (own process group excluded). Per process, a
  # hot (%CPU >= ceiling) NON-builder is classified:
  #   • THE DEPLOY TARGET (this node's release dcserver) → ADVISORY, never a
  #     refuse. The deploy restarts that very process, so its load is the thing
  #     being replaced, not contention to wait out. Refusing on it self-locked
  #     every deploy from a busy node: a dcserver whose cumulative CPU time (summed
  #     over its threads) exceeds 0.8× its elapsed wall time trips the sustained-
  #     runaway ratio without any machine-wide pressure at all (#4255 review r3).
  #   • SUSTAINED RUNAWAY → HARD refuse on its own, no corroboration needed. A
  #     process CPU-pegged for its ENTIRE long life (cpu-time/elapsed >= ratio
  #     AND elapsed >= min_elapsed) is the 07-07 zombie-ugrep shape: a single-
  #     core spinner never moves loadavg on a 14-core box, so the old
  #     load/memory corroboration MISSED the very incident this guard exists for.
  #   • hot AND system-pressured (load over ceiling OR memory at/above block
  #     level) → HARD refuse — catches multi-process saturation.
  #   • otherwise → ADVISORY (warn, proceed): a legitimate burst (a fresh
  #     rust-analyzer reindex below the min-elapsed floor, a bursty mdworker with
  #     a low lifetime ratio) must never block a deploy (#4255 review round 2).
  # The min-elapsed floor is what spares a just-started legitimate burst whose
  # short life makes the ratio trivially ~1.
  rel_binary="$(_preflight_release_binary)"
  target_pids="$(_preflight_deploy_target_pids || true)"
  while IFS="$(printf '\t')" read -r hpid hcpu hetime hcputime hcomm; do
    [ -n "$hpid" ] || continue
    desc="high-CPU process '${hcomm}' (pid ${hpid}, ${hcpu}% ps-avg, elapsed ${hetime}, cpu-time ${hcputime})"
    if _preflight_is_deploy_target "$hpid" "$hcomm" "$target_pids" "$rel_binary"; then
      advisory_hot+=("${desc} — DEPLOY TARGET (release dcserver); this deploy restarts it, so its load never blocks (#4255)")
    elif _preflight_is_sustained_runaway "$hetime" "$hcputime" "$runaway_ratio" "$runaway_min_elapsed"; then
      findings+=("${desc} — SUSTAINED runaway: CPU-pegged for >=${runaway_min_elapsed}s at >=${runaway_ratio}× of its lifetime (07-07 zombie shape)")
    elif [ "$system_pressured" = "1" ]; then
      findings+=("${desc} — contending while the machine is under system-wide load/memory pressure")
    else
      advisory_hot+=("${desc} >= ${high_cpu_pct}% (AGENTDESK_DEPLOY_HIGH_CPU_PCT)")
    fi
  done <<EOF
$(_preflight_high_cpu_processes "$high_cpu_pct")
EOF

  if [ "${#findings[@]}" -eq 0 ]; then
    # Uncorroborated, non-runaway hot process(es): advisory only — but PROCEED.
    if [ "${#advisory_hot[@]}" -gt 0 ]; then
      echo "⚠ [gate] high-CPU process(es) noted but not a sustained runaway and no corroborating load/memory pressure — advisory, proceeding:" >&2
      for hp in "${advisory_hot[@]}"; do
        echo "    - $hp" >&2
      done
    fi
    echo "▸ [gate] Resource pre-flight clear (load=${loadavg:-n/a}/${max_load:-skipped}, mem-pressure=${pressure:-n/a}/${max_pressure})"
    return 0
  fi

  if [ "$force" = "1" ]; then
    echo "⚠ [gate] Resource contention detected but AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=1 — proceeding anyway:" >&2
    for f in "${findings[@]}"; do
      echo "    - $f" >&2
    done
    return 0
  fi

  echo "🛑 [gate] Refusing release build — host resource contention detected (#4255):" >&2
  for f in "${findings[@]}"; do
    echo "    - $f" >&2
  done
  echo "  Two prior deploys were KILLED mid-build by exactly this (07-05 concurrent UE build, 07-07 runaway ugrep)." >&2
  echo "  Free the machine and retry, or set AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=1 to force through." >&2
  return 1
}
