#!/usr/bin/env bash

_cleanup_owned_pg_tunnel_preflight() {
    local pid="${PG_TUNNEL_PREFLIGHT_PID:-}" attempts=0
    if [ -n "$pid" ]; then
        if kill -0 "$pid" 2>/dev/null; then
            kill -TERM "$pid" 2>/dev/null || true
            while kill -0 "$pid" 2>/dev/null && [ "$attempts" -lt 25 ]; do
                sleep 0.2
                attempts=$((attempts + 1))
            done
            if kill -0 "$pid" 2>/dev/null; then
                kill -KILL "$pid" 2>/dev/null || true
            fi
        fi
        wait "$pid" 2>/dev/null || true
    fi
    PG_TUNNEL_PREFLIGHT_PID=""
    _cleanup_pg_tunnel_probe_files
}

_cleanup_pg_tunnel_probe_files() {
    [ -z "${PG_TUNNEL_PREFLIGHT_CONNINFO_DIR:-}" ] || rm -rf "$PG_TUNNEL_PREFLIGHT_CONNINFO_DIR" 2>/dev/null || true
    [ -z "${PG_TUNNEL_PREFLIGHT_PASSWORD_FILE:-}" ] || rm -f "$PG_TUNNEL_PREFLIGHT_PASSWORD_FILE" 2>/dev/null || true
    PG_TUNNEL_PREFLIGHT_CONNINFO_DIR=""
    PG_TUNNEL_PREFLIGHT_PASSWORD_FILE=""
}

_reset_pg_tunnel_rollback_state() {
    PG_TUNNEL_ROLLBACK_ARMED=0
    PG_TUNNEL_ROLLBACK_DIR=""
    PG_TUNNEL_ROLLBACK_JOB_LOADED=0
    PG_TUNNEL_ROLLBACK_MANUAL_KIND="none"
    PG_TUNNEL_ROLLBACK_MANUAL_CONFIG=""
    PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE=""
    PG_TUNNEL_ROLLBACK_RESTORE_CONFIG=0
}

_pg_tunnel_config_target() {
    (
        # shellcheck disable=SC1090
        . "$1" >/dev/null 2>&1 || exit 1
        printf '%s\n' "${PG_TUNNEL_SSH_TARGET:-${PG_TUNNEL_HOST:-}}"
    )
}

_pg_canonical_listener_absent() {
    command -v lsof >/dev/null 2>&1 || return 1
    ! lsof -nP -a -iTCP@127.0.0.1:15432 -sTCP:LISTEN >/dev/null 2>&1
}

_pg_wait_canonical_listener_absent() {
    local attempt=0
    while [ "$attempt" -lt 25 ]; do
        _pg_canonical_listener_absent && return 0
        sleep 0.2
        attempt=$((attempt + 1))
    done
    return 1
}

_pg_report_rollback_recovery() {
    local backup=${1:-unknown}
    echo "⚠ PG tunnel rollback incomplete; recovery material retained at $backup" >&2
    echo "  Manual recovery: clear the canonical :15432 listener, inspect state, then restore" >&2
    echo "  the saved wrapper/plist and restart the prior launchd or manual tunnel." >&2
}

