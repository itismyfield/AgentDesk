// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, it, vi } from "vitest";
import type { Agent } from "../../types";

const api = vi.hoisted(() => ({
  setupAgent: vi.fn(),
  updateAgent: vi.fn(),
  getAgent: vi.fn(),
  getDiscordChannel: vi.fn(),
}));
vi.mock("../../api", async (original) => ({ ...(await original<object>()), ...api }));
vi.mock("../../api/agentsSetup", () => ({ dryRunSetupAgent: vi.fn().mockResolvedValue({ ok: true }), dryRunDuplicateAgent: vi.fn() }));

import { useAgentManagerController } from "./useAgentManagerController";
import { useAgentSetupWizardState } from "./AgentSetupWizardModel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const agent = { id: "a1", name: "Old", name_ko: "옛", cli_provider: "codex" } as unknown as Agent;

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

const editor = () =>
  renderHookOnce(() => useAgentManagerController({ agents: [agent], language: "ko", onAgentsChange: () => undefined, sessions: [], sessionsFailed: false }));

it("saving only a name after the detail read failed does not send the unread prompt", async () => {
  api.getAgent.mockRejectedValue(new Error("504"));
  const controller = editor();
  await act(async () => controller.current.openEditAgent(agent));
  await act(() => controller.current.handleSaveAgent({ ...controller.current.form, name: "New" }));
  expect(api.updateAgent.mock.calls[0][1]).toMatchObject({ name: "New" });
  expect(api.updateAgent.mock.calls[0][1]).not.toHaveProperty("prompt_content");
});

it("a prompt the operator edited is sent, including a deliberate clear", async () => {
  api.getAgent.mockResolvedValue({ ...agent, prompt_content: "old body" });
  const controller = editor();
  await act(async () => controller.current.openEditAgent(agent));
  await act(() => controller.current.handleSaveAgent({ ...controller.current.form, prompt_content: "" }));
  expect(api.updateAgent.mock.calls[0][1]).toMatchObject({ prompt_content: "" });
});
