// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { beginAuthentication, getAuthSnapshot, requireAuthentication } from "../api/authState";
import { HomeUsageCard } from "./home/HomeActivityCards";
import OnboardingWizard from "./OnboardingWizard";
import SettingsView from "./SettingsView";
import { useRuntimeConfigDraft } from "./settings/useSettingsDrafts";
import { StatsAccountLimits } from "./stats/StatsAccountLimits";

const TOKEN = "tab-only-token";
type Reply = { status?: number; body: unknown };
type Handler = (init: RequestInit) => Reply | Promise<Reply>;
type Call = { key: string; authorization: string | null; body?: unknown };

let routes: Record<string, Handler> = {};
let calls: Call[] = [];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const ok = (body: unknown): Handler => () => ({ body });
const t = (text: { en: string }) => text.en;

function serve(table: Record<string, Handler>) {
  routes = table;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit = {}) => {
    const key = `${(init.method ?? "GET").toUpperCase()} ${url}`;
    const authorization = new Headers(init.headers).get("Authorization");
    calls.push({ key, authorization, body: typeof init.body === "string" ? JSON.parse(init.body) : undefined });
    const reply: Reply = authorization === `Bearer ${TOKEN}`
      ? await (routes[key]?.(init) ?? { body: {} })
      : { status: 401, body: { error: "unauthorized", message: "Bearer token required" } };
    return new Response(JSON.stringify(reply.body), { status: reply.status ?? 200 });
  }));
}

function callsTo(key: string) {
  return calls.filter((call) => call.key === key);
}

function expectBearer(key: string) {
  const matching = callsTo(key);
  expect(matching.length, key).toBeGreaterThan(0);
  expect(matching.map((call) => call.authorization)).toEqual(matching.map(() => `Bearer ${TOKEN}`));
}

async function settle(rounds = 8) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  }
}

async function render(element: ReactNode) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root!.render(element); });
  await settle();
  return container;
}

async function unmount() {
  await act(async () => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
}

function buttonByText(scope: HTMLElement, text: string) {
  const button = [...scope.querySelectorAll("button")].find((node) => node.textContent?.trim() === text);
  if (!button) throw new Error(`button not found: ${text}`);
  return button;
}

function typeInto(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, String(value)); },
  };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("localStorage", memoryStorage());
  calls = [];
  beginAuthentication(TOKEN);
});

afterEach(async () => {
  await unmount();
  beginAuthentication(null);
  vi.unstubAllGlobals();
});

const receipt = (label: string) => ({
  period_label: label, period_start: "2026-10-01", period_end: "2026-10-29",
  models: [{ model: "m", display_name: `${label} model`, total_tokens: 1200, cost: 1.5, provider: "claude" }],
  subtotal: 1.5, cache_discount: 0, total: 1.5,
  stats: { total_messages: 3, total_sessions: 1 },
  providers: [{ provider: "claude", tokens: 1200, percentage: 100 }],
  agents: [],
});

const accounts = {
  schemaVersion: 1, status: "ok", hostname: "node-a", fetchedAt: new Date().toISOString(),
  servedAt: new Date().toISOString(), cacheTtlSeconds: 30, usageDataStale: false,
  accounts: [
    { number: 1, label: "#1", active: true },
    { number: 2, label: "#2", active: false },
  ],
};

