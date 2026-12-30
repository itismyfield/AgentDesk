import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import type { ClusterNode } from "../../api/clusterNodes";
import { SettingsMachineCard } from "./SettingsMachineCard";
import { machineProviderRows } from "./SettingsMachineModel";

vi.mock("./useMachineResourceHistory", () => ({
  useMachineResourceHistory: () => ({ data: [] }),
}));

const now = Date.parse("2026-09-23T00:00:30Z");
const node: ClusterNode = {
  instance_id: "runner-example", hostname: "Build runner", effective_role: "worker", role: "runner", status: "online",
  active_session_count: 0,
  capabilities: {
    execution_readiness: { os: "linux", arch: "aarch64", runtime_profile: "runner", observed_at_ms: now, expires_at_ms: now + 60_000, backends: ["process"],
      providers: { codex: { cli_installed: true, cli_usable: true }, antigravity: { cli_installed: false, cli_usable: false } } },
  },
  execution_readiness: { providers: { codex: { eligible: true, reasons: [] } } },
};
const render = (value = node, stale = false, sessionCountsUnavailable = false, open = true) => renderToStaticMarkup(
  <SettingsMachineCard node={value} now={now} stale={stale} sessionCountsUnavailable={sessionCountsUnavailable} open={open} onToggle={() => undefined} tr={(_ko, en) => en} />,
);

it("shows platform, canonical role and readiness from the selected device", () => {
  const html = render();
  expect(html).toContain("Runner");
  expect(html).not.toContain(">worker<");
  expect(html).toContain("Linux / aarch64");
  expect(html).toContain("Ready for new work");
  const missing = { ...node, capabilities: { ...node.capabilities, acp_node_missing: true } };
  expect(render(missing, false, false, false)).toContain("Official mode requires Node 22 or newer");
  expect(html).not.toContain("Official mode requires");
});

it("shows installed CLIs even without credentials and hides uninstalled providers and removed copy", () => {
  const html = render({ ...node, execution_readiness: { providers: {
    codex: { eligible: false, reasons: ["provider_credentials_missing"] },
    antigravity: { eligible: false, reasons: ["provider_cli_unavailable"] },
  } } });
  expect(html).toContain("Codex");
  expect(html).toContain("Local credentials missing");
  expect(html).not.toMatch(/antigravity/i);
  expect(html).not.toContain("Configured role");
  expect(html).not.toContain("The address is advertised");
  expect(html).not.toContain("remaining quota");
});

it("never offers healthy execution readiness on offline, expired, or stale nodes", () => {
  for (const html of [
    render({ ...node, status: "offline" }), render(node, true),
    render({ ...node, capabilities: { ...node.capabilities, execution_readiness: { ...node.capabilities.execution_readiness!, expires_at_ms: now } } }),
  ]) expect(html).not.toContain("Ready for new work");
});

it("explains a rejected old server without diagnosing an ordinary disconnect", () => {
  const offline = { ...node, status: "offline" };
  const blocked = { ...offline, capabilities: { ...node.capabilities, startup_failure: "schema_ahead" } };
  expect(render(blocked, false, false, false)).toContain("Outdated server version");
  expect(render(blocked)).toContain("Update the server on this machine");
  for (const html of [render(offline), render(blocked, true), render({ ...blocked, status: "online" })]) {
    expect(html).not.toContain("Outdated server version");
  }
});

it("keeps failed session summaries unknown", () => {
  expect(render(node, false, true)).toMatch(/Active sessions<\/dt><dd[^>]*>Unknown<\/dd>/);
  expect(render({ ...node, active_session_count: 2 })).toMatch(/Active sessions<\/dt><dd[^>]*>2<\/dd>/);
  expect(render()).not.toContain("Dispatches in transit");
});

it("prefers the check over the raw heartbeat when both were taken at the same moment", () => {
  const slow = { cli_installed: true, cli_usable: false, version: null, credential_present: null };
  const [row] = machineProviderRows({
    node: { ...node, capabilities: { ...node.capabilities, execution_readiness: { ...node.capabilities.execution_readiness!, providers: { codex: { ...slow, failure: "version_probe_timeout" } } } } },
    observation: { observed_at_ms: now, expires_at_ms: now + 60_000, providers: { codex: { ...slow, failure: "cli_timeout" } } },
    stale: false, now, tr: (_ko, en) => en,
  });
  expect(row.cli).toBe("CLI timed out");
});
