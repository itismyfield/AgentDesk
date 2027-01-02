// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { routineDefaults } from "../../../tests/routineDefaults";
import type { RoutineRecord, RoutineRunRecord } from "../../api/routines";
import type { TFunction } from "./model";

const api = vi.hoisted(() => ({
  createRoutine: vi.fn(),
  editRoutine: vi.fn(),
}));

vi.mock("../../api/routines", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api/routines")>();
  return {
    ...actual,
    createRoutine: api.createRoutine,
    editRoutine: api.editRoutine,
  };
});

vi.mock("../../contexts/WorkspaceContext", () => ({
  useWorkspaceAgents: () => [
    { id: "agent-1", name: "Alpha", name_ko: "알파" },
  ],
}));

import { RoutineForm } from "./RoutineForm";
import { RoutineRunAi } from "./RoutineRunAi";
import { formatDateTime } from "./routineModel";

const koT: TFunction = (translations) => translations.ko;
const enT: TFunction = (translations) => translations.en;

function makeRoutine(overrides: Partial<RoutineRecord> = {}): RoutineRecord {
  return {
    id: "rt-1",
    agent_id: null,
    ...routineDefaults,
    script_ref: "terms.js",
    name: "아침 용어 기록",
    description: "매일 아침 9시에 새 용어를 기록해요.",
    script_description: "기본 스크립트 설명",
    effective_execution_mode: "thread",
    status: "enabled",
    schedule: "0 9 * * *",
    next_due_at: null,
    last_run_at: null,
    last_result: null,
    checkpoint: null,
    discord_thread_id: null,
    in_flight_run_id: null,
    created_at: "2026-11-01T00:00:00Z",
    updated_at: "2026-11-01T00:00:00Z",
    ...overrides,
  };
}

function setNativeInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("RoutineForm labels and helper text accessibility", () => {
  let container: HTMLDivElement;
  let root: Root;
  const choose = async (name: string, value: string) => act(async () => {
    const select = container.querySelector<HTMLSelectElement>(`select[name="${name}"]`)!;
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  const submit = async () => act(async () => {
    container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
  });

  beforeEach(() => {
    api.createRoutine.mockReset();
    api.editRoutine.mockReset();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    document.body.innerHTML = "";
  });

  it("associates explicit labels and helper descriptions in create mode and keeps schedule label stable while typing", async () => {
    await act(async () => {
      root.render(
        <RoutineForm language="en" t={enT} onCancel={vi.fn()} onSaved={vi.fn()} />,
      );
    });
    await choose("kind", "script");

    const nameInput = container.querySelector<HTMLInputElement>('input[name="name"]')!;
    const descTextarea = container.querySelector<HTMLTextAreaElement>('textarea[name="description"]')!;
    const scriptRefInput = container.querySelector<HTMLInputElement>('input[name="script_ref"]')!;
    const modeSelect = container.querySelector<HTMLSelectElement>('select[name="execution_mode"]')!;
    const agentSelect = container.querySelector<HTMLSelectElement>('select[name="agent_id"]')!;
    const scheduleInput = container.querySelector<HTMLInputElement>('input[name="schedule"]')!;
    const isTestCheckbox = container.querySelector<HTMLInputElement>('input[name="is_test"]')!;

    const controls = [nameInput, descTextarea, scriptRefInput, modeSelect, agentSelect, scheduleInput, isTestCheckbox];
    const ids = controls.map((el) => el.id);
    expect(ids.every((id) => id.length > 0)).toBe(true);
    expect(new Set(ids).size).toBe(controls.length);

    for (const control of controls) {
      const label = container.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(control.id)}"]`);
      expect(label).not.toBeNull();
    }

    const scheduleLabel = container.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(scheduleInput.id)}"]`)!;
    expect(scheduleLabel.textContent).toBe("Schedule · leave blank for manual runs");
    expect(scheduleLabel.contains(scheduleInput)).toBe(false);
    expect(scheduleLabel.querySelector('[aria-live="polite"]')).toBeNull();

    const scheduleHintId = scheduleInput.getAttribute("aria-describedby");
    expect(scheduleHintId).toBeTruthy();
    const scheduleHint = document.getElementById(scheduleHintId!);
    expect(scheduleHint).not.toBeNull();
    expect(scheduleHint?.getAttribute("aria-live")).toBe("polite");
    expect(scheduleHint?.textContent).toBe("Manual run");

    await act(async () => {
      setNativeInputValue(scheduleInput, "0 9 * * *");
    });

    expect(scheduleLabel.textContent).toBe("Schedule · leave blank for manual runs");
    expect(scheduleHint?.textContent).not.toBe("Manual run");
    expect(scheduleHint?.textContent).toContain("09:00");

    const scriptRefHintId = scriptRefInput.getAttribute("aria-describedby");
    expect(scriptRefHintId).toBeTruthy();
    const scriptRefHint = document.getElementById(scriptRefHintId!);
    expect(scriptRefHint?.tagName).toBe("P");
    expect(scriptRefHint?.textContent).toBe("Built-in checks use the initial name as their instruction.");

    expect(descTextarea.hasAttribute("aria-describedby")).toBe(false);
    expect(modeSelect.hasAttribute("aria-describedby")).toBe(false);
  });

  it("links edit-only run mode hint and script_description helper via aria-describedby without polluting labels", async () => {
    const routine = makeRoutine({ script_description: "매일 아침 용어를 정리해요." });
    await act(async () => {
      root.render(
        <RoutineForm routine={routine} language="ko" t={koT} onCancel={vi.fn()} onSaved={vi.fn()} />,
      );
    });

    const descTextarea = container.querySelector<HTMLTextAreaElement>('textarea[name="description"]')!;
    const modeSelect = container.querySelector<HTMLSelectElement>('select[name="execution_mode"]')!;

    const modeLabel = container.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(modeSelect.id)}"]`)!;
    expect(modeLabel.textContent).toBe("실행 방식");
    expect(modeLabel.contains(modeSelect)).toBe(false);

    const modeHintId = modeSelect.getAttribute("aria-describedby");
    expect(modeHintId).toBeTruthy();
    const modeHint = document.getElementById(modeHintId!);
    expect(modeHint).not.toBeNull();
    expect(modeHint?.textContent).toBe("바꾸면 다음 실행부터 적용돼요.");
    expect(modeLabel.contains(modeHint)).toBe(false);

    const descLabel = container.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(descTextarea.id)}"]`)!;
    expect(descLabel.textContent).toBe("언제 무엇을 해 주나요?");

    const descHintId = descTextarea.getAttribute("aria-describedby");
    expect(descHintId).toBeTruthy();
    const descHint = document.getElementById(descHintId!);
    expect(descHint?.tagName).toBe("P");
    expect(descHint?.textContent).toContain("설명을 비우면 표시할 문구");
    expect(descHint?.textContent).toContain("매일 아침 용어를 정리해요.");
  });

  it("omits aria-describedby on description in edit mode when script_description is empty", async () => {
    const routine = makeRoutine({ script_description: null });
    await act(async () => {
      root.render(
        <RoutineForm routine={routine} language="en" t={enT} onCancel={vi.fn()} onSaved={vi.fn()} />,
      );
    });

    const descTextarea = container.querySelector<HTMLTextAreaElement>('textarea[name="description"]')!;
    expect(descTextarea.hasAttribute("aria-describedby")).toBe(false);

    const modeSelect = container.querySelector<HTMLSelectElement>('select[name="execution_mode"]')!;
    const modeHintId = modeSelect.getAttribute("aria-describedby");
    expect(modeHintId).toBeTruthy();
    expect(document.getElementById(modeHintId!)?.textContent).toBe("Applies from the next run.");
  });

  it("generates unique IDs when create and edit forms are mounted concurrently", async () => {
    const routine = makeRoutine();
    await act(async () => {
      root.render(
        <>
          <RoutineForm language="en" t={enT} onCancel={vi.fn()} onSaved={vi.fn()} />
          <RoutineForm routine={routine} language="en" t={enT} onCancel={vi.fn()} onSaved={vi.fn()} />
        </>,
      );
    });

    const elementsWithId = Array.from(container.querySelectorAll<HTMLElement>("[id]"));
    const ids = elementsWithId.map((el) => el.id);
    expect(ids.length).toBeGreaterThan(0);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("preserves FormData submission in create mode", async () => {
    const savedRecord = { routine: makeRoutine({ name: "새 루틴" }) };
    api.createRoutine.mockResolvedValue(savedRecord);
    const onSaved = vi.fn();

    await act(async () => {
      root.render(
        <RoutineForm language="ko" t={koT} onCancel={vi.fn()} onSaved={onSaved} />,
      );
    });
    await choose("kind", "script");

    container.querySelector<HTMLInputElement>('input[name="name"]')!.value = "새 루틴";
    container.querySelector<HTMLTextAreaElement>('textarea[name="description"]')!.value = "매일 아침 확인해요.";
    container.querySelector<HTMLInputElement>('input[name="script_ref"]')!.value = "check.js";
    await act(async () => {
      setNativeInputValue(container.querySelector<HTMLInputElement>('input[name="schedule"]')!, "0 9 * * *");
    });

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
    });

    expect(api.createRoutine).toHaveBeenCalledWith({
      name: "새 루틴",
      description: "매일 아침 확인해요.",
      is_test: false,
      script_ref: "check.js",
      schedule: "0 9 * * *",
      execution_mode: "script",
      agent_id: null,
    });
    expect(onSaved).toHaveBeenCalledWith(savedRecord);
  });

  it("offers the answering AI outside script mode and sends the chosen value", async () => {
    api.editRoutine.mockResolvedValue({ routine: makeRoutine() });
    await act(async () => {
      root.render(<RoutineForm routine={makeRoutine({ effective_execution_mode: "script" })} language="ko" t={koT} onCancel={vi.fn()} onSaved={vi.fn()} />);
    });
    expect(container.querySelector('select[name="provider"]')).toBeNull();
    await choose("execution_mode", "channel");
    await choose("provider", "auto");
    expect(container.querySelector('input[name="model"]')).toBeNull();
    await submit();
    expect(api.editRoutine).toHaveBeenLastCalledWith("rt-1", { execution_mode: "channel", provider: "auto", model: null });
    await choose("provider", "claude");
    container.querySelector<HTMLInputElement>('input[name="model"]')!.value = "sonnet";
    await submit();
    expect(api.editRoutine).toHaveBeenLastCalledWith("rt-1", { execution_mode: "channel", provider: "claude", model: "sonnet" });
  });

  it("shows when a one-time prompt runs instead of calling it manual on the English edit screen", async () => {
    const due = "2027-01-15T00:00:00Z";
    await act(async () => {
      root.render(<RoutineForm routine={makeRoutine({ script_ref: "builtin/prompt", schedule: null, next_due_at: due, one_shot: true })} language="en" t={enT} onCancel={vi.fn()} onSaved={vi.fn()} />);
    });
    expect(container.textContent).not.toContain("Manual run");
    expect(container.textContent).toContain(formatDateTime(due, "en-US"));
  });

  it("edits the time and agent and creates prompts and watches without a script", async () => {
    api.createRoutine.mockResolvedValue(makeRoutine());
    api.editRoutine.mockResolvedValue(makeRoutine());
    const show = async (routine?: RoutineRecord) => act(async () => {
      root.render(<RoutineForm key={routine?.id ?? "new"} routine={routine} language="ko" t={koT} onCancel={vi.fn()} onSaved={vi.fn()} />);
    });
    const type = async (name: string, value: string) => act(async () => {
      const input = container.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[name="${name}"]`)!;
      if (input instanceof HTMLInputElement) setNativeInputValue(input, value);
      else {
        input.value = value;
        input.dispatchEvent(new Event("input", { bubbles: true }));
      }
    });
    const problem = (name: string) => container.querySelector<HTMLInputElement>(`[name="${name}"]`)!.validationMessage;
    const agentOptions = () => Array.from(container.querySelectorAll<HTMLOptionElement>('select[name="agent_id"] option'), option => option.value);
    const alert = () => container.querySelector('[role="alert"]')?.textContent;

    await show(makeRoutine({ agent_id: "gone-agent", script_ref: "builtin/prompt" }));
    expect(container.querySelector<HTMLInputElement>('input[name="schedule"]')!.value).toBe("0 9 * * *");
    expect(container.querySelector<HTMLSelectElement>('select[name="agent_id"]')!.value).toBe("gone-agent");
    expect(agentOptions()).toEqual(["gone-agent", "agent-1"]);
    await type("schedule", "");
    await submit();
    expect(alert()).toBe("예약식을 비우면 다시 실행되지 않아요. 예약식을 입력해 주세요.");
    expect(api.editRoutine).not.toHaveBeenCalled();
    await choose("agent_id", "agent-1");
    await type("schedule", "@every 1m");
    await submit();
    expect(api.editRoutine.mock.calls).toEqual([["rt-1", { agent_id: "agent-1", schedule: "@every 1m" }]]);
    await show(makeRoutine({ id: "once", agent_id: "agent-1", script_ref: "builtin/prompt", schedule: null, one_shot: true }));
    await type("name", "저녁 기록");
    await submit();
    expect(api.editRoutine).toHaveBeenLastCalledWith("once", { name: "저녁 기록" });
    await show(makeRoutine({ id: "script" }));
    await type("schedule", "");
    await submit();
    expect(api.editRoutine).toHaveBeenLastCalledWith("script", { schedule: null });

    await show();
    expect(Array.from(container.querySelectorAll<HTMLOptionElement>('select[name="execution_mode"] option'), option => option.value)).toEqual(["thread", "channel"]);
    await choose("agent_id", "agent-1");
    await type("prompt", "가".repeat(2731));
    await type("schedule", "0 9 * * *");
    await submit();
    expect(alert()).toContain("8 KiB");
    expect(problem("prompt")).toBe(alert());
    expect(api.createRoutine).not.toHaveBeenCalled();
    await type("prompt", "오늘 할 일을 정리해 줘");
    await submit();
    const base = { is_test: false, execution_mode: "channel", agent_id: "agent-1" };
    expect(api.createRoutine).toHaveBeenLastCalledWith({ ...base, prompt: "오늘 할 일을 정리해 줘", schedule: "0 9 * * *" });
    await choose("frequency", "once");
    await type("next_due_at", "2027-01-15T09:00");
    await submit();
    expect(api.createRoutine).toHaveBeenLastCalledWith({
      ...base, prompt: "오늘 할 일을 정리해 줘", next_due_at: new Date(2027, 0, 15, 9).toISOString(),
    });

    await choose("kind", "watch");
    await type("name", "바뀐 공지 알려 줘");
    await type("description", "공지가 바뀌면 알려요.");
    const watch = { ...base, name: "바뀐 공지 알려 줘", description: "공지가 바뀌면 알려요.", schedule: "@every 5m", wake_on_check: true };
    await type("url", "http://example.com");
    await submit();
    expect(alert()).toBe("https://로 시작하는 주소를 입력해 주세요.");
    await type("url", "https://example.com/notice");
    await submit();
    const web = { ...watch, script_ref: "builtin/watch-web", check_input: { url: "https://example.com/notice", expect: { changed: true } } };
    expect(api.createRoutine).toHaveBeenLastCalledWith({ ...web, one_shot: false });
    await choose("frequency", "once");
    await submit();
    expect(api.createRoutine).toHaveBeenLastCalledWith({ ...web, one_shot: true });
    await choose("expect", "contains");
    await type("contains", "  ");
    api.createRoutine.mockClear();
    await submit();
    expect(api.createRoutine).not.toHaveBeenCalled();
    expect(problem("contains")).toBe("이 칸을 채워 주세요.");
    await type("contains", " 1석");
    await submit();
    expect(api.createRoutine.mock.lastCall![0].check_input.expect).toEqual({ contains: " 1석" });
    await choose("expect", "status");
    await type("status", "200");
    await submit();
    expect(api.createRoutine.mock.lastCall![0].check_input.expect).toEqual({ status: 200 });
    await choose("target", "build");
    await type("repo", "example/project");
    await type("run_id", "123");
    await submit();
    const build = { ...watch, script_ref: "builtin/watch-build" };
    expect(api.createRoutine).toHaveBeenLastCalledWith({ ...build, one_shot: true, check_input: { repo: "example/project", run_id: 123 } });
    await choose("frequency", "repeat");
    await type("workflow", "ci.yml");
    await submit();
    expect(api.createRoutine).toHaveBeenLastCalledWith({ ...build, one_shot: false, check_input: { repo: "example/project", workflow: "ci.yml" } });
    await choose("target", "mail");
    await type("from_contains", " example.org");
    await type("subject_contains", "release ");
    await submit();
    expect(api.createRoutine).toHaveBeenLastCalledWith({
      ...watch, script_ref: "builtin/watch-mail", one_shot: false, check_input: { from_contains: " example.org", subject_contains: "release " },
    });
  });

  it.each([
    [{ mode: "auto", provider: "codex", model: "m1", reason: "selected:상:most" }, "오토 · Codex · m1 · 난이도 상 · 남은 사용량이 가장 많음"],
    [{ mode: "auto", provider: "claude", model: "m2", reason: "selected:극상:hardest" }, "오토 · Claude · m2 · 난이도 극상 · 가장 어려운 일에 먼저 쓰는 AI"],
    [{ mode: "auto", provider: "claude", model: null, reason: "no_candidates" }, "오토 · Claude · 쓸 수 있는 AI가 없어 평소 AI로 실행"],
    [{ mode: "fixed", provider: "claude", model: "sonnet" }, "고정 · Claude · sonnet"],
  ])("shows the AI and reason of a run %#", async (ai, shown) => {
    await act(async () => {
      root.render(<RoutineRunAi run={{ run_spec: { ai } } as unknown as RoutineRunRecord} t={koT} />);
    });
    expect(container.textContent).toBe(shown);
  });

  async function submitNew(language: "en" | "ko", name: string, description: string) {
    await act(async () => {
      root.render(
        <RoutineForm language={language} t={language === "ko" ? koT : enT} onCancel={vi.fn()} onSaved={vi.fn()} />,
      );
    });
    await choose("kind", "script");
    container.querySelector<HTMLInputElement>('input[name="name"]')!.value = name;
    container.querySelector<HTMLTextAreaElement>('textarea[name="description"]')!.value = description;
    container.querySelector<HTMLInputElement>('input[name="script_ref"]')!.value = "water.js";
    await act(async () => {
      container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
  }

  it("saves an English name and description on the English screen without showing Korean", async () => {
    api.createRoutine.mockResolvedValue({ routine: makeRoutine() });
    await submitNew("en", "Water reminder", "Every hour, remind me to drink water.");

    expect(api.createRoutine).toHaveBeenCalledWith(expect.objectContaining({
      name: "Water reminder",
      description: "Every hour, remind me to drink water.",
    }));
    expect(container.innerHTML).not.toMatch(/[가-힣]/);
  });

  it.each([
    ["ko", "Water reminder", "매시간 물을 마셔요.", "이름을 한국어로 입력해 주세요."],
    ["ko", "물 마시기", "Every hour.", "언제 무엇을 해 주는지 한국어 한 줄로 입력해 주세요."],
    ["en", " ", "Every hour.", "Enter a name."],
    ["en", "Water reminder", " ", "Describe what happens and when in one line."],
    ["en", "Water reminder", "Every hour.\nDrink water.", "Describe what happens and when in one line."],
  ] as const)("refuses %s input %j / %j", async (language, name, description, message) => {
    await submitNew(language, name, description);

    expect(container.querySelector('[role="alert"]')?.textContent).toBe(message);
    expect(api.createRoutine).not.toHaveBeenCalled();
  });
});
