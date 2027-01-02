// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import AgentFormModal from "./AgentFormModal";
import { BLANK } from "./constants";

vi.mock("../../api/providers", () => ({
  useProviderCatalog: () => ({ entries: [], selectableIds: ["claude"], loading: false, error: null }),
  catalogLabel: (_: unknown, id: string) => id,
}));

let root: Root;
let container: HTMLDivElement;
const onClose = vi.fn();
const button = (label: string) => [...document.querySelectorAll("button")].find((item) => item.textContent === label)!;

beforeEach(async () => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  onClose.mockReset();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root.render(
    <MemoryRouter><AgentFormModal isKo locale="ko" tr={(ko) => ko} form={{ ...BLANK, name: "DORO" }} isEdit={false} saving={false} onSave={vi.fn()} onClose={onClose} /></MemoryRouter>,
  ));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

it("only offers names that can be saved in Japanese and Chinese edits", async () => {
  for (const locale of ["ja", "zh"]) {
    await act(async () => root.render(
      <MemoryRouter><AgentFormModal isKo={false} locale={locale} tr={(_, en) => en} form={{ ...BLANK, name: "Ada" }} isEdit saving={false} onSave={vi.fn()} onClose={onClose} /></MemoryRouter>,
    ));
    expect(document.querySelector("#agent-name")).not.toBeNull();
    expect(document.querySelector("#agent-name-ja, #agent-name-zh")).toBeNull();
  }
});

it("closes at once when nothing changed and asks first when something did", async () => {
  await act(async () => button("취소").click());
  expect(onClose).toHaveBeenCalledTimes(1);

  const name = document.querySelector<HTMLInputElement>("#agent-name")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(name, "MIFA");
    name.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => button("취소").click());
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(document.body.textContent).toContain("저장하지 않은 내용이 있어요.");
  await act(async () => button("버리고 나가기").click());
  expect(onClose).toHaveBeenCalledTimes(2);
});
