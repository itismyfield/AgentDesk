#!/usr/bin/env bash
set -u
port="${1:?usage: wait_desktop_handoffs.sh <port>}"
deadline=$((SECONDS + 600))
while :; do
  active=$(curl -s --max-time 3 -H "Origin: http://127.0.0.1:${port}" "http://127.0.0.1:${port}/api/handoffs" \
    | python3 -c 'import json, sys; print(int(json.load(sys.stdin)["active"]))' 2>/dev/null) || exit 0
  { [ "$active" -gt 0 ] && [ "$SECONDS" -lt "$deadline" ]; } || exit 0
  echo "▸ [gate] waiting for ${active} desktop handoff session(s) before restart"
  sleep 10
done
