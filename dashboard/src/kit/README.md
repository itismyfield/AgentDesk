# Vendored agentdesk-ui-kit components

<!-- doc-path-refs: external src/kit/ -->

- Source commits per folder in `agentdesk-ui-kit`: `free/` at `3024685b30` and `pro/` at `3024685b30` (`src/kit/<free|pro>/*`).
- `free/` files are adapted from affectUI (MIT, see `free/LICENSE.affectui` and the root `NOTICE`). `pro/` files are the kit's clean-room implementations written from public preview specs; they hold no affectUI Pro source.
- Files start as copies of the kit source. Demo code, unused exports and unused types are removed here, and small fixes made in this repository stay in its git history, so a file can differ from its kit commit. Keep each file's attribution header; do not restyle them here (Tailwind rules do not apply to this folder).
- To update: select the source checkout explicitly using `--kit-repo <dir>` or `AGENTDESK_UI_KIT_DIR`, then re-copy the file with `git show <commit>:src/kit/<path>` from that kit commit, bump that folder's commit above, and re-run `npm run build`, `npx vitest run` and the affected e2e specs.
- Sync review against local `agentdesk-ui-kit` main at `2c7fad8ca4`. The used components already carry the applicable kit changes, including button label sizing, segmented-control width, agent-timing compact spans, breakdown-chart narrow layout, and usage-meter pace. Date Picker is absent from the dashboard vendor set.
- Per-file imports: `pro/command-menu.tsx` from `b6d2ab1`, used by `components/CommandPalette.tsx` (⌘K); `pro/breakdown-chart.tsx` synced from `8d013f6368` (`itismyfield/agentdesk-ui-kit` `main`).
- `pro/token-budget.tsx` vendored from `764099e82b` (`itismyfield/agentdesk-ui-kit` `main`).
- `free/dialog-clean.tsx` and `free/select-clean.tsx` carry the upstream fixes from `11fee972e6` (Escape in an open list closes only that list; lists never scroll sideways).
- `pro/workflow-run-timeline.tsx` is the clean-room component copied from `agentdesk-ui-kit` at `11fee972e6`, without its demo.
- `pro/workflow-canvas.tsx` and `pro/workflow-settings.tsx` copied verbatim from `itismyfield/agentdesk-ui-kit` at `d8a98a95382dfeed2a9dc5ae97da88ddd7ca9379`.
