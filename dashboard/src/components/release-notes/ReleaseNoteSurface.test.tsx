// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReleaseNote } from "../../api/releaseNotes";
import ReleaseNoteSurface from "./ReleaseNoteSurface";
import { RELEASE_NOTES_CATALOG_ID } from "./releaseNotesCatalog";

const tr = (ko: string) => ko;
const SURFACE = "release-notes-20261203";

function note(dataModel: Record<string, unknown>, extra: object[] = []): ReleaseNote {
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
          components: [
            { id: "root", component: "Column", children: ["h", "sum", "stats", "timeline", "areas"] },
            { id: "h", component: "Text", text: "#### 입력·대기열" },
            { id: "sum", component: "Text", text: { "@call": "formatString", args: { value: "배포 ${/stats/0/value}회" } } },
            { id: "stats", component: "StatTiles", stats: { "@path": "/stats" } },
            { id: "timeline", component: "DeployTimeline", timeline: { "@path": "/timeline" } },
            { id: "areas", component: "AreaBars", areas: { "@path": "/areas" } },
            ...extra,
          ],
        },
      },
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
  await act(async () => {
    root!.render(<ReleaseNoteSurface note={value} tr={tr} />);
    await new Promise((resolve) => setTimeout(resolve, 50));
  });
  return host;
}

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
    expect(view.querySelector("h4")?.textContent).toBe("입력·대기열");
    expect(view.textContent).toContain("배포 26회");
    expect(view.querySelector("[data-testid=release-note-stats]")?.textContent).toContain("26");
    expect(view.querySelector("[data-testid=release-note-timeline] li")?.getAttribute("aria-label")).toBe("12-03 (목): 배포 1회, 머지 2회");
    expect(view.querySelector("[data-testid=release-note-areas]")?.textContent).toContain("12건 · PR 13개");
  });

  it("takes every number from data_model, so changing the model changes the screen", async () => {
    let view = await draw(note(model(26)));
    expect(view.querySelector("[data-testid=release-note-stats] dd span")?.textContent).toBe("26");
    view = await draw(note(model(10633)));
    expect(view.querySelector("[data-testid=release-note-stats] dd span")?.textContent).toBe("10,633");
    expect(view.textContent).toContain("배포 10633회");
  });

  it("drops only the block whose data is malformed and reports unknown components", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const broken = { ...model(26), areas: [{ key: "input", label: "입력", count: "many" }] };
    const view = await draw(note(broken, [{ id: "x", component: "Chart" }]));
    expect(view.querySelector("[data-testid=release-note-areas]")).toBeNull();
    expect(view.querySelector("[data-testid=release-note-stats]")).not.toBeNull();
    expect(error).toHaveBeenCalled();
  });
});
