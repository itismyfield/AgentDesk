// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReleaseNote } from "../../api/releaseNotes";
import { beginAuthentication, getAuthSnapshot, requireAuthentication, resolveAuthentication } from "../../api/authState";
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
  beginAuthentication(null);
  resolveAuthentication(getAuthSnapshot().generation, true, false);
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
  it("binds only valid local demo assets and never starts playback automatically", async () => {
    const video = {
      issue: 8679, caption: "시연 화면",
      assetName: "2026-12-03-8679-시연 화면.mp4", posterName: "2026-12-03-8679-포스터.webp",
    };
    const block = { id: "demo", component: "DemoVideo", video: { "@path": "/videos/0" } };
    const view = await draw(note({ ...model(26), videos: [video] }, [...BLOCKS, block]));
    const url = (name: string) => `/api/release-notes/assets/${encodeURIComponent(name)}`;
    await vi.waitFor(() => expect(view.querySelector("video")).not.toBeNull());
    const element = view.querySelector("video")!;
    expect(element.getAttribute("src")).toBe(url(video.assetName));
    expect(element.getAttribute("poster")).toBe(url(video.posterName));
    expect(element.hasAttribute("controls")).toBe(true);
    expect(element.hasAttribute("playsinline")).toBe(true);
    expect(element.hasAttribute("autoplay")).toBe(false);
    expect(element.paused).toBe(true);
    expect(element.classList.contains("w-full")).toBe(true);
    expect(element.classList.contains("max-w-full")).toBe(true);
    expect(element.closest("figure")?.classList.contains("min-w-0")).toBe(true);
    expect(view.querySelector(`a[href="${url(video.assetName)}"]`)).not.toBeNull();
    expect(byTestId(view, "release-note-skipped")).toBeNull();
    expect(byTestId(view, "release-note-stats")).not.toBeNull();

    await draw(note({ videos: [{ ...video, assetName: "2026-12-03-8679-clip.webm" }] }, [block]));
    await vi.waitFor(() => expect(view.querySelector("video")?.getAttribute("src")).toBe(url("2026-12-03-8679-clip.webm")));
    act(() => view.querySelector("video")!.dispatchEvent(new Event("error")));
    expect(view.querySelector('[role="status"]')).not.toBeNull();
    expect(view.querySelector("video")).toBeNull();

    const invalid = [
      { ...video, assetName: "https://example.com/clip.mp4" },
      { ...video, assetName: "../clip.webm" },
      { ...video, assetName: "2026-12-03-8679-dir/clip.mp4" },
      { ...video, assetName: "2026-12-03-8679-%2Fclip.mp4" },
      { ...video, assetName: "2026-12-03-8679-clip.png" },
      { ...video, assetName: "2026-12-03-8679-clip.mp4\n" },
      { ...video, assetName: `2026-12-03-8679-${"한".repeat(700)}.mp4` },
      { ...video, assetName: "2026-02-30-8679-clip.mp4" },
      { ...video, assetName: "2026-12-03-99-clip.mp4" },
      { ...video, posterName: "https://example.com/poster.png" },
      { ...video, posterName: "2026-12-03-99-poster.webp" },
      { ...video, posterName: "2026-12-04-8679-poster.webp" },
      { ...video, posterName: "2026-12-03-8679-clip.mp4" },
      { ...video, posterName: undefined },
      { ...video, caption: " " },
    ];
    vi.spyOn(console, "error").mockImplementation(() => {});
    await draw(note({ videos: invalid }, [
      { id: "copy", component: "Text", text: "다른 블록" },
      ...invalid.map((_, i) => ({ ...block, id: `badVideo${i}`, video: { "@path": `/videos/${i}` } })),
    ]));
    await vi.waitFor(() => expect(view.textContent).toContain("다른 블록"));
    expect(view.querySelector("video")).toBeNull();
    expect(view.querySelector('a[href^="/api/release-notes/assets/"]')).toBeNull();
  });

  it("loads protected demo and capture assets with credentials and revokes them when the tab signs out", async () => {
    const token = "fixture-credential";
    beginAuthentication(token);
    resolveAuthentication(getAuthSnapshot().generation, true, true);
    const videoName = "2026-12-03-8679-clip.mp4";
    const posterName = "2026-12-03-8679-poster.png";
    const fetchAsset = vi.fn(async (url: string, options: RequestInit) => {
      expect(options.cache).toBe("no-store");
      expect(options.redirect).toBe("error");
      expect(new Headers(options.headers).get("Authorization")).toBe(`Bearer ${token}`);
      const mime = url.endsWith(".mp4") ? "video/mp4" : "image/png";
      return new Response(new Blob(["fixture"], { type: mime }), { headers: { "Content-Type": mime } });
    });
    vi.stubGlobal("fetch", fetchAsset);
    let id = 0;
    const create = vi.spyOn(URL, "createObjectURL").mockImplementation(() => `blob:asset-${++id}`);
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const view = await draw(note({
      videos: [{ issue: 8679, caption: "Demo", assetName: videoName, posterName }],
      captures: [{ issue: 8679, caption: "Capture", assetName: posterName }],
    }, [
      { id: "demo", component: "DemoVideo", video: { "@path": "/videos/0" } },
      { id: "capture", component: "VerificationCapture", capture: { "@path": "/captures/0" } },
    ]));
    await vi.waitFor(() => expect(view.querySelector("video")?.getAttribute("src")).toMatch(/^blob:asset-/));
    await vi.waitFor(() => expect(view.querySelector("img")?.getAttribute("src")).toMatch(/^blob:asset-/));
    const element = view.querySelector("video")!;
    expect(element.getAttribute("poster")).toMatch(/^blob:asset-/);
    expect(view.querySelector('a[href^="blob:asset-"]')?.getAttribute("href")).toBe(element.getAttribute("src"));
    expect(view.innerHTML).not.toContain(token);
    expect(fetchAsset.mock.calls.map(([url]) => url).sort()).toEqual(
      [posterName, posterName, videoName].map((name) => `/api/release-notes/assets/${name}`).sort(),
    );
    const allUrls = create.mock.results.map(({ value }) => value);
    expect(allUrls).toHaveLength(3);
    act(() => requireAuthentication("signed out"));
    for (const url of allUrls) expect(revoke).toHaveBeenCalledWith(url);
    expect(view.querySelector("video")).toBeNull();
    expect(view.querySelector("img")).toBeNull();
    expect(view.querySelector('a[href^="blob:"]')).toBeNull();
  });

  it("discards pending media from an obsolete credential and refuses a mismatched response MIME", async () => {
    const begin = () => {
      beginAuthentication("fixture-credential");
      resolveAuthentication(getAuthSnapshot().generation, true, true);
    };
    begin();
    const pending: Array<(response: Response) => void> = [];
    const fetchAsset = vi.fn(() => new Promise<Response>((resolve) => pending.push(resolve)));
    vi.stubGlobal("fetch", fetchAsset);
    const create = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:fixture");
    const video = { issue: 8679, caption: "Demo", assetName: "2026-12-03-8679-clip.mp4", posterName: "2026-12-03-8679-poster.png" };
    const block = { id: "demo", component: "DemoVideo", video: { "@path": "/videos/0" } };
    const view = await draw(note({ videos: [video] }, [block]));
    await vi.waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => {
      requireAuthentication("signed out");
      pending[0](new Response("video", { headers: { "Content-Type": "video/mp4" } }));
      pending[1](new Response("poster", { headers: { "Content-Type": "image/png" } }));
    });
    expect(create).not.toHaveBeenCalled();
    expect(view.querySelector("video")).toBeNull();
    vi.stubGlobal("fetch", vi.fn(async () => new Response("<html>", { headers: { "Content-Type": "text/html" } })));
    act(begin);
    await draw(note({ videos: [video] }, [block]));
    await vi.waitFor(() => expect(view.querySelector('[role="status"]')?.textContent).toMatch(/불러오지 못했|Could not load/));
    expect(view.querySelector("video")).toBeNull();
    expect(create).not.toHaveBeenCalled();
  });

});
