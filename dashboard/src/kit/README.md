# Vendored agentdesk-ui-kit components

<!-- doc-path-refs: external src/kit/ -->

- Source commits per folder in `agentdesk-ui-kit`: `free/` at `3024685b30`, `pro/` at `3024685b30`, `screens/` synced through `3024685b30`, and `illustrations/` synced through `823a81fa00` (`src/kit/<free|pro|screens|illustrations>/*`).
- `free/` files are adapted from affectUI (MIT, see `free/LICENSE.affectui` and the root `NOTICE`). `pro/`, `screens/`, and `illustrations/` files are the kit's clean-room implementations written from public preview specs; they hold no affectUI Pro source.
- Files are copied verbatim — only relative import paths may change. Keep each file's attribution header; do not restyle them here (Tailwind rules do not apply to this folder).
- To update: select the source checkout explicitly using `--kit-repo <dir>` or `AGENTDESK_UI_KIT_DIR`, then re-copy the file with `git show <commit>:src/kit/<path>` from that kit commit, bump that folder's commit above, and re-run `npm run build`, `npx vitest run` and the affected e2e specs.
- Per-file imports: `pro/command-menu.tsx` from `b6d2ab1`, used by `components/CommandPalette.tsx` (⌘K); `pro/agent-state-machine.tsx`, `pro/breakdown-chart.tsx`, and `pro/gantt-timeline.tsx` synced from `8d013f6368` (`itismyfield/agentdesk-ui-kit` `main`).
- Iteration 3 vendored additions & refreshes from `764099e82b` (`itismyfield/agentdesk-ui-kit` `main`):
  - `pro/`: `pro/tool-calls-network.tsx`, `pro/agent-flame-graph.tsx`, `pro/token-budget.tsx`, `pro/handoff-relay.tsx`, `pro/tool-activity.tsx`, `pro/agent-time-split.tsx`, `pro/latency-range.tsx`, `pro/run-window.tsx`, `pro/decision-table.tsx`, `pro/provider-status.tsx`, `pro/pii-redaction.tsx`.
  - `pro/provider-status.tsx` re-vendored from `7efa6710f4` (labels, optional latency and history, `unknown` state).
  - `illustrations/`: `illustrations/model-orbit.tsx`.
  - `free/` refreshes: `free/tool-call-card-clean.tsx`, `free/thinking-loader-clean.tsx`, `free/message-actions-clean.tsx`.
- `free/dialog-clean.tsx` and `free/select-clean.tsx` carry the upstream fixes from `11fee972e6` (Escape in an open list closes only that list; lists never scroll sideways).
