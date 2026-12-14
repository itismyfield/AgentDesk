// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { beginAuthentication, getAuthSnapshot, requireAuthentication } from "../api/authState";
import ReceiptWidget from "./dashboard/ReceiptWidget";
import { HomeUsageCard } from "./home/HomeActivityCards";
import { homeUsageResponseSchema } from "./home/useHomeData";
import OnboardingWizard from "./OnboardingWizard";
import SettingsView from "./SettingsView";
import { StatsAccountLimits } from "./stats/StatsAccountLimits";

// A server with auth_token set: every /api call except the public probe needs this Bearer.
const TOKEN = "tab-only-token";
type Reply = { status?: number; body: unknown };
type Handler = (init: RequestInit) => Reply;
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
      ? (routes[key]?.(init) ?? { body: {} })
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
    serve({
      "GET /api/rate-limits": ok({
        providers: [
          { provider: "claude", buckets: [bucket], stale: false },
          { provider: "antigravity", buckets: [{ ...bucket, name: "5h Gemini" }], stale: false },
        ],
      }),
    });
    const view = await render(
      <MemoryRouter>
        <HomeUsageCard
          tr={(_ko, en) => en}
          isKo={false}
          runtimeState={{ data: { current: { dispatchRateLimitGateEnabled: true, dispatchRateLimitGateDangerPct: 90 }, defaults: {} }, failed: false, at: 1 }}
        />
      </MemoryRouter>,
    );
    expectBearer("GET /api/rate-limits");
    expect(view.textContent).toContain("Claude");
    expect(view.textContent).toContain("Antigravity");
    expect(view.textContent).toContain("92%");
    expect(view.querySelector('[aria-label="Claude 5h"]')?.getAttribute("aria-valuetext")).toContain("auto-run pause");
    expect(view.querySelector('[aria-label="Antigravity 5h Gemini"]')?.getAttribute("aria-valuetext")).toContain("Close to the limit");
  });

  it("renders separate tracker accounts without rounding or implying auto-run control", async () => {
    const bucket = { name: "5h", limit: 100, used: 99.5, remaining: 0.5, reset: 0, utilization: 99.5 };
    const account = { provider: "claude", account_number: 1, fetched_at: 1_795_033_577, stale: false, source: "ai_limits_tracker" };
    serve({
      "GET /api/rate-limits": ok({
        providers: [
          { provider: "claude", profile_id: "direct", buckets: [bucket], stale: false, source: "direct_subscription" },
          { provider: "antigravity", buckets: [{ ...bucket, name: "5h Gemini" }], stale: false },
        ],
        tracker_accounts: [
          { ...account, buckets: [bucket] },
          { ...account, account_number: 2, stale: true, buckets: [{ ...bucket, used: 0, remaining: 100, utilization: 0 }] },
          { ...account, account_number: 3, buckets: [{ ...bucket, name: "7d Opus", used: null, remaining: null, utilization: null }] },
          { ...account, provider: "codex", buckets: [bucket] },
        ],
      }),
    });
    const view = await render(
      <MemoryRouter>
        <HomeUsageCard
          tr={(_ko, en) => en}
          isKo={false}
          runtimeState={{ data: { current: { dispatchRateLimitGateEnabled: true, dispatchRateLimitGateDangerPct: 90 }, defaults: {} }, failed: false, at: 1 }}
        />
      </MemoryRouter>,
    );
    expectBearer("GET /api/rate-limits");
    for (const label of ["Claude #1", "Claude #2", "Claude #3", "Codex #1", "Antigravity"]) {
      expect(view.textContent).toContain(label);
    }
    expect(view.textContent).toContain("AI Limits Tracker");
    expect(view.textContent).toContain("Direct subscription");
    expect(view.textContent).toContain("Not measured");
    expect(view.textContent).toContain("99.5%");
    expect(view.querySelector('[aria-label="Claude #1 5h"]')?.getAttribute("aria-valuetext")).not.toContain("auto-run pause");
    expect(view.querySelector('[aria-label="Claude #2 5h"]')?.getAttribute("aria-valuetext")).toContain("0%");
  });

  it("does not retain opaque tracker metadata in the dashboard contract", () => {
    const row = { provider: "claude", account_number: 2, buckets: [],
      fetched_at: 1_795_033_577, stale: false, source: "ai_limits_tracker" };
    const parsed = homeUsageResponseSchema.parse({
      providers: [],
      tracker_accounts: [{ ...row, profile_id: "not-a-profile", accountId: "untrusted-metadata" }],
    });
    expect(parsed.tracker_accounts[0]).toEqual(row);
    expect(homeUsageResponseSchema.safeParse({ providers: [], tracker_accounts: [
      { ...row, account_number: "not-a-number" },
    ] }).success).toBe(false);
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

  it("receipt sends the tab token, a 401 starts re-login, and the next credential never sees the old receipt", async () => {
    serve({ "GET /api/receipt?period=month": ok(receipt("first-credential")) });
    let view = await render(<ReceiptWidget t={t} />);
    expectBearer("GET /api/receipt?period=month");
    expect(view.textContent).toContain("first-credential");
    await unmount();

    requireAuthentication("logged out");
    beginAuthentication(TOKEN);
    serve({ "GET /api/receipt?period=month": () => ({ status: 404, body: { error: "receipt unavailable" } }) });
    view = await render(<ReceiptWidget t={t} />);
    expect(view.textContent).not.toContain("first-credential");
    expect(view.textContent).toContain("Could not load receipt data.");
    await unmount();

    beginAuthentication("expired-token");
    await render(<ReceiptWidget t={t} />);
    expect(getAuthSnapshot().phase).toBe("required");
  });

  it("claude accounts load with the tab token and offer no account switch", async () => {
    serve({ "GET /api/claude-accounts": ok(accounts) });
    const view = await render(<StatsAccountLimits t={t} locale="en-US" />);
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
    const view = await render(<StatsAccountLimits t={t} locale="en-US" />);
    expect(callsTo("GET /api/claude-accounts")).toHaveLength(1);
    expect(view.textContent).toContain("cswap is not installed");
    expect(view.textContent).toContain("uv tool install claude-swap · cswap is not installed or is not executable");
  });
});

