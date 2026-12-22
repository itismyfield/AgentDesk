// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { TurnToolCallList, type TurnToolCall } from "./TurnToolCallList";

const tr = (_: string, en: string) => en;
const call = (id: string, patch: Partial<TurnToolCall> = {}): TurnToolCall => ({
  id, tool: "Bash", at: `11:00:00 #${id}`, status: "done", input: `run ${id}`, ...patch,
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const render = (calls: TurnToolCall[]) => act(async () => root.render(<TurnToolCallList calls={calls} tr={tr} />));
const rows = () => [...container.querySelectorAll<HTMLButtonElement>("[data-tool-call]")];
const button = (name: string) => [...container.querySelectorAll<HTMLButtonElement>("button")].find((item) => item.textContent === name);

describe("TurnToolCallList", () => {
  it("names the list, counts each tool once and opens one row at a time", async () => {
    await render([call("1"), call("2", { tool: "Read" }), call("3")]);
    expect(container.querySelector("ul")!.getAttribute("aria-label")).toBe("Tool calls");
    expect(container.querySelector('[data-testid="turn-tool-counts"]')!.textContent).toBe("Bash 2Read 1");

    await act(async () => rows()[0]!.click());
    expect(rows().map((row) => row.getAttribute("aria-expanded"))).toEqual(["true", "false", "false"]);
    await act(async () => rows()[2]!.click());
    expect(rows().map((row) => row.getAttribute("aria-expanded"))).toEqual(["false", "false", "true"]);
    await act(async () => rows()[2]!.click());
    expect(rows().map((row) => row.getAttribute("aria-expanded"))).toEqual(["false", "false", "false"]);
  });

  it("narrows to failed calls and back", async () => {
    await render([call("1"), call("2", { status: "failed" })]);
    const filter = button("Failed only 1")!;
    expect(filter.getAttribute("aria-pressed")).toBe("false");
    await act(async () => filter.click());
    expect(filter.getAttribute("aria-pressed")).toBe("true");
    expect(rows().map((row) => row.dataset.toolCall)).toEqual(["2"]);
    await act(async () => filter.click());
    expect(rows()).toHaveLength(2);
  });

  it("offers no failed filter when it would change nothing", async () => {
    await render([call("1")]);
    expect(button("Failed only 0")).toBeUndefined();
    await render([call("1", { status: "failed" })]);
    expect(button("Failed only 1")).toBeUndefined();
  });

  it("draws long turns fifty calls at a time", async () => {
    await render(Array.from({ length: 70 }, (_, index) => call(String(index + 1))));
    expect(rows()).toHaveLength(50);
    await act(async () => button("Show 20 more")!.click());
    expect(rows()).toHaveLength(70);
    expect(button("Show 20 more")).toBeUndefined();
  });
});
