// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { beforeEach, expect, it, vi } from "vitest";
import type { Agent } from "../../types";

const api = vi.hoisted(() => ({
  setupAgent: vi.fn(),
  updateAgent: vi.fn(),
  getAgent: vi.fn(),
  getDiscordChannel: vi.fn(),
}));
vi.mock("../../api", async (original) => ({ ...(await original<object>()), ...api }));
vi.mock("../../api/providers", async (original) => ({
  ...(await original<object>()),
  useProviderCatalog: () => ({ selectableIds: ["claude", "codex"], entries: [], loading: false, error: null }),
}));
vi.mock("../../api/agentsSetup", () => ({ dryRunSetupAgent: vi.fn().mockResolvedValue({ ok: true }), dryRunDuplicateAgent: vi.fn() }));

import AgentFormModal from "./AgentFormModal";
import { BLANK } from "./constants";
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

const late = () => {
  let settle: (detail: Agent) => void = () => undefined;
  const promise = new Promise<Agent>((resolve) => { settle = resolve; });
  return { promise, settle };
};

it("a late detail of one agent does not enter the form of the next", async () => {
  const first = late();
  api.getAgent.mockReturnValueOnce(first.promise).mockResolvedValueOnce({ ...agent, id: "b1", name: "B", prompt_content: "b body" });
  const controller = editor();
  await act(async () => controller.current.openEditAgent(agent));
  act(() => controller.current.setAgentModal({ open: false, editAgent: null }));
  await act(async () => controller.current.openEditAgent({ ...agent, id: "b1", name: "B" }));
  await act(async () => first.settle({ ...agent, prompt_content: "a body" }));
  expect(controller.current.form).toMatchObject({ name: "B", prompt_content: "b body" });
});

it("a late detail fills the untouched fields and keeps what the operator typed", async () => {
  const form = { ...BLANK, name: "Old" };
  const view = (next: typeof form) => (
    <MemoryRouter>
      <AgentFormModal isKo locale="ko" tr={(ko) => ko} form={next} isEdit agentId="a1" saving={false} onSave={() => undefined} onClose={() => undefined} />
    </MemoryRouter>
  );
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  await act(async () => root.render(view(form)));
  const name = document.querySelector<HTMLInputElement>("#agent-name")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(name, "Typed");
    name.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => root.render(view({ ...form, name: "Server", name_ko: "서버", prompt_content: "stored body" })));
  expect(name.value).toBe("Typed");
  expect(document.querySelector<HTMLInputElement>("#agent-name-ko")!.value).toBe("서버");
  expect([...document.querySelectorAll("textarea")].map((area) => area.value)).toContain("stored body");
  act(() => root.unmount());
  host.remove();
});

it("a late duplicate source fills the untouched fields and keeps the step", async () => {
  const ref = { current: undefined as unknown as ReturnType<typeof useAgentSetupWizardState> };
  function Probe({ source }: { source: Agent }) {
    ref.current = useAgentSetupWizardState({ open: true, mode: "duplicate", sourceAgent: source, onDone: () => undefined });
    return null;
  }
  const root = createRoot(document.createElement("div"));
  act(() => root.render(<Probe source={agent} />));
  act(() => {
    ref.current.setDraft((draft) => ({ ...draft, name: "Typed" }));
    ref.current.setStepIndex(2);
  });
  act(() => root.render(<Probe source={{ ...agent, name: "Server", prompt_path: "/p/a1.md", prompt_content: "stored body" } as Agent} />));
  expect(ref.current.draft).toMatchObject({ name: "Typed", promptContent: "stored body", promptTemplatePath: "/p/a1.md" });
  expect(ref.current.stepIndex).toBe(2);
  act(() => root.unmount());
});