describe("dashboard widgets under token authentication", () => {
  it("home usage sends the tab token and renders the providers", async () => {
    const bucket = { name: "5h", limit: 100, used: 92, remaining: 8, reset: 0 };
    const unknown = { name: "7d", limit: 100, used: null, remaining: null, reset: null };
    serve({
      "GET /api/rate-limits": ok({
        providers: [
          { provider: "claude", profile_id: "default", buckets: [bucket, { ...unknown, name: "7d Opus", utilization: null }], stale: false },
          { provider: "claude", profile_id: "work", buckets: [bucket, unknown], stale: false },
          { provider: "codex", buckets: [bucket, unknown], stale: false },
          { provider: "antigravity", buckets: [{ ...bucket, name: "5h Gemini" }], stale: false },
        ],
      }),
    });
    const view = await render(
      <MemoryRouter>
        <HomeUsageCard
          tr={(_ko, en) => en}
          isKo={false}
          runtimeState={{ data: { current: { dispatchRateLimitGateEnabled: true, dispatchRateLimitGateDangerPct: 90 }, defaults: {}, explicit_keys: [], key_metadata: {} }, failed: false, at: 1 }}
        />
      </MemoryRouter>,
    );
    expectBearer("GET /api/rate-limits");
    await vi.waitFor(() => expect(view.textContent).toContain("Claude · work"));
    expect(view.textContent).toContain("Codex");
    expect(view.textContent).toContain("Antigravity");
    expect(view.textContent).toContain("92%");
    expect(view.querySelector('[aria-label="Claude · default 5h"]')?.getAttribute("aria-valuetext")).toContain("auto-run pause");
    expect(view.querySelector('[aria-label="Antigravity 5h Gemini"]')?.getAttribute("aria-valuetext")).toContain("Close to the limit");
  });

  it("home usage does not request rate limits again when the page already loaded them", async () => {
    serve({});
    const view = await render(
      <MemoryRouter>
        <HomeUsageCard
          tr={(_ko, en) => en}
          isKo={false}
          usageState={{ data: [], failed: false, at: 1 }}
          runtimeState={{ data: null, failed: false, at: null }}
        />
      </MemoryRouter>,
    );
    expect(callsTo("GET /api/rate-limits")).toHaveLength(0);
    expect(callsTo("GET /api/settings/runtime-config")).toHaveLength(0);
    expect(view.textContent).toContain("No measurements");
  });

  it("claude accounts start re-login on a 401 and never show the earlier credential's accounts", async () => {
    serve({ "GET /api/claude-accounts": ok(accounts) });
    let view = await render(<StatsAccountLimits t={t} />);
    expect(view.textContent).toContain("#2");
    await unmount();

    requireAuthentication("logged out");
    beginAuthentication(TOKEN);
    serve({ "GET /api/claude-accounts": () => ({ status: 503, body: { error: "accounts unavailable" } }) });
    view = await render(<StatsAccountLimits t={t} />);
    expect(view.textContent).not.toContain("#2");
    expect(view.textContent).toContain("accounts unavailable");
    await unmount();

    beginAuthentication("expired-token");
    await render(<StatsAccountLimits t={t} />);
    expect(getAuthSnapshot().phase).toBe("required");
  });

  it("claude accounts load with the tab token and offer no account switch", async () => {
    serve({ "GET /api/claude-accounts": ok(accounts) });
    const view = await render(<StatsAccountLimits t={t} />);
    expectBearer("GET /api/claude-accounts");
    expect(view.textContent).toContain("#2");
    expect(view.textContent).not.toContain("Switch");
    expect(callsTo("POST /api/claude-accounts/switch")).toHaveLength(0);
  });

  it("claude accounts keep rendering the server's failure body", async () => {
    serve({
      "GET /api/claude-accounts": () => ({
        status: 503,
        body: { status: "not_installed", code: "not_installed", error: "cswap is not installed or is not executable", install: { command: "uv tool install claude-swap" } },
      }),
    });
    const view = await render(<StatsAccountLimits t={t} />);
    expect(callsTo("GET /api/claude-accounts")).toHaveLength(1);
    expect(view.textContent).toContain("cswap is not installed");
    expect(view.textContent).toContain("uv tool install claude-swap · cswap is not installed or is not executable");
  });
});

