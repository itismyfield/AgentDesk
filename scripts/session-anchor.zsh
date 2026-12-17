_adk_anchor_cli() {
  local helper=${ADK_SESSION_ANCHOR_HELPER:-}
  local python=${ADK_SESSION_ANCHOR_PYTHON:-python3}
  if [[ -z $helper ]]; then
    helper=$(command -v session-anchor.py) || return 127
  fi
  [[ -f $helper ]] || return 127
  command "$python" "$helper" "$@"
}
