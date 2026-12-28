// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Agent } from "../types";

const api = vi.hoisted(() => ({ getAgent: vi.fn(), updateAgent: vi.fn() }));
vi.mock("../api", async (original) => ({ ...(await original<object>()), ...api }));
vi.mock("../api/providers", async (original) => ({
  ...(await original<object>()),
  useProviderCatalog: () => ({ selectableIds: ["claude", "codex"], entries: [], loading: false, error: null }),
}));
vi.mock("../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [], useWorkspaceAgentsRetry: () => null, useWorkspace: () => ({ sessions: [], sessionsFailed: false }) }));
vi.mock("./agent-manager/AgentsTab", () => ({
  default: ({ onEditAgent, onDuplicateAgent }: Record<"onEditAgent" | "onDuplicateAgent", (agent: Agent) => void>) => (
    <>
      {ROWS.map((row) => (
        <span key={row.id}>
          <button type="button" data-testid={`edit-${row.id}`} onClick={() => onEditAgent(row)} />
          <button type="button" data-testid={`duplicate-${row.id}`} onClick={() => onDuplicateAgent(row)} />
        </span>
      ))}
    </>
  ),
}));

import AgentManagerView from "./AgentManagerView";

const ROWS = ["a", "b"].map((id) => ({ id, name: `Row ${id}`, name_ko: "", cli_provider: "codex" }) as unknown as Agent);
const detail = (id: string) => ({ ...ROWS.find((row) => row.id === id)!, name: `Detail ${id}`, prompt_content: `${id} body`, prompt_path: `/p/${id}.md` });
const reads: Record<string, { resolve: (agent: Agent) => void; reject: (error: Error) => void }> = {};
let root: Root;

const all = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)];
const click = async (selector: string) => {
  await act(async () => all(selector)[0].click());
  await act(vi.dynamicImportSettled);
};
const button = (label: string) => all("[role=dialog] button").find((el) => el.textContent?.trim() === label || el.getAttribute("aria-label") === label);
const press = (label: string) => act(async () => button(label)!.click());
const dialog = () => document.querySelector("[role=dialog]")?.textContent ?? "";
const nameField = () => document.querySelector<HTMLInputElement>("#agent-name");

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(console, "error").mockImplementation(() => undefined);
  api.getAgent.mockReset().mockImplementation((id: string) => new Promise((resolve, reject) => { reads[id] = { resolve, reject }; }));
  api.updateAgent.mockReset().mockResolvedValue(ROWS[0]);
  root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () => root.render(
    <MemoryRouter>
      <AgentManagerView agents={ROWS} language="ko" onAgentsChange={() => undefined} />
    </MemoryRouter>,
  ));
});
afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

describe("agent edit dialog", () => {
  it("offers no field or save until the detail is read, then fills the form with it", async () => {
    await click('[data-testid="edit-a"]');
    expect(dialog()).toContain("에이전트 수정");
    expect(dialog()).toContain("에이전트 설정을 불러오는 중이에요.");
    expect(nameField()).toBeNull();
    expect(button("저장")).toBeUndefined();

    await act(async () => reads.a.resolve(detail("a")));
    expect(nameField()!.value).toBe("Detail a");
    expect(all("textarea").map((el) => (el as HTMLTextAreaElement).value)).toContain("a body");
    expect(button("저장")).toBeDefined();
    expect(document.activeElement).toBe(nameField());
  });

  it("offers a retry instead of a save when the detail cannot be read", async () => {
    await click('[data-testid="edit-a"]');
    await act(async () => reads.a.reject(new Error("504")));
    expect(nameField()).toBeNull();
    expect(button("저장")).toBeUndefined();

    await press("다시 시도");
    await act(async () => reads.a.resolve(detail("a")));
    expect(nameField()!.value).toBe("Detail a");
  });

  it("drops a late answer of one agent after another was opened", async () => {
    await click('[data-testid="edit-a"]');
    await press("닫기");
    await click('[data-testid="edit-b"]');
    await act(async () => reads.a.resolve(detail("a")));
    expect(nameField()).toBeNull();
    await act(async () => reads.b.resolve(detail("b")));
    expect(nameField()!.value).toBe("Detail b");
  });
});

it("builds the duplicate draft once, from the detail", async () => {
  await click('[data-testid="duplicate-a"]');
  expect(document.querySelector("#wizard-role-id")).toBeNull();
  expect(button("다음")).toBeUndefined();

  await act(async () => reads.a.resolve(detail("a")));
  expect(document.querySelector<HTMLInputElement>("#wizard-role-id")!.value).toBe("a-copy");
  expect(all("[role=dialog] input").map((el) => (el as HTMLInputElement).value)).toContain("Detail a Copy");
  expect(button("다음")).toBeDefined();
});
