// @vitest-environment happy-dom

import { act, createRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import type { AgentDef } from "../onboardingDraft";
import { useOnboardingWizardActions } from "./OnboardingWizardActions";
import { Step3AgentSelection } from "./Step3AgentSelection";

type Args = Parameters<typeof useOnboardingWizardActions>[0];
type StepProps = Parameters<typeof Step3AgentSelection>[0];

const UNKNOWN = [null, null, null, null, null];

it("asks only a secretary, shows the saved answers again and sends just the edited one changed", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const saved: Record<string, string[] | null> = { "/api/agents/assistant": ["대장", "", "한국어", "", ""], "/api/agents/edited": null };
  const fetchMock = vi.fn(async (url: string, _init?: { body?: string }) => {
    if (url === "/api/onboarding/complete") return { ok: true, status: 200, json: async () => ({ ok: true }) };
    return url in saved
      ? { ok: true, status: 200, json: async () => ({ agent: { secretary_answers: saved[url] } }) }
      : { ok: false, status: 404, json: async () => ({ error: "agent not found" }) };
  });
  vi.stubGlobal("fetch", fetchMock);
  let agents: AgentDef[] = [];
  let actions!: ReturnType<typeof useOnboardingWizardActions>;
  const choose: typeof actions.chooseAgentKind = (id, kind) => actions.chooseAgentKind(id, kind);
  const noop = () => undefined;
  function Probe() {
    const [current, setAgents] = useState<AgentDef[]>(["assistant", "fresh", "worker", "edited"].map((id) =>
      ({ id, name: id, description: "", prompt: `Prompt of ${id}` })));
    agents = current;
    const tr = (_ko: string, en: string) => en;
    actions = useOnboardingWizardActions({
      agents, setAgents, tr, setError: noop, setCompleting: noop, setCompletionChecklist: noop, setResumeState: noop,
      onComplete: noop, completionReady: true, selectedGuild: "813", commandToken: "", notifyToken: "", ownerId: "",
      providerBots: [{ provider: "claude", token: "fixture", botInfo: null }],
      channelAssignments: agents.map(({ id }) => ({ agentId: id, agentName: id, recommendedName: id, channelId: id, channelName: id })),
    } as unknown as Args);
    const props = {
      agents, setAgents, chooseAgentKind: choose, tr, step3Checklist: [], stepHeadingRef: createRef(),
      customName: "", customNameEn: "", customDesc: "", customDescEn: "",
    };
    return <Step3AgentSelection {...(props as unknown as StepProps)} />;
  }
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  await act(async () => root.render(<Probe />));
  const fields = () => Array.from(container.querySelectorAll<HTMLInputElement>("fieldset input"));
  expect(fields()).toEqual([]);

  await act(() => choose("worker", "general"));
  expect(fields()).toEqual([]);
  await act(async () => { await Promise.all([choose("worker", "secretary"), choose("worker", "general")]); });
  expect(agents[2].kind).toBe("general");
  await act(() => choose("fresh", "secretary"));
  expect(fields().map((field) => field.value)).toEqual(["", "", "", "", ""]);
  expect(container.querySelector("fieldset")?.disabled).toBe(false);
  await act(() => choose("edited", "secretary"));
  expect(Array.from(container.querySelectorAll("fieldset"), (set) => set.disabled)).toEqual([false, true]);

  await act(() => choose("assistant", "secretary"));
  expect(fields().slice(0, 5).map((field) => field.value)).toEqual(["대장", "", "한국어", "", ""]);
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setValue.call(fields()[2], "English");
    fields()[2].dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(agents[0].prompt).toBe("Prompt of assistant");
  await act(() => actions.handleComplete());
  const sent = fetchMock.mock.calls.find(([url]) => url === "/api/onboarding/complete")![1]!.body!;
  expect(JSON.parse(sent).channels.map((channel: { secretary_answers?: unknown }) => channel.secretary_answers))
    .toEqual([["대장", "", "English", "", ""], UNKNOWN, null, null]);
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});
