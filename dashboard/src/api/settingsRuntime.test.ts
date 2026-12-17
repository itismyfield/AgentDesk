import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { SettingsConfigEntriesResponse, SettingsConfigPatchResponse } from "./generated/dashboardResponses";

const fetchMock = vi.fn<typeof fetch>();
const json = (status: number, payload: unknown) => new Response(JSON.stringify(payload), { status, headers: { "Content-Type": "application/json" } });
const summary = {
  ok: true,
  status: "healthy",
  version: "2.4.1",
  db: true,
  dashboard: true,
  server_up: true,
  fully_recovered: true,
  cluster_standby: false,
  runtime_profile: "full",
  modules: null,
  dashboard_required: true,
  degraded: false,
  degraded_reasons: [],
  expired_relay_ledgers: [],
  idle_unobserved_relays: [],
  startup_status: "doctor_passed",
  startup_degraded: false,
  startup_degraded_reasons: [],
  latest_startup_doctor: null,
};
const detail = {
  ...summary,
  uptime_secs: 60,
  deferred_hooks: 0,
  queue_depth: 0,
  watcher_count: 0,
  recovery_duration: 0,
  providers: [
    { name: "claude", connected: true, active_turns: 0, queue_depth: 0, sessions: 0, restart_pending: false, last_turn_at: null },
  ],
};

// The 403 memo lives in module state, so each test starts from a fresh module.
async function load() {
  vi.resetModules();
  const http = await import("./httpClient");
  const toast = vi.fn();
  http.onApiError(toast);
  return { ...(await import("./settingsRuntime")), toast };
}
beforeEach(() => { fetchMock.mockReset(); vi.stubGlobal("fetch", fetchMock); });
afterEach(() => vi.unstubAllGlobals());
const urls = () => fetchMock.mock.calls.map(([url]) => String(url));

it("falls back to the public summary on 403 without a toast, and stops asking for detail", async () => {
  const { getHealthDetail, toast } = await load();
  fetchMock.mockImplementation(async (url) => String(url) === "/api/health/detail"
    ? json(403, { error: "auth_token required for non-loopback host" })
    : json(200, summary));

  const first = await getHealthDetail();
  expect(first).toMatchObject({ status: "healthy", publicOnly: "forbidden", providers: [] });
  const second = await getHealthDetail();
  expect(second.publicOnly).toBe("forbidden");
  expect(urls()).toEqual(["/api/health/detail", "/api/health", "/api/health"]);
  expect(toast).not.toHaveBeenCalled();
});

it("keeps asking for detail after a transient failure and marks the summary as a fallback", async () => {
  const { getHealthDetail } = await load();
  let detailUp = false;
  fetchMock.mockImplementation(async (url) => String(url) === "/api/health/detail"
    ? detailUp ? json(200, detail) : json(400, { error: "bad gateway config" })
    : json(200, summary));

  expect((await getHealthDetail()).publicOnly).toBe("failed");
  detailUp = true;
  const recovered = await getHealthDetail();
  expect(recovered.publicOnly).toBeUndefined();
  expect(recovered.uptime_secs).toBe(60);
  expect(urls().at(-1)).toBe("/api/health/detail");
});

it("asks for detail again after the tab credential changes", async () => {
  const { getHealthDetail } = await load();
  const { beginAuthentication } = await import("./authState");
  fetchMock.mockImplementation(async (url) => String(url) === "/api/health/detail"
    ? json(403, { error: "auth_token required for non-loopback host" })
    : json(200, summary));

  await getHealthDetail();
  fetchMock.mockClear();
  beginAuthentication("rotated-token");
  await getHealthDetail();
  expect(urls()[0]).toBe("/api/health/detail");
});

it("rejects an invalid public response when authenticated health is unavailable", async () => {
  const { getHealthDetail } = await load();
  fetchMock.mockImplementation(async (url) => String(url) === "/api/health/detail"
    ? json(403, { error: "auth_token required" })
    : json(200, { ...summary, fully_recovered: "yes" }));
  await expect(getHealthDetail()).rejects.toThrow();
});

it("keeps wire default and nullable metadata in the typed config list and patch", async () => {
  const { getSettingsConfig, patchSettingsConfig } = await load();
  const list: SettingsConfigEntriesResponse = { entries: [{
    key: "context_compact_percent", value: null, category: "context", label_ko: "압축", label_en: "Compact",
    description_ko: "", default: "60", baseline: "60", baseline_source: null,
    override_active: false, editable: true, restart_behavior: "clear-on-restart",
  }] };
  const patch: SettingsConfigPatchResponse = { ok: true, updated: 1, rejected: [] };
  fetchMock.mockResolvedValueOnce(json(200, list)).mockResolvedValueOnce(json(200, patch));
  await expect(getSettingsConfig()).resolves.toEqual(list);
  await expect(patchSettingsConfig({ context_compact_percent: "80" })).resolves.toEqual(patch);
});