describe("settings under token authentication", () => {
  const entry = { key: "probe_label", value: "before", category: "system", label_ko: "프로브", label_en: "Probe label" };

  it("saves settings config with the tab token from the single save bar and stays saved when the reread fails", async () => {
    serve({
      "GET /api/settings/config": () => callsTo("PATCH /api/settings/config").length ? { status: 400, body: { error: "reread" } } : { body: { entries: [entry] } },
      "PATCH /api/settings/config": ok({ ok: true }),
      "GET /api/agents": ok({ agents: [] }),
    });
    const notify = vi.fn();
    const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = await render(
      <QueryClientProvider client={queries}>
        <MemoryRouter>
          <SettingsView isKo={false} language="en" theme="dark" onSaveSettings={vi.fn()} onNotify={notify} />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    expectBearer("GET /api/settings/config");
    const input = [...view.querySelectorAll("input")].find((node) => node.value === "before");
    expect(input).toBeDefined();

    await act(async () => { typeInto(input!, "after"); });
    await act(async () => { buttonByText(view, "Save").click(); });
    await settle();
    expectBearer("PATCH /api/settings/config");
    expect(callsTo("PATCH /api/settings/config")[0].body).toEqual({ probe_label: "after" });
    expect(callsTo("GET /api/settings/config")).toHaveLength(2);
    expect(notify).toHaveBeenCalledWith("Saved settings.", "success");
    expect(input!.value).toBe("after");
  });

  it("saves one runtime key without a read-modify-write and keeps local drafts through the response", async () => {
    const defaults = { rateLimitWarningPct: 80, rateLimitStaleSec: 600, dispatchRateLimitGateEnabled: true };
    const snapshot = (current: typeof defaults, explicit_keys: string[]) => ({
      current, defaults, explicit_keys, key_metadata: {},
    });
    let sendResponse!: (reply: Reply) => void;
    const response = new Promise<Reply>((resolve) => { sendResponse = resolve; });
    serve({
      "GET /api/settings/runtime-config": ok(snapshot({ ...defaults, rateLimitWarningPct: 85 }, ["rateLimitWarningPct"])),
      "PATCH /api/settings/runtime-config": () => response,
    });

    function Probe() {
      const draft = useRuntimeConfigDraft();
      return <>
        <button onClick={() => draft.change("rateLimitStaleSec", 900)}>Edit stale</button>
        <button onClick={() => void draft.saveKey("rateLimitWarningPct", 80, false)}>Reset warning</button>
        <button onClick={() => draft.change("rateLimitWarningPct", 86)}>Edit warning</button>
        <output>{JSON.stringify({ saved: draft.saved, values: draft.values, dirty: [...draft.changedKeys].sort() })}</output>
      </>;
    }

    const view = await render(<Probe />);
    await act(async () => { buttonByText(view, "Edit stale").click(); });
    await act(async () => { buttonByText(view, "Reset warning").click(); });
    expectBearer("PATCH /api/settings/runtime-config");
    expect(callsTo("PATCH /api/settings/runtime-config")[0].body).toEqual({ rateLimitWarningPct: null });
    await act(async () => { buttonByText(view, "Edit warning").click(); });
    await act(async () => {
      sendResponse({ body: snapshot({ ...defaults, dispatchRateLimitGateEnabled: false }, ["dispatchRateLimitGateEnabled"]) });
    });

    expect(callsTo("GET /api/settings/runtime-config")).toHaveLength(1);
    expect(JSON.parse(view.querySelector("output")!.textContent!)).toEqual({
      saved: { ...defaults, dispatchRateLimitGateEnabled: false },
      values: { rateLimitWarningPct: 86, rateLimitStaleSec: 900, dispatchRateLimitGateEnabled: false },
      dirty: ["rateLimitStaleSec", "rateLimitWarningPct"],
    });
  });
});

describe("onboarding wizard under token authentication", () => {
  it("hydrates redacted status and syncs user-entered draft data with the tab token", async () => {
    serve({
      "GET /api/onboarding/status": ok({
        completed: false,
        agent_count: 0,
        bot_tokens: { provider: null, command: null, notify: null, provider2: null, provider3: null },
        bot_providers: { provider: null, provider2: null, provider3: null },
        guild_id: null,
        owner_id: null,
        agents: [],
        draft_available: true,
        setup_mode: "fresh",
        resume_state: "none",
        completion_state: null,
        partial_apply: false,
        retry_recommended: false,
        rerun_policy: { applied: "reuse_existing", explicit: false, supported: ["reuse_existing", "replace_existing"] },
      }),
      "GET /api/onboarding/draft": ok({
        draft: { version: 1, provider_bots: [{ provider: "claude" }, { provider: "codex" }] },
      }),
      "PUT /api/onboarding/draft": ok({ ok: true, available: true }),
    });
    const view = await render(<OnboardingWizard isKo={false} onComplete={() => {}} />);
    expectBearer("GET /api/onboarding/status");
    expectBearer("GET /api/onboarding/draft");
    const input = view.querySelector<HTMLInputElement>('input[aria-label="Provider bot 1 token"]');
    expect(input?.value).toBe("");
    const add = () => Array.from(view.querySelectorAll("button")).find((button) => button.textContent?.includes("Add third provider bot"));
    await act(async () => { add()!.click(); });
    expect(add()).toBeUndefined();
    const third = view.querySelector<HTMLInputElement>('input[aria-label="Provider bot 3 token"]');
    await act(async () => { typeInto(input!, "edited-command-token"); });
    await act(async () => { typeInto(third!, "third-token"); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 350)); });
    await settle();
    expectBearer("PUT /api/onboarding/draft");
    expect(callsTo("PUT /api/onboarding/draft").at(-1)?.body).toMatchObject({
      provider_bots: [
        { provider: "claude", token: "edited-command-token" },
        { provider: "codex", token: "" },
        { provider: "antigravity", token: "third-token" },
      ],
    });
    expect(input?.value).toBe("edited-command-token");
  });
});