_rollback_pg_tunnel_migration() {
    local domain="${PG_TUNNEL_LAUNCHD_DOMAIN:-}" bin="${PG_TUNNEL_BIN:-}"
    local plist="${PG_TUNNEL_PLIST_PATH:-}" backup="${PG_TUNNEL_ROLLBACK_DIR:-}"
    local restore_ok=1 readiness_ok=0
    [ "${PG_TUNNEL_ROLLBACK_ARMED:-0}" = 1 ] || return 0
    if [ -z "$domain" ] || [ -z "$bin" ] || [ -z "$plist" ] || [ -z "$backup" ]; then
        echo "✗ PG tunnel rollback state is incomplete" >&2
        _pg_report_rollback_recovery "${backup:-unknown}"
        return 1
    fi

    echo "↩ Restoring previous PG tunnel state..." >&2
    launchctl bootout "$domain/${PG_TUNNEL_LABEL:-com.agentdesk.pg-tunnel}" 2>/dev/null || true
    if ! _pg_wait_canonical_listener_absent; then
        echo "✗ New PG tunnel listener survived rollback bootout; refusing restore bind race" >&2
        _pg_report_rollback_recovery "$backup"
        return 1
    fi
    if [ -e "$backup/wrapper" ]; then
        if ! install -m 0755 "$backup/wrapper" "$bin" 2>/dev/null; then
            echo "✗ Failed to restore PG tunnel wrapper" >&2
            restore_ok=0
        fi
    elif ! rm -f "$bin" 2>/dev/null; then
        echo "✗ Failed to remove newly installed PG tunnel wrapper" >&2
        restore_ok=0
    fi
    if [ -e "$backup/plist" ]; then
        if ! cp -p "$backup/plist" "$plist.tmp" 2>/dev/null \
          || ! mv -f "$plist.tmp" "$plist" 2>/dev/null; then
            echo "✗ Failed to restore PG tunnel launchd plist" >&2
            restore_ok=0
        fi
    elif ! rm -f "$plist" "$plist.tmp" 2>/dev/null; then
        echo "✗ Failed to remove newly installed PG tunnel launchd plist" >&2
        restore_ok=0
    fi

    if [ "$restore_ok" = 1 ] && [ "${PG_TUNNEL_ROLLBACK_RESTORE_CONFIG:-0}" = 1 ]; then
        if ! mv -f "${PG_TUNNEL_CONFIG:-}" "${PG_TUNNEL_CONFIG:-}.rejected" 2>/dev/null \
          || ! cp -p "$backup/config" "${PG_TUNNEL_CONFIG:-}" 2>/dev/null; then
            echo "✗ Failed to restore the previous PG tunnel target config" >&2
            restore_ok=0
        else
            echo "↩ PG tunnel config restored to the previous target; the new one is at ${PG_TUNNEL_CONFIG}.rejected" >&2
        fi
    fi

    if [ "$restore_ok" = 1 ]; then
        if [ "${PG_TUNNEL_ROLLBACK_JOB_LOADED:-0}" = 1 ]; then
            if [ ! -f "$plist" ] \
              || ! launchctl bootstrap "$domain" "$plist" 2>/dev/null \
              || ! launchctl kickstart -k "$domain/${PG_TUNNEL_LABEL:-com.agentdesk.pg-tunnel}" 2>/dev/null; then
                echo "✗ Failed to restart previous PG tunnel launchd job" >&2
                restore_ok=0
            fi
        elif [ "${PG_TUNNEL_ROLLBACK_MANUAL_KIND:-none}" != none ]; then
            if [ ! -x "${PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE:-}" ] \
              || [ ! -r "${PG_TUNNEL_ROLLBACK_MANUAL_CONFIG:-}" ] \
              || ! "$PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE" --restore-canonical \
                    "$PG_TUNNEL_ROLLBACK_MANUAL_CONFIG" \
                    "$PG_TUNNEL_ROLLBACK_MANUAL_KIND" >/dev/null 2>&1; then
                echo "✗ Failed to restart previous manual PG tunnel" >&2
                restore_ok=0
            fi
        fi
    fi

    if [ "$restore_ok" = 1 ]; then
        if [ "${PG_TUNNEL_ROLLBACK_JOB_LOADED:-0}" = 1 ]; then
            if _pg_sql_probe 15432 12; then
                readiness_ok=1
            else
                echo "✗ Restored PG tunnel did not become SQL-ready on :15432 after launchd throttle window" >&2
            fi
            _cleanup_owned_pg_tunnel_preflight
        elif [ "${PG_TUNNEL_ROLLBACK_MANUAL_KIND:-none}" != none ]; then
            if _pg_sql_probe 15432; then
                readiness_ok=1
            else
                echo "✗ Restored PG tunnel did not become SQL-ready on :15432" >&2
            fi
            _cleanup_owned_pg_tunnel_preflight
        elif _pg_wait_canonical_listener_absent; then
            readiness_ok=1
        else
            echo "✗ Restored no-tunnel state still has a listener on :15432" >&2
        fi
    fi
    if [ "$restore_ok" = 1 ] && [ "$readiness_ok" = 1 ]; then
        if rm -rf "$backup" 2>/dev/null; then
            _reset_pg_tunnel_rollback_state
            echo "✓ Previous PG tunnel state restored and verified" >&2
            return 0
        fi
        echo "✗ Previous PG tunnel state is verified but rollback backup cleanup failed" >&2
    fi
    _pg_report_rollback_recovery "$backup"
    return 1
}

