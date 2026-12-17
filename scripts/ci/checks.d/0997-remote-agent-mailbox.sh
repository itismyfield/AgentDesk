if run_check contracts3 "Remote agent mailbox sidecar contracts"; then
  npm exec --yes --package="node@$(cat .nvmrc)" --call 'npm --prefix sidecars/remote-agent-mailbox ci --ignore-scripts --no-audit --no-fund && npm --prefix sidecars/remote-agent-mailbox test'
fi
