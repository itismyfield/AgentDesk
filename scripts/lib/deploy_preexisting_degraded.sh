#!/usr/bin/env bash
# #8496: when the health gate fails only on degraded reasons the old runtime already
# reported, a rollback cannot clear them and the old binary may not read state the
# new one wrote. Keep the new binary then; any other failure still rolls back.

_deploy_degraded_before_blocking() {
    # The pre-restart body's blocking reasons under the same deploy policy. A reason
    # nonblocking then by structural proof is not a baseline once that proof is gone.
    local health_json="$1" ere blocking
    ere=$(_health_json_deploy_nonblocking_ere_for_body "$health_json" 1 1) || return 0
    blocking=$(_health_json_deploy_blocking_reasons "$health_json" "$ere")
    [ "$blocking" = unreadable_degraded_reasons ] || printf '%s' "$blocking"
}

_deploy_gate_body_is_serving_degraded() {
    local health_json="$1"
    [ "$(_health_json_status "$health_json")" = degraded ] || return 1
    _health_json_field_is_true "$health_json" db || return 1
    _health_json_field_is_true "$health_json" server_up || return 1
    _health_json_field_is_false "$health_json" dashboard_required \
        || _health_json_field_is_true "$health_json" dashboard
}

_deploy_reason_is_preexisting() {
    # Exact string equality: a tui_o reason is tui_o:<kind>:<channel>, so a match
    # means the same channel and the same kind, never a similar one.
    case ",$2," in *",$1,"*) return 0 ;; esac
    return 1
}

_deploy_keep_new_on_preexisting_degraded() {
    # $1 last gate body, $2 pre-restart blocking reasons. 0 keeps the new binary.
    local health_json="$1" before="$2" blocking="" new="" reason ere verdict=rollback
    if _deploy_gate_body_is_serving_degraded "$health_json" \
        && ere=$(_health_json_deploy_nonblocking_ere_for_body "$health_json" 1 1); then
        blocking=$(_health_json_deploy_blocking_reasons "$health_json" "$ere")
    fi
    case "$blocking" in
        ''|unreadable_degraded_reasons) new="${blocking:-not_a_serving_degraded_body}" ;;
        *)
            local IFS=','
            for reason in $blocking; do
                _deploy_reason_is_preexisting "$reason" "$before" || new="${new:+$new,}$reason"
            done
            ;;
    esac
    [ -z "$new" ] && verdict=keep-new
    echo "▸ [rollback-verdict] ${verdict} blocking=<${blocking:-none}> before=<${before:-none}> new=<${new:-none}>"
    [ "$verdict" = keep-new ]
}

_deploy_peer_kept_preexisting() {
    # $1 the body the primary just read from the peer; $2 and $3 the baseline and the
    # reader exemptions from this deploy's own peer log. The peer's keep-new is judged
    # again with the peer's own lists; a missing or malformed reader list exempts none.
    local readers="${3:-}" ids_re='^[0-9]+([|][0-9]+)*$'
    case "${2:-}" in kept:?*) ;; *) return 1 ;; esac
    [[ "$readers" == readers:* ]] && readers="${readers#readers:}" && [[ "$readers" =~ $ids_re ]] || readers=""
    DEPLOY_PREEXISTING_READER_CHANNEL_IDS="$readers" \
        _deploy_keep_new_on_preexisting_degraded "$1" "${2#kept:}" >/dev/null
}
