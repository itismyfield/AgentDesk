// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import ReactDOM, { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_SETTINGS } from "./types";

const fetchDashboardBootstrap = vi.hoisted(() => vi.fn());
const fetchBootstrapSessions = vi.hoisted(() => vi.fn());
const fetchBootstrapStats = vi.hoisted(() => vi.fn());
vi.mock("./app/useDashboardSocket", () => ({
  useDashboardSocket: () => ({ wsConnected: false }),
}));
vi.mock("./app/bootstrapQuery", () => ({
  dashboardBootstrapQueryKey: ["dashboard", "bootstrap"],
  dashboardBootstrapSessionsQueryKey: ["dashboard", "bootstrap", "sessions"],
  dashboardBootstrapStatsQueryKey: ["dashboard", "bootstrap", "stats"],
  fetchDashboardBootstrap,
  fetchBootstrapSessions,
  fetchBootstrapStats,
}));

import App from "./App";
import { OverlayProvider } from "./components/common/overlay";

async function settle() {
  for (let i = 0; i < 10; i += 1) {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  }
}

describe("dashboard bootstrap", () => {
  let container: HTMLDivElement;
  let root: Root;
  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(JSON.stringify({ sessions: [] }), { status: 200, headers: { "Content-Type": "application/json" } })),
    );
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    fetchDashboardBootstrap.mockReset();
    fetchBootstrapSessions.mockReset();
    fetchBootstrapStats.mockReset();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    vi.useRealTimers();
    history.replaceState(null, "", "/");
  });

  it("shows a retry when the first load fails instead of spinning forever", async () => {
    fetchDashboardBootstrap.mockRejectedValue(new Error("offline"));
    fetchBootstrapSessions.mockResolvedValue([]);
    fetchBootstrapStats.mockResolvedValue(null);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(<QueryClientProvider client={client}><App /></QueryClientProvider>);
    });
    await settle();
    expect(container.querySelector("[data-testid='bootstrap-loading']")).toBeNull();
    expect(container.querySelector("[data-testid='bootstrap-error']")?.textContent).toMatch(/Could not load|불러오지 못/);
    await act(async () => { container.querySelector<HTMLButtonElement>("[data-testid='bootstrap-retry']")!.click(); });
    await settle();
    expect(fetchDashboardBootstrap).toHaveBeenCalledTimes(2);
    expect(container.querySelector("[data-testid='bootstrap-error']")).toBeTruthy();
  });

  it("mounts the shell as soon as core bootstrap resolves while stats and sessions are still in flight", async () => {
    fetchDashboardBootstrap.mockResolvedValue({
      agents: [],
      settings: DEFAULT_SETTINGS,
    });
    // Never resolve sessions or stats during initial assertion
    fetchBootstrapSessions.mockReturnValue(new Promise(() => {}));
    fetchBootstrapStats.mockReturnValue(new Promise(() => {}));
    vi.stubGlobal("fetch", () => new Promise<Response>(() => {}));

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <MemoryRouter initialEntries={["/"]}>
            <OverlayProvider>
              <App />
            </OverlayProvider>
          </MemoryRouter>
        </QueryClientProvider>,
      );
    });
    await settle();
    expect(container.querySelector("[data-testid='bootstrap-loading']")).toBeNull();
    expect(container.querySelector("[data-testid='app-shell-frame']")).toBeTruthy();
    expect(container.querySelector("[data-testid='home-page']")).toBeTruthy();
  });

  it("handoff_page_drives_one_window_and_stops_after_done", async () => {
    vi.useFakeTimers();
    const id = "Abcd_0123456789-abcdAQ";
    const path = `/handoff/${id}`;
    const api = `/api/handoffs/${id}/`;
    const requests: { url: string; init: RequestInit; respond: (response: Response) => void }[] = [];
    let active = 0;
    let peak = 0;
    vi.stubGlobal("fetch", (url: string, init: RequestInit) => new Promise<Response>((resolve) => {
      peak = Math.max(peak, ++active);
      requests.push({ url, init, respond: (response) => { active--; resolve(response); } });
    }));
    const revoke = vi.spyOn(URL, "revokeObjectURL");
    const tick = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    const reply = async (response: Response) => act(async () => { requests.at(-1)!.respond(response); });
    const image = () => container.querySelector("img")!;
    const png = (seq: number, status = 200) => new Response("png", { status, headers: {
      "Content-Type": "image/png", "x-frame-seq": String(seq), "x-px-w": "800", "x-px-h": "400",
    } });
    const loaded = async () => act(async () => { image().dispatchEvent(new Event("load")); });
    const frame = async (seq: number, status = 200) => {
      await reply(png(seq, status));
      await loaded();
    };
    const button = (name: string) =>
      Array.from(container.querySelectorAll("button")).find((b) => b.textContent === name)!;
    const click = async (name: string) => act(async () => { button(name).click(); });
    const body = () => JSON.parse(String(requests.at(-1)!.init.body));
    const tap = async (y: number) => act(async () => {
      image().getBoundingClientRect = () => new DOMRect(10, 20, 320, 320);
      image().dispatchEvent(new MouseEvent("click", { bubbles: true, clientX: 90, clientY: y }));
    });
    container = document.createElement("div");
    container.id = "root";
    document.body.appendChild(container);
    const mount = async (url = path) => {
      if (root) await act(async () => root.unmount());
      history.replaceState(null, "", url);
      vi.resetModules();
      root = createRoot(container);
      vi.spyOn(ReactDOM, "createRoot").mockReturnValue(root);
      const count = requests.length;
      await act(async () => { await import("./main"); });
      await tick(0);
      expect(requests.slice(count).map((r) => r.url)).toEqual(url === path ? [api + "frame"] : []);
      expect(fetchDashboardBootstrap).not.toHaveBeenCalled();
      expect(container.querySelector("#dashboard-token")).toBeNull();
    };
    const stopped = async () => {
      const count = requests.length;
      expect(container.querySelector("img, input")).toBeNull();
      await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
      await tick(5000);
      expect(requests).toHaveLength(count);
    };

    await mount();
    const postInit = { method: "POST", cache: "no-store", referrerPolicy: "same-origin" };
    expect(requests[0].init).toMatchObject({ method: "GET", cache: "no-store", referrerPolicy: "no-referrer" });
    await tick(2500);
    expect(requests).toHaveLength(1);
    await frame(4);
    const first = image().src;
    await tick(999);
    await tap(45);
    expect(requests).toHaveLength(1);
    await tick(1);
    expect(requests[1].url).toBe(api + "frame");
    expect(image().getAttribute("aria-disabled")).toBe("true");
    await tap(180);
    await reply(png(7));
    await tap(140);
    expect(requests).toHaveLength(2);
    await loaded();
    expect(requests).toHaveLength(2);
    expect(revoke).toHaveBeenCalledWith(first);
    await tap(140);
    expect(requests[2].url).toBe(api + "input");
    expect.soft(requests[2].init).toMatchObject(postInit);
    expect(body()).toEqual({ u: 0.25, v: 0.25, frame_seq: 7 });
    const previous = image().src;
    await tick(350);
    await frame(9, 409);
    expect(image().src).not.toBe(previous);
    expect(container.textContent).toContain("다시 탭");
    expect(requests).toHaveLength(3);
    await tap(180);
    expect(body()).toEqual({ u: 0.25, v: 0.5, frame_seq: 9 });
    await tick(320);
    await reply(png(10));
    await tick(100);
    await loaded();
    expect(container.textContent).toContain("420 ms");

    const input = container.querySelector("input")!;
    const type = async (value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await type("가".repeat(1366));
    expect(button("보내기").disabled).toBe(true);
    await type("한글");
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing: true }));
    });
    expect(requests).toHaveLength(4);
    await click("보내기");
    expect(body()).toEqual({ text: "한글" });
    await frame(11);
    expect(input.value).toBe("");
    await click("Tab");
    expect(body()).toEqual({ key: "Tab" });
    await tick(2200);
    expect(requests).toHaveLength(6);
    await frame(12);
    await type("남길 글");
    await tap(180);
    expect(body()).toEqual({ u: 0.25, v: 0.5, frame_seq: 12 });
    await reply(Response.json({ error: "input_refused", message: null }, { status: 409 }));
    expect(container.textContent).toContain("맥에서 직접 해야 해요");
    expect(container.querySelector("img")).toBeNull();
    expect(input.value).toBe("남길 글");
    await tick(1000);
    expect(requests[7].url).toBe(api + "frame");
    await frame(13);
    expect(container.textContent).toContain("맥에서 직접 해야 해요");
    await tap(140);
    expect(body()).toEqual({ u: 0.25, v: 0.25, frame_seq: 13 });
    await frame(14);
    expect(container.textContent).not.toContain("맥에서 직접 해야 해요");
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await tick(3000);
    expect(requests).toHaveLength(9);
    hidden.mockReturnValue(false);
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await tick(1000);
    expect(requests[9].url).toBe(api + "frame");
    await type("남은 글");
    const done = button("다 했어요");
    await act(async () => { done.click(); done.click(); });
    expect(requests).toHaveLength(10);
    await reply(png(15));
    expect(requests[10].url).toBe(api + "done");
    expect.soft(requests[10].init).toMatchObject(postInit);
    await tick(3000);
    expect(requests).toHaveLength(11);
    await reply(Response.json({ ok: true, resume_status: "delivered" }));
    expect(container.textContent).toContain("전달했어요");
    await stopped();

    for (const [status, error, text] of [
      [409, "window_closed", "창이 닫혔어요"],
      [403, "direct_only", "맥에서 직접"],
      [403, "handoff_peer_forbidden", "Tailscale"],
      [410, "handoff_closed", "새 링크"],
    ] as const) {
      await mount();
      await frame(1);
      const src = image().src;
      if (error === "window_closed") await tap(180);
      else await click("Return");
      await reply(Response.json({ error, message: status === 410 ? "아이메시지로 답해 주세요" : null }, { status }));
      expect(container.textContent).toContain(text);
      if (status === 410) expect(container.textContent).toContain("아이메시지로 답해 주세요");
      expect(revoke).toHaveBeenCalledWith(src);
      await stopped();
      if (error === "window_closed" || error === "direct_only") {
        const count = requests.length;
        const finish = button("다 했어요");
        expect(finish).toBeDefined();
        await act(async () => { finish.click(); finish.click(); });
        expect(requests.slice(count).map((r) => r.url)).toEqual([api + "done"]);
        await reply(Response.json({ ok: true, resume_status: "delivered" }));
        expect(container.textContent).toContain("전달했어요");
        await stopped();
        await mount();
        await reply(Response.json({ error }, { status }));
        await stopped();
      }
      expect(container.querySelector("button")).toBeNull();
    }
    for (const [result, text] of [
      [Response.json({ ok: true, resume_status: "failed" }), "전달하지 못했어요"],
      [new Response(null, { status: 503 }), "확인할 수 없어요"],
    ] as const) {
      await mount();
      await frame(1);
      await click("다 했어요");
      await reply(result);
      expect(container.textContent).toContain(text);
      await stopped();
    }
    for (const url of [path + "/extra", path.slice(0, -1) + "R", "/handoff/"]) {
      await mount(url);
      expect(container.textContent).toContain("닫혔어요");
      await stopped();
    }
    await mount();
    const last = requests.at(-1)!;
    await mount(path + "?bad");
    expect(last.init.signal?.aborted).toBe(true);
    await reply(png(14));
    await stopped();
    expect(peak).toBe(1);
  });
});