describe("settings under token authentication", () => {
  const entry = { key: "kanban_probe_label", value: "before", category: "pipeline", label_ko: "프로브", label_en: "Probe label" };

  it("loads and saves settings config with the tab token from the single save bar", async () => {
    serve({
      "GET /api/settings/config": ok({ entries: [entry] }),
      "PATCH /api/settings/config": ok({ ok: true }),
      "GET /api/github-repos": ok({ repos: [], viewer_login: "" }),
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
    expect(callsTo("PATCH /api/settings/config")[0].body).toEqual({ kanban_probe_label: "after" });
    expect(notify).toHaveBeenCalledWith("Saved settings.", "success");
  });
});

describe("onboarding wizard under token authentication", () => {
  it("hydrates from status and syncs the draft with the tab token", async () => {
    serve({
      "GET /api/onboarding/status": ok({ setup_mode: "fresh", bot_tokens: { command: "server-command-token" } }),
      "GET /api/onboarding/draft": ok({ draft: null }),
      "PUT /api/onboarding/draft": ok({ ok: true }),
    });
    const view = await render(<OnboardingWizard isKo={false} onComplete={() => {}} />);
    expectBearer("GET /api/onboarding/status");
    expectBearer("GET /api/onboarding/draft");
    const input = [...view.querySelectorAll<HTMLInputElement>("input[type=password]")]
      .find((node) => node.value === "server-command-token");
    expect(input).toBeDefined();

    await act(async () => { typeInto(input!, "edited-command-token"); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 350)); });
    await settle();
    expectBearer("PUT /api/onboarding/draft");
  });
});
