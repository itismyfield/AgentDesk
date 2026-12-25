#!/bin/sh
export USER="${USER:-$(id -un)}"
exec python3 -B "$(dirname "$0")/lane_session.py" "$@"
