// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, it, vi } from "vitest";
import type { Agent } from "../../types";
import { ApiRequestError } from "../../api/httpClient";

const api = vi.hoisted(() => ({
  setupAgent: vi.fn(),
  duplicateAgent: vi.fn(),
  updateAgent: vi.fn(),
  getAgent: vi.fn(),
  getDiscordChannel: vi.fn(),
}));
vi.mock("../../api", async (original) => ({ ...(await original<object>()), ...api }));
vi.mock("../../api/agentsSetup", () => ({ dryRunSetupAgent: vi.fn().mockResolvedValue({ ok: true }), dryRunDuplicateAgent: vi.fn() }));

import { useAgentManagerController } from "./useAgentManagerController";
import { useAgentSetupWizardState } from "./AgentSetupWizardModel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const agent = { id: "a1", name: "Old", name_ko: "옛", provider: "claude", cli_provider: "codex" } as unknown as Agent;

function renderHookOnce<T>(useHook: () => T): { current: T } {
  const ref = { current: undefined as T };
  function Probe() {
    ref.current = useHook();
    return null;
  }
  const root = createRoot(document.createElement("div"));
  act(() => root.render(<Probe />));
  return ref;
}

beforeEach(() => {
  Object.values(api).forEach((fn) => fn.mockReset());
  api.setupAgent.mockResolvedValue({ ok: true });
  api.updateAgent.mockResolvedValue(agent);
  api.getDiscordChannel.mockRejectedValue(new Error("none"));
});

const setupWizard = () =>
  renderHookOnce(() => useAgentSetupWizardState({ open: true, mode: "create", sourceAgent: null, onDone: () => undefined } as never));

it("creating from a template with no body leaves the copied prompt alone", async () => {
  const wizard = setupWizard();
  await act(() => wizard.current.runConfirm());
  expect(api.updateAgent).toHaveBeenCalledOnce();
  expect(api.updateAgent.mock.calls[0][1]).not.toHaveProperty("prompt_content");
});

it("creating with a body still saves it", async () => {
  const wizard = setupWizard();
  act(() => wizard.current.setDraft((draft) => ({ ...draft, promptContent: "You are new." })));
  await act(() => wizard.current.runConfirm());
  expect(api.updateAgent.mock.calls[0][1]).toMatchObject({ prompt_content: "You are new." });
});

const report = (over: object) => ({ ok: false, dry_run: false, created: [], skipped: [], rolled_back: [], errors: [], planned: [], transaction: { audit_log: null }, ...over });

it("a duplicate dry-run shows the conflict the server nests under setup", async () => {
  api.duplicateAgent.mockResolvedValue({ ok: true, duplicate: true, source_agent_id: "a1", new_agent_id: "a1-copy", setup: report({ dry_run: true, errors: [{ step: "discord", message: "channel already bound", kind: "conflict" }] }) });
  const wizard = renderHookOnce(() => useAgentSetupWizardState({ open: true, mode: "duplicate", sourceAgent: agent, onDone: () => undefined }));
  expect(wizard.current.draft.provider).toBe("claude");
  await act(() => wizard.current.runPreview());
  expect(wizard.current.preview).toMatchObject({ errors: [{ message: "channel already bound" }] });
});

it("a failed create shows what the server rolled back and why", async () => {
  const record = { step: "config", idempotency_key: "k", target: "agentdesk config", action: "create", status: "rolled_back", rollback_available: true, validation: "rollback applied" };
  api.setupAgent.mockRejectedValue(new ApiRequestError("HTTP 500", { status: 500, body: report({ rolled_back: [record], errors: [{ step: "db", message: "insert agent: boom", kind: "db" }] }) }));
  const wizard = setupWizard();
  await act(() => wizard.current.runConfirm());
  expect(wizard.current.rollback).toEqual([record]);
  expect(wizard.current.preview).toMatchObject({ errors: [{ message: "insert agent: boom" }] });
});

const editor = () =>
  renderHookOnce(() => useAgentManagerController({ agents: [agent], language: "ko", onAgentsChange: () => undefined, sessions: [], sessionsFailed: false }));

it("a prompt the operator edited is sent, including a deliberate clear", async () => {
  api.getAgent.mockResolvedValue({ ...agent, prompt_content: "old body" });
  const controller = editor();
  await act(async () => controller.current.openEditAgent(agent));
  await act(() => controller.current.handleSaveAgent({ ...controller.current.form, prompt_content: "" }));
  expect(api.updateAgent.mock.calls[0][1]).toMatchObject({ prompt_content: "" });
  expect(api.updateAgent.mock.calls[0][1]).not.toHaveProperty("cli_provider");
});
