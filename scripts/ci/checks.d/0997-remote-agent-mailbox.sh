if run_check contracts3 "Remote agent mailbox sidecar contracts"; then
# self-test-inputs: sidecars/remote-agent-mailbox/** .nvmrc docs/remote-agent-mailbox.md docs/design/remote-agent-sidecar-cautions.md
  npm exec --yes --package="node@$(cat .nvmrc)" --call 'npm --prefix sidecars/remote-agent-mailbox ci --ignore-scripts --no-audit --no-fund && npm --prefix sidecars/remote-agent-mailbox test'
fi
