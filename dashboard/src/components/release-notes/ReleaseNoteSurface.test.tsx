// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReleaseNote } from "../../api/releaseNotes";
import ReleaseNoteSurface from "./ReleaseNoteSurface";

const tr = (ko: string) => ko;
const SURFACE = "release-notes-20261203";

const BLOCKS = [
  { id: "h", component: "Text", text: "#### 입력·대기열" },
  { id: "sum", component: "Text", text: { "@call": "formatString", args: { value: "배포 ${/stats/0/value}회" } } },
  { id: "stats", component: "StatTiles", stats: { "@path": "/stats" } },
  { id: "timeline", component: "DeployTimeline", timeline: { "@path": "/timeline" } },
  { id: "areas", component: "AreaBars", areas: { "@path": "/areas" } },
];

function note(dataModel: Record<string, unknown> | null, components: object[] = BLOCKS, extraMessages: object[] = []): ReleaseNote {
  return {
    id: "1",
    period_start: "2026-11-27",
    period_end: "2026-12-03",
    title: "릴리스 노트",
    created_at: "2026-12-03T00:00:00Z",
    updated_at: "2026-12-03T00:00:00Z",
    messages: [
      { version: "1.0", createSurface: { surfaceId: SURFACE, catalogId: "https://agentdesk.local/a2ui/catalogs/release-notes/v1/catalog.json" } },
      {
        version: "1.0",
        updateComponents: {
          surfaceId: SURFACE,
          components: [{ id: "root", component: "Column", children: components.map((c) => (c as { id: string }).id) }, ...components],
        },
      },
      ...extraMessages,
    ],
    data_model: dataModel,
  };
}

const model = (deploys: number) => ({
  stats: [{ key: "deploys", label: "배포", value: deploys, unit: "회", note: "마지막 배포 12-03 14:40" }],
  timeline: {
    end: "2026-12-03T15:18:00+09:00",
    days: [{ date: "2026-12-03", label: "12-03 (목)", deploys: 1, merges: 2 }],
    deploys: [{ at: "2026-12-03T14:40:00+09:00", sha: "c28732c52", prs: [8436, 8438] }],
    merges: ["2026-12-03T02:36:27+09:00", "2026-12-03T03:07:17+09:00"],
  },
  areas: [{ key: "input", label: "입력·대기열", count: 12, prCount: 13 }],
});

let root: Root | null = null;
let host: HTMLDivElement | null = null;

async function draw(value: ReleaseNote) {
  host ??= document.body.appendChild(document.createElement("div"));
  root ??= createRoot(host);
  await act(async () => root!.render(<ReleaseNoteSurface note={value} tr={tr} />));
  return host;
}

const byTestId = (view: HTMLElement, id: string) => view.querySelector(`[data-testid="${id}"]`);
const headings = (view: HTMLElement) => [...view.querySelectorAll("h1, h2, h3, h4")].map((h) => h.textContent);

afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("ReleaseNoteSurface", () => {
  it("draws basic text as markdown and the three custom blocks from the data model", async () => {
    const view = await draw(note(model(26)));
    await vi.waitFor(() => expect(byTestId(view, "release-note-areas")?.textContent).toContain("12건 · PR 13개"));
    expect(headings(view)).toContain("입력·대기열");
    expect(view.textContent).toContain("배포 26회");
    expect(byTestId(view, "release-note-stats")?.textContent).toContain("26");
    expect(byTestId(view, "release-note-timeline")?.textContent).toContain("배포 1 · 머지 2");
    expect(byTestId(view, "release-note-skipped")).toBeNull();
  });

  it("takes every number from data_model, so changing the model changes the screen", async () => {
    let view = await draw(note(model(26)));
    await vi.waitFor(() => expect(view.textContent).toContain("배포 26회"));
    view = await draw(note(model(10633)));
    await vi.waitFor(() => expect(byTestId(view, "release-note-stats")?.textContent).toContain("10,633"));
    expect(view.textContent).toContain("배포 10633회");
  });

  it("ignores numbers the messages carry themselves", async () => {
    const smuggled = { version: "1.0", updateDataModel: { surfaceId: SURFACE, path: "/", value: model(999) } };
    const view = await draw(note(null, BLOCKS, [smuggled]));
    await vi.waitFor(() => expect(headings(view)).toContain("입력·대기열"));
    expect(view.textContent).not.toContain("999");
    expect(byTestId(view, "release-note-stats")).toBeNull();
  });

  it("names components the catalog cannot draw and keeps the rest", async () => {
    const view = await draw(note(model(26), [...BLOCKS, { id: "x", component: "Chart" }]));
    await vi.waitFor(() => expect(byTestId(view, "release-note-skipped")?.textContent).toContain("지원하지 않는 요소: Chart"));
    expect(byTestId(view, "release-note-stats")).not.toBeNull();
  });

  it("drops only the block whose data is malformed", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const view = await draw(note({ ...model(26), areas: [{ key: "input", label: "입력", count: "many" }] }));
    await vi.waitFor(() => expect(byTestId(view, "release-note-stats")).not.toBeNull());
    expect(byTestId(view, "release-note-areas")).toBeNull();
    expect(error).toHaveBeenCalledWith("Release note areas data is malformed:", expect.anything());
  });

  it("does not load images named in note markdown", async () => {
    const view = await draw(note(model(26), [{ id: "img", component: "Text", text: "![추적](https://example.com/a.png) 본문" }]));
    await vi.waitFor(() => expect(view.textContent).toContain("본문"));
    expect(view.querySelector("img")).toBeNull();
  });

  it("binds only valid verification captures, folds tall previews and opens the original", async () => {
    const observers = new Map<Element, () => void>();
    vi.stubGlobal("ResizeObserver", class {
      constructor(private readonly measure: () => void) {}
      observe(target: Element) {
        observers.set(target, this.measure);
      }
      disconnect() {
        for (const [target, measure] of observers) {
          if (measure === this.measure) observers.delete(target);
        }
      }
    });
    const capture = { issue: 8679, caption: "모바일에서 펼친 화면", assetName: "2026-12-03-8679-모바일 화면.webp" };
    const block = { id: "probe", component: "VerificationCapture", capture: { "@path": "/captures/0" } };
    const missing = { ...capture, caption: "누락된 화면", assetName: "2026-12-03-8679-missing.png" };
    const view = await draw(note({ ...model(26), captures: [missing] }, [...BLOCKS, block]));
    await vi.waitFor(() => expect(view.textContent).toContain(missing.caption));
    const pending = view.querySelector("img")!;
    const pendingTrigger = pending.closest("button")!;
    expect(pendingTrigger.disabled).toBe(true);
    await act(async () => pendingTrigger.click());
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    act(() => { pending.dispatchEvent(new Event("error")); });
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(view.querySelector('[role="status"]')).not.toBeNull();

    await draw(note({ ...model(26), captures: [capture] }, [...BLOCKS, block]));
    await vi.waitFor(() => expect(view.textContent).toContain(capture.caption));
    expect(view.textContent).toContain("#8679");
    const image = view.querySelector("img")!;
    const url = `/api/release-notes/assets/${encodeURIComponent(capture.assetName)}`;
    expect(image.getAttribute("src")).toBe(url);
    expect(image.alt).toContain(capture.caption);
    const trigger = image.closest("button")!;
    const toggle = () => view.querySelector<HTMLButtonElement>("button[aria-expanded]");
    const resize = () => observers.get(image)?.();
    const bounds = vi.spyOn(image, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 358, 716));
    act(() => resize());
    expect(trigger.style.maxHeight).toBe("320px");
    expect(trigger.disabled).toBe(true);
    expect(trigger.labels?.length).toBe(0);
    expect(toggle()).toBeNull();
    await act(async () => trigger.click());
    expect(document.querySelector('[role="dialog"]')).toBeNull();

    act(() => { image.dispatchEvent(new Event("load")); });
    expect(trigger.disabled).toBe(false);
    expect(trigger.labels?.length).toBe(1);
    expect(toggle()?.getAttribute("aria-expanded")).toBe("false");
    expect(trigger.style.maxHeight).toBe("320px");
    act(() => toggle()!.click());
    expect(toggle()?.getAttribute("aria-expanded")).toBe("true");
    expect(trigger.style.maxHeight).toBe("");
    act(() => toggle()!.click());
    expect(trigger.style.maxHeight).toBe("320px");
    bounds.mockReturnValue(new DOMRect(0, 0, 160, 320));
    act(() => resize());
    expect(toggle()).toBeNull();
    expect(trigger.style.maxHeight).toBe("");
    bounds.mockReturnValue(new DOMRect(0, 0, 161, 322));
    act(() => resize());
    expect(trigger.style.maxHeight).toBe("320px");
    trigger.focus();
    await act(async () => trigger.click());
    const dialog = document.querySelector('[role="dialog"]')!;
    expect(dialog.querySelector("img")?.getAttribute("src")).toBe(url);
    await act(async () => dialog.querySelector("button")!.click());
    await vi.waitFor(() => expect(document.activeElement).toBe(trigger));
    act(() => { image.dispatchEvent(new Event("error")); });
    expect(view.querySelector("img")).toBeNull();
    expect(view.querySelector('[role="status"]')).not.toBeNull();
    expect(byTestId(view, "release-note-stats")).not.toBeNull();

    const invalid = [
      "https://example.com/a.png", "../a.png", "2026-12-03-8679-a/b.png", "2026-12-03-8679-a\\b.png",
      "2026-12-03-8679-%2Fetc.png", "2026-12-03-8679-a.svg", "2026-02-30-8679-a.png", "2026-12-03-99-a.jpeg",
    ].map((assetName) => ({ ...capture, assetName }));
    invalid.push({ ...capture, caption: " " });
    vi.spyOn(console, "error").mockImplementation(() => {});
    await draw(note({ captures: invalid }, [
      { id: "text", component: "Text", text: "다른 블록" },
      ...invalid.map((_, i) => ({ ...block, id: `bad${i}`, capture: { "@path": `/captures/${i}` } })),
    ]));
    await vi.waitFor(() => expect(view.textContent).toContain("다른 블록"));
    expect(view.querySelector("img")).toBeNull();
  });
});
