#!/usr/bin/env bash
# #8339 S0 (temporary; remove when S5 lands): skip=1 relies on silent reattach,
# but an `agy -p` turn is a dcserver pipe child with nothing to reattach.
# Wait for in-flight antigravity turns only, bounded so a stuck turn cannot
# block the deploy. Reuses the caller's snapshot locals (dynamic scope).
# Known limit: a turn started between the last gate read and restart_pending
# publication is a check-then-act window no shell gate closes; S5 (ACP resume) does.
ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS=3600

# agy_active=unknown (no read has proven a count yet) is still pending.
_agy_pipe_turns_pending() {
  [ "${agy_active:-0}" = unknown ] || [ "${agy_active:-0}" -gt 0 ] 2>/dev/null
}

_wait_for_agy_pipe_turns_to_drain() {
  local scope="$1" port="$2" poll_secs="$3"
  local agy_waited=0 snap a f q r g
  _agy_pipe_turns_pending || return 0
  echo "DEPLOY_AGY_DRAIN_WAIT scope=${scope} agy_turns=${agy_active} max_wait=${ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS}s"
  while _agy_pipe_turns_pending && [ "$agy_waited" -lt "$ADK_AGY_PIPE_DRAIN_MAX_WAIT_SECS" ]; do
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
  if _agy_pipe_turns_pending; then
    echo "DEPLOY_AGY_DRAIN_TIMEOUT scope=${scope} agy_turns=${agy_active} waited=${agy_waited}s — treating as stuck, proceeding"
  else
    echo "▸ [gate] ${scope} in-flight agy turns ended (${agy_waited}s)"
  fi
  return 0
}

# An agy turn started after the first gate (e.g. during migrations) would be cut
# by restart_pending; recheck right before requesting it, with the same wait.
# $4 = agy turns the session gate saw (the foreign-turn override never covers them).
_recheck_agy_pipe_turns_before_restart() {
  # shellcheck disable=SC2034 # scopes the wait's writes (dynamic scope)
  local active=0 finalizing=0 queue_depth=0 runtime_active=0 agy_active=unknown snap g=""
  # A failed/empty first read (a here-doc read accepts an empty line) or -1 is
  # unknown — unless launchd says the job is not running (no pipe child to cut).
  if snap=$(health_turn_snapshot "$3") && [ -n "$snap" ]; then
    read -r _ _ _ _ g <<EOF
$snap
EOF
  elif [ "$(_launchd_job_state "$2")" = "not running" ]; then
    g=0
  fi
  case "$g" in ''|*[!0-9]*) ;; *) agy_active=$g ;; esac
  if [ "${4:-0}" -gt 0 ] && [ "$agy_active" != unknown ] && [ "$agy_active" -lt "$4" ]; then
    agy_active=$4
  fi
  _wait_for_agy_pipe_turns_to_drain "$1" "$3" 2
}