_pg_xml_escape() {
    local s=$1
    s=${s//&/\&amp;}
    s=${s//</\&lt;}
    s=${s//>/\&gt;}
    s=${s//\"/\&quot;}
    s=${s//\'/\&apos;}
    printf '%s' "$s"
}

_render_pg_tunnel_plist() {
    local label_x bin_x config_x root_x
    label_x=$(_pg_xml_escape "$PG_TUNNEL_LABEL") || return 1
    bin_x=$(_pg_xml_escape "$PG_TUNNEL_BIN") || return 1
    config_x=$(_pg_xml_escape "$PG_TUNNEL_CONFIG") || return 1
    root_x=$(_pg_xml_escape "$ADK_REL") || return 1
    cat <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label_x</string>
  <key>ProgramArguments</key>
  <array>
    <string>$bin_x</string>
    <string>$config_x</string>
    <string>-N</string>
    <string>-T</string>
    <string>-o</string><string>BatchMode=yes</string>
    <string>-o</string><string>ConnectTimeout=5</string>
    <string>-o</string><string>ServerAliveInterval=4</string>
    <string>-o</string><string>ServerAliveCountMax=2</string>
    <string>-o</string><string>ExitOnForwardFailure=yes</string>
    <string>-L</string><string>127.0.0.1:15432:/tmp/.s.PGSQL.5432</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>2</integer>
  <key>SoftResourceLimits</key>
  <dict>
    <key>NumberOfFiles</key>
    <integer>16384</integer>
  </dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>$root_x/logs/pg-tunnel.launchd.out.log</string>
  <key>StandardErrorPath</key><string>$root_x/logs/pg-tunnel.launchd.err.log</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>AGENTDESK_ROOT_DIR</key><string>$root_x</string>
  </dict>
</dict>
</plist>
PLIST_EOF
}

_install_pg_tunnel_plist() {
    mkdir -p "$HOME/Library/LaunchAgents" || return 1
    _render_pg_tunnel_plist > "$PG_TUNNEL_PLIST_PATH.tmp" || return 1
    mv -f "$PG_TUNNEL_PLIST_PATH.tmp" "$PG_TUNNEL_PLIST_PATH" || return 1
}

_pg_write_probe_conninfo() {
    local local_port=$1 output_dir=$2 password_output=$3
    local config_path
    command -v ruby >/dev/null 2>&1 || return 1
    if [ -n "${DATABASE_URL:-}" ]; then
        DATABASE_URL="$DATABASE_URL" ruby -ruri - "$local_port" "$output_dir" "$password_output" \
            2>/dev/null <<'RUBY'
port, output_dir, password_output = ARGV
uri = URI.parse(ENV.fetch("DATABASE_URL"))
raise "unsupported database URL scheme" unless %w[postgres postgresql].include?(uri.scheme)
decode = ->(value) { URI::DEFAULT_PARSER.unescape(value.to_s) }
host = uri.hostname.to_s
user = decode.call(uri.user)
name = decode.call(uri.path.to_s.sub(%r{\A/}, ""))
password = decode.call(uri.password) if uri.password
option_env = {
  "application_name" => "PGAPPNAME",
  "channel_binding" => "PGCHANNELBINDING",
  "client_encoding" => "PGCLIENTENCODING",
  "connect_timeout" => "PGCONNECT_TIMEOUT",
  "fallback_application_name" => "PGAPPNAME",
  "gssencmode" => "PGGSSENCMODE",
  "krbsrvname" => "PGKRBSRVNAME",
  "options" => "PGOPTIONS",
  "require_auth" => "PGREQUIREAUTH",
  "sslcert" => "PGSSLCERT",
  "sslcrl" => "PGSSLCRL",
  "sslcrldir" => "PGSSLCRLDIR",
  "sslkey" => "PGSSLKEY",
  "sslmode" => "PGSSLMODE",
  "sslrootcert" => "PGSSLROOTCERT",
  "ssl_max_protocol_version" => "PGSSLMAXPROTOCOLVERSION",
  "ssl_min_protocol_version" => "PGSSLMINPROTOCOLVERSION",
  "target_session_attrs" => "PGTARGETSESSIONATTRS"
}
fields = {}
uri.query.to_s.split("&", -1).each do |pair|
  next if pair.empty?
  encoded_key, encoded_value = pair.split("=", 2)
  key = decode.call(encoded_key)
  value = decode.call(encoded_value)
  case key
  when "password"
    password = value
  when "user"
    user = value
  when "dbname"
    name = value
  when "host", "hostaddr", "port"
    next
  else
    env_name = option_env[key]
    fields[env_name] = value if env_name
  end
end
raise "database host, user, or name missing" if host.empty? || user.empty? || name.empty?
fields.merge!("PGHOST" => host, "PGHOSTADDR" => "127.0.0.1",
              "PGPORT" => Integer(port, 10).to_s,
              "PGUSER" => user, "PGDATABASE" => name)
raise "NUL is not allowed in PostgreSQL settings" if fields.values.any? { |value| value.include?("\0") }
fields.each do |env_name, value|
  File.open(File.join(output_dir, env_name), File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write(value)
  end
end
if password
  raise "NUL is not allowed in PostgreSQL password" if password.include?("\0")
  escape = lambda do |value|
    value.to_s.gsub("\\") { "\\\\" }.gsub(":") { "\\:" }
  end
  File.open(password_output, File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write([host, port, name, user, password].map { |value| escape.call(value) }.join(":") + "\n")
  end
end
RUBY
        return $?
    fi
    config_path="$(_release_config_path)" || return 1
    [ -r "$config_path" ] || return 1
    ruby -ryaml - "$config_path" "$local_port" "$output_dir" "$password_output" \
        2>/dev/null <<'RUBY'
config_path, port, output_dir, password_output = ARGV
config = YAML.safe_load(File.read(config_path), aliases: true) || {}
db = config.fetch("database", {})
raise "database disabled" unless db["enabled"] == true
host = db.fetch("host", "127.0.0.1").to_s
user = db.fetch("user", "agentdesk").to_s
name = db.fetch("dbname", "agentdesk").to_s
raise "database host, user, or name missing" if host.empty? || user.empty? || name.empty?
fields = { "PGHOST" => host, "PGHOSTADDR" => "127.0.0.1",
           "PGPORT" => Integer(port, 10).to_s,
           "PGUSER" => user, "PGDATABASE" => name }
raise "NUL is not allowed in PostgreSQL settings" if fields.values.any? { |value| value.include?("\0") }
fields.each do |env_name, value|
  File.open(File.join(output_dir, env_name), File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write(value)
  end
end
if db.key?("password") && !db["password"].nil?
  password = db["password"].to_s
  raise "NUL is not allowed in PostgreSQL password" if password.include?("\0")
  escape = lambda do |value|
    value.to_s.gsub("\\") { "\\\\" }.gsub(":") { "\\:" }
  end
  File.open(password_output, File::WRONLY | File::CREAT | File::TRUNC, 0o600) do |file|
    file.write([host, port, name, user, password].map { |value| escape.call(value) }.join(":") + "\n")
  end
end
RUBY
}

_pg_psql_bin() {
    if type -P psql; then
        return 0
    fi
    [ -x "$PG_PSQL_FALLBACK" ] || return 1
    echo "  psql not on PATH; using $PG_PSQL_FALLBACK" >&2
    printf '%s\n' "$PG_PSQL_FALLBACK"
}

_pg_sql_probe() {
    local rc=0
    _pg_run_sql_probe "$@" || rc=$?
    _cleanup_pg_tunnel_probe_files
    return "$rc"
}

_pg_run_sql_probe() {
    local local_port=$1 minimum_wait_secs=${2:-5} conninfo_dir password_file psql_bin
    local attempt=0 max_attempts name value connect_timeout_seen=0 reason tunnel_process=unknown
    local -a psql_env=(env -u DATABASE_URL)
    local -a clear_names=(
        PGAPPNAME PGCHANNELBINDING PGCLIENTENCODING PGCONNECT_TIMEOUT PGDATABASE
        PGGSSENCMODE PGHOST PGHOSTADDR PGKEEPALIVES PGKEEPALIVESCOUNT
        PGKEEPALIVESIDLE PGKEEPALIVESINTERVAL PGKRBSRVNAME PGLOADBALANCEHOSTS
        PGOPTIONS PGPASSFILE PGPASSWORD PGPORT PGREQUIREAUTH PGSERVICE
        PGSERVICEFILE PGSSLCERT PGSSLCRL PGSSLCRLDIR PGSSLKEY
        PGSSLMAXPROTOCOLVERSION PGSSLMINPROTOCOLVERSION PGSSLMODE
        PGSSLNEGOTIATION PGSSLROOTCERT PGTARGETSESSIONATTRS PGTCPUSER_TIMEOUT
        PGUSER
    )
    local -a conninfo_names=(
        PGAPPNAME PGCHANNELBINDING PGCLIENTENCODING PGCONNECT_TIMEOUT
        PGGSSENCMODE PGHOST PGHOSTADDR PGKRBSRVNAME PGOPTIONS PGPORT
        PGREQUIREAUTH PGSSLCERT PGSSLCRL PGSSLCRLDIR PGSSLKEY
        PGSSLMAXPROTOCOLVERSION PGSSLMINPROTOCOLVERSION PGSSLMODE
        PGSSLROOTCERT PGTARGETSESSIONATTRS PGUSER PGDATABASE
    )
    psql_bin=$(_pg_psql_bin) || { echo "  psql not found on PATH or at $PG_PSQL_FALLBACK" >&2; return 1; }
    for name in "${clear_names[@]}"; do
        psql_env+=(-u "$name")
    done
    conninfo_dir=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-pg-probe.XXXXXX") || return 1
    PG_TUNNEL_PREFLIGHT_CONNINFO_DIR="$conninfo_dir"
    password_file=$(mktemp "${TMPDIR:-/tmp}/agentdesk-pgpass.XXXXXX") || return 1
    PG_TUNNEL_PREFLIGHT_PASSWORD_FILE="$password_file"
    chmod 700 "$conninfo_dir" || return 1
    chmod 600 "$password_file" || return 1
    _pg_write_probe_conninfo "$local_port" "$conninfo_dir" "$password_file" || return 1
    for name in "${conninfo_names[@]}"; do
        if [ -f "$conninfo_dir/$name" ]; then
            value=$(<"$conninfo_dir/$name")
            psql_env+=("$name=$value")
            [ "$name" != PGCONNECT_TIMEOUT ] || connect_timeout_seen=1
        fi
    done
    if [ "$connect_timeout_seen" = 0 ]; then
        psql_env+=("PGCONNECT_TIMEOUT=5")
    fi
    psql_env+=("PGPASSFILE=$password_file" LC_ALL=C)
    max_attempts=$((minimum_wait_secs * 4))
    [ "$max_attempts" -ge 20 ] || max_attempts=20
    while [ "$attempt" -lt "$max_attempts" ]; do
        if reason=$(
            "${psql_env[@]}" "$psql_bin" --no-psqlrc -v ON_ERROR_STOP=1 -Atqc 'SELECT 1' 2>&1 >/dev/null |
                LC_ALL=C awk 'NR == 1 {
                    line = tolower($0)
                    if (line ~ /authentication failed|no password supplied|no pg_hba.conf entry/) reason = "authentication failed"
                    else if (line ~ /connection refused/) reason = "connection refused"
                    else if (line ~ /timeout expired|timed out/) reason = "connection timed out"
                    else if (line ~ /server closed the connection|connection reset/) reason = "connection closed"
                    else if (line ~ /no such file or directory|could not translate host name/) reason = "endpoint unavailable"
                    else {
                        reason = $0
                        gsub(/[A-Za-z][A-Za-z0-9+.-]*:\/\/[^ ]*/, "***", reason)
                        gsub(/"[^"]*"/, "\"***\"", reason)
                        gsub(/[Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd] *= *(\047[^\047]*\047|[^ ]*)/, "password=***", reason)
                    }
                } END { print reason ? reason : "unclassified error" }'
            exit "${PIPESTATUS[0]}"
        ); then
            return 0
        fi
        sleep 0.25
        attempt=$((attempt + 1))
    done
    if [ -n "${PG_TUNNEL_PREFLIGHT_PID:-}" ]; then
        if kill -0 "$PG_TUNNEL_PREFLIGHT_PID" 2>/dev/null; then tunnel_process=alive; else tunnel_process=dead; fi
    fi
    printf 'PostgreSQL SELECT 1 failed: psql=%s; tunnel_process=%s\n' "${reason:-unclassified error}" "$tunnel_process" >&2
    return 1
}

_migrate_pg_tunnel_before_release_stop() {
    local probe_port canonical_kind wrapper_source="$REPO/scripts/pg_tunnel.sh"
    local running_target config_target
    [ -f "$PG_TUNNEL_CONFIG" ] || {
        echo "▸ PG tunnel config absent: $PG_TUNNEL_CONFIG"
        echo "  Supervisor NOT armed on this node (machine-local node gate)."
        return 0
    }
    [ -x "$wrapper_source" ] || { echo "✗ PG tunnel wrapper missing: $wrapper_source"; return 1; }
    "$wrapper_source" --check-config "$PG_TUNNEL_CONFIG" || {
        echo "✗ PG tunnel config invalid: $PG_TUNNEL_CONFIG"
        return 1
    }

    if [ -x "$PG_TUNNEL_BIN" ] \
      && cmp -s "$wrapper_source" "$PG_TUNNEL_BIN" \
      && cmp -s "$PG_TUNNEL_PLIST_PATH" <(_render_pg_tunnel_plist) \
      && launchctl print "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL" >/dev/null 2>&1 \
      && canonical_kind=$("$wrapper_source" --canonical-kind) \
      && [ "$canonical_kind" = unix ] \
      && "$wrapper_source" --canonical-target-matches "$PG_TUNNEL_CONFIG" \
      && _pg_sql_probe 15432 1; then
        echo "✓ Existing PG tunnel is unchanged and SQL-ready"
        return 0
    fi

    probe_port=$((20000 + ($$ % 20000)))
    echo "▸ Proving remote PostgreSQL Unix-socket route on alternate port..."
    "$wrapper_source" --probe-remote "$PG_TUNNEL_CONFIG" "$probe_port" \
        >/dev/null 2>&1 &
    PG_TUNNEL_PREFLIGHT_PID=$!
    if ! _pg_sql_probe "$probe_port"; then
        echo "✗ Remote PostgreSQL Unix-socket SQL probe failed"
        _cleanup_owned_pg_tunnel_preflight
        return 1
    fi
    _cleanup_owned_pg_tunnel_preflight

    PG_TUNNEL_ROLLBACK_DIR=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-pg-rollback.XXXXXX") || return 1
    if [ -e "$PG_TUNNEL_BIN" ] \
      && ! cp -p "$PG_TUNNEL_BIN" "$PG_TUNNEL_ROLLBACK_DIR/wrapper"; then
        echo "✗ Failed to snapshot existing PG tunnel wrapper"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    if [ -e "$PG_TUNNEL_PLIST_PATH" ] \
      && ! cp -p "$PG_TUNNEL_PLIST_PATH" "$PG_TUNNEL_ROLLBACK_DIR/plist"; then
        echo "✗ Failed to snapshot existing PG tunnel launchd plist"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    if ! cp -p "$PG_TUNNEL_CONFIG" "$PG_TUNNEL_ROLLBACK_DIR/config"; then
        echo "✗ Failed to snapshot PG tunnel machine config"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    PG_TUNNEL_ROLLBACK_WRAPPER_SOURCE="$wrapper_source"
    PG_TUNNEL_ROLLBACK_MANUAL_CONFIG="$PG_TUNNEL_ROLLBACK_DIR/config"
    PG_TUNNEL_ROLLBACK_JOB_LOADED=0
    PG_TUNNEL_ROLLBACK_MANUAL_KIND="none"
    if launchctl print "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL" >/dev/null 2>&1; then
        if [ ! -f "$PG_TUNNEL_ROLLBACK_DIR/wrapper" ] \
          || [ ! -f "$PG_TUNNEL_ROLLBACK_DIR/plist" ]; then
            echo "✗ Loaded PG tunnel job lacks restorable wrapper/plist snapshots"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
        fi
        PG_TUNNEL_ROLLBACK_JOB_LOADED=1
    else
        if ! PG_TUNNEL_ROLLBACK_MANUAL_KIND=$(
            "$wrapper_source" --canonical-kind 2>/dev/null
        ); then
            echo "✗ Failed to snapshot existing manual PG tunnel state"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
        fi
        case "$PG_TUNNEL_ROLLBACK_MANUAL_KIND" in
            none|tcp|unix) ;;
            *)
                echo "✗ Refusing unknown PG tunnel rollback kind"
                rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
                _reset_pg_tunnel_rollback_state
                return 1
                ;;
        esac
    fi
    if ! running_target=$("$wrapper_source" --canonical-target 2>/dev/null) \
      || ! config_target=$(_pg_tunnel_config_target "$PG_TUNNEL_CONFIG"); then
        echo "✗ Failed to snapshot the running PG tunnel target"
        rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
        _reset_pg_tunnel_rollback_state
        return 1
    fi
    case "$running_target" in
        -*|*[!A-Za-z0-9_.:@-]*)
            echo "✗ Refusing an unsafe running PG tunnel target"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
            ;;
    esac
    if [ -n "$running_target" ] && [ "$running_target" != "$config_target" ]; then
        if ! printf '\nPG_TUNNEL_SSH_TARGET=%s\n' "$running_target" \
            >> "$PG_TUNNEL_ROLLBACK_DIR/config"; then
            echo "✗ Failed to record the running PG tunnel target"
            rm -rf "$PG_TUNNEL_ROLLBACK_DIR" 2>/dev/null || true
            _reset_pg_tunnel_rollback_state
            return 1
        fi
        PG_TUNNEL_ROLLBACK_RESTORE_CONFIG=1
        echo "▸ PG tunnel target changes from $running_target to $config_target"
    fi
    PG_TUNNEL_ROLLBACK_ARMED=1
    echo "▸ PG tunnel rollback armed; recovery material: $PG_TUNNEL_ROLLBACK_DIR"

    install -m 0755 "$wrapper_source" "$PG_TUNNEL_BIN" || return 1
    _install_pg_tunnel_plist || return 1
    xattr -d com.apple.quarantine "$PG_TUNNEL_PLIST_PATH" 2>/dev/null || true
    launchctl bootout "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL" 2>/dev/null || true
    if ! "$wrapper_source" --take-over-canonical; then
        echo "✗ Failed to synchronously take over the canonical PG tunnel"
        return 1
    fi
    if ! _pg_wait_canonical_listener_absent; then
        echo "✗ Canonical PG tunnel listener survived synchronous takeover"
        return 1
    fi
    if ! launchctl bootstrap "$PG_TUNNEL_LAUNCHD_DOMAIN" "$PG_TUNNEL_PLIST_PATH"; then
        echo "✗ PG tunnel bootstrap failed"
        return 1
    fi
    if ! launchctl kickstart -k "$PG_TUNNEL_LAUNCHD_DOMAIN/$PG_TUNNEL_LABEL"; then
        echo "✗ PG tunnel kickstart failed"
        return 1
    fi
    echo "▸ Proving canonical PostgreSQL tunnel readiness on :15432..."
    if ! _pg_sql_probe 15432 12; then
        echo "✗ Canonical PostgreSQL tunnel SQL readiness failed"
        return 1
    fi

    rm -rf "$PG_TUNNEL_ROLLBACK_DIR" || return 1
    _reset_pg_tunnel_rollback_state
    echo "✓ PG tunnel migrated and SQL-ready before release stop"
}
