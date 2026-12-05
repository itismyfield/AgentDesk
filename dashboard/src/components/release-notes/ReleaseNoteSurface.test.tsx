// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReleaseNote } from "../../api/releaseNotes";
import ReleaseNoteSurface from "./ReleaseNoteSurface";
import { RELEASE_NOTES_CATALOG_ID } from "./releaseNotesCatalog";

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
      { version: "1.0", createSurface: { surfaceId: SURFACE, catalogId: RELEASE_NOTES_CATALOG_ID } },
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
});
