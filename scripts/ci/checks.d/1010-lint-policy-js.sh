if run_check lint "Policy JS unit tests"; then
(
  if ! command -v node >/dev/null || ! command -v npm >/dev/null; then
    pinned_node_version=$(<.nvmrc)
    if [[ $pinned_node_version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
      for node_bin in "${NVM_DIR:-${HOME:-}/.nvm}/versions/node/v$pinned_node_version/bin" /opt/homebrew/bin /usr/local/bin; do
        if [[ -x $node_bin/node && -x $node_bin/npm ]]; then
          export PATH="$node_bin:$PATH"
          break
        fi
      done
    fi
  fi
  if ! command -v node >/dev/null || ! command -v npm >/dev/null; then
    printf '%s\n' 'Policy JS tests require Node.js and npm. Install the Node.js version in .nvmrc or add its bin directory to PATH.' >&2
    exit 127
  fi
  npm run test:policies
)
fi
