// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DispatchedSession } from "../../types";

const mocks = vi.hoisted(() => ({ setup: vi.fn(), cleanup: vi.fn() }));
vi.mock("../../api", async (original) => ({ ...(await original<object>()), setupAgent: mocks.setup, getDiscordChannelInfo: async () => null }));
vi.mock("../../api/agentsSetup", async (original) => ({ ...(await original<object>()), dryRunSetupAgent: async () => ({ ok: true }) }));
vi.mock("../../api/providers", async (original) => ({
  ...(await original<object>()),
  useProviderCatalog: () => ({ selectableIds: ["claude", "codex"], entries: [], loading: false, error: null }),
}));
vi.mock("../session-panel/SessionPanelModel", async (original) => ({
  ...(await original<object>()),
  cleanupStaleIdleSession: mocks.cleanup,
}));

import AgentSetupWizard from "./AgentSetupWizard";
import { AgentsUnlinkedSessions } from "./AgentsUnlinkedSessions";

const ko = (text: string) => text;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

describe("unlinked sessions after a cleanup", () => {
  const old = Date.now() - 8 * 86_400_000;
  const row = (over: Partial<DispatchedSession>) =>
    ({ id: "s1", session_key: "claude/x/mac:adk", name: "adk", provider: "claude", status: "turn_active", last_seen_at: old, ...over }) as DispatchedSession;
  const show = (session: DispatchedSession) =>
    act(async () => root.render(<AgentsUnlinkedSessions sessions={[session]} locale="ko" tr={ko} isKo />));
  const open = () => act(async () => container.querySelector<HTMLButtonElement>('[data-testid="agents-unlinked"] button')!.click());
  const press = (id: string) => act(async () => document.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`)!.click());
  it("lists a new session that reuses a cleaned-up key", async () => {
    mocks.cleanup.mockResolvedValue({ disconnected: true });
    await show(row({ status: "idle" }));
    await open();
    await press("cleanup-session-s1");
    expect(document.querySelector('[data-session-row="s1"]')).toBeNull();

    await show(row({ id: "s2", last_seen_at: Date.now() }));
    expect(document.querySelector('[data-session-row="s2"]')).not.toBeNull();
  });
});

it("lists a dry-run conflict, drops it after an edit and retries only the preview", async () => {
  mocks.setup.mockResolvedValue({ ok: false, dry_run: true, errors: [{ step: "prompt", message: "template not found", kind: "conflict" }] });
  await act(async () => root.render(<AgentSetupWizard open mode="create" locale="ko" tr={ko} onClose={() => undefined} onDone={() => undefined} />));
  const wizard = () => document.querySelector<HTMLElement>('[data-testid="agent-setup-wizard"]')!;
  const click = (label: string) =>
    act(async () => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label)!.click());
  const type = (input: HTMLInputElement, value: string) =>
    act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  for (const input of wizard().querySelectorAll<HTMLInputElement>("input")) await type(input, "demo");
  await click("다음");
  await type(wizard().querySelector<HTMLInputElement>("input")!, "123456789012345678");
  for (let step = 1; step < 4; step += 1) await click("다음");
  await click("미리 보기");
  const listed = () => [...wizard().querySelectorAll("li")].map((li) => li.textContent);
  expect(listed()).toContain("template not found");

  for (let step = 1; step < 4; step += 1) await click("이전");
  await type(wizard().querySelector<HTMLInputElement>("input")!, "123456789012345679");
  for (let step = 1; step < 4; step += 1) await click("다음");
  expect(listed()).not.toContain("template not found");

  mocks.setup.mockReset().mockRejectedValue(new Error("offline"));
  await click("미리 보기");
  await click("다시 하기");
  expect(mocks.setup.mock.calls.map(([body]) => body.dry_run)).toEqual([true, true]);
});

it("asks before closing a new-agent draft that has something in it", async () => {
  const onClose = vi.fn();
  await act(async () => root.render(<AgentSetupWizard open mode="create" locale="ko" tr={ko} onClose={onClose} onDone={() => undefined} />));
  const click = (label: string) =>
    act(async () => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label)!.click());
  await click("취소");
  expect(onClose).toHaveBeenCalledTimes(1);
  const input = document.querySelector<HTMLInputElement>('[data-testid="agent-setup-wizard"] input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "demo");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click("취소");
  expect(onClose).toHaveBeenCalledTimes(1);
  await click("계속 편집");
  expect(input.value).toBe("demo");
  await click("취소");
  await click("버리고 닫기");
  expect(onClose).toHaveBeenCalledTimes(2);
});
