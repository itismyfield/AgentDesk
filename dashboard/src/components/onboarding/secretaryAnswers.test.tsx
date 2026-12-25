// @vitest-environment happy-dom

import { act, createRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";

import type { AgentDef } from "../onboardingDraft";
import { useOnboardingWizardActions } from "./OnboardingWizardActions";
import { Step3AgentSelection } from "./Step3AgentSelection";

type Args = Parameters<typeof useOnboardingWizardActions>[0];
type StepProps = Parameters<typeof Step3AgentSelection>[0];

const SAVED = [
  "Edited by a person.",
  "",
  "## 비서 응대 설정",
  "- 사용자를 부르는 호칭은 “대장”입니다.",
  "- 답할 때 쓰는 언어는 “한국어”입니다.",
  "<!-- 비서 응대 설정 끝 -->",
  "",
  "Below the section.",
].join("\n");

it("asks only a secretary, shows the saved answers again and changes just the edited line", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const byHand = SAVED.replace("입니다.\n", "이다.\n");
  const prompts: Record<string, string> = { "/api/agents/assistant": SAVED, "/api/agents/edited": byHand };
  const fetchMock = vi.fn(async (url: string) => prompts[url]
    ? { ok: true, status: 200, json: async () => ({ agent: { prompt_content: prompts[url] } }) }
    : { ok: false, status: 404, json: async () => ({ error: "agent not found" }) });
  vi.stubGlobal("fetch", fetchMock);
  let agents: AgentDef[] = [];
  let choose!: ReturnType<typeof useOnboardingWizardActions>["chooseAgentKind"];
  const setError = vi.fn();
  function Probe() {
    const [current, setAgents] = useState<AgentDef[]>(["assistant", "fresh", "worker", "edited"].map((id) =>
      ({ id, name: id, description: "", prompt: `Prompt of ${id}` })));
    agents = current;
    const tr = (_ko: string, en: string) => en;
    choose = useOnboardingWizardActions({ agents, setAgents, setError, tr } as unknown as Args).chooseAgentKind;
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
  expect(agents[2].prompt).toBe("Prompt of worker");
  await act(() => choose("fresh", "secretary"));
  expect(fields().map((field) => field.value)).toEqual(["", "", "", "", ""]);
  expect(agents[1].prompt).toBe("Prompt of fresh");
  await act(() => choose("fresh", undefined));

  await act(async () => { await Promise.all([choose("worker", "secretary"), choose("worker", "general")]); });
  expect(agents[2].kind).toBe("general");

  await act(() => choose("edited", "secretary"));
  expect(agents[3].prompt).toBe(byHand);
  expect(container.querySelector("fieldset")?.disabled).toBe(true);
  await act(() => choose("edited", undefined));

  await act(() => choose("assistant", "secretary"));
  expect(fields().map((field) => field.value)).toEqual(["대장", "", "한국어", "", ""]);
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setValue.call(fields()[2], "English");
    fields()[2].dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(agents[0].prompt).toBe([
    "Prompt of assistant",
    "",
    "## 비서 응대 설정",
    "- 사용자를 부르는 호칭은 “대장”입니다.",
    "- 답할 때 쓰는 언어는 “English”입니다.",
    "<!-- 비서 응대 설정 끝 -->",
  ].join("\n"));
  expect(setError).not.toHaveBeenCalled();
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});
