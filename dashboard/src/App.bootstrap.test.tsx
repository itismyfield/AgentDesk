// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import ReactDOM, { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useNavigate } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_SETTINGS } from "./types";

vi.mock("./app/useDashboardSocket", () => ({
  useDashboardSocket: () => ({ wsConnected: false }),
}));

import App from "./App";
import { beginAuthentication } from "./api/authState";
import { OverlayProvider } from "./components/common/overlay";

async function settle() {
  for (let i = 0; i < 10; i += 1) {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  }
}

describe("dashboard bootstrap", () => {
  let container: HTMLDivElement;
  let root: Root;
  let bootstrapClient: QueryClient | undefined;
  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    bootstrapClient?.clear();
    bootstrapClient = undefined;
    beginAuthentication(null);
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    vi.useRealTimers();
    history.replaceState(null, "", "/");
  });

  async function mountHome() {
    let navigate!: ReturnType<typeof useNavigate>;
    function Dashboard() {
      navigate = useNavigate();
      return <App />;
    }
    const client = bootstrapClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <MemoryRouter initialEntries={["/"]}>
            <OverlayProvider>
              <Dashboard />
            </OverlayProvider>
          </MemoryRouter>
        </QueryClientProvider>,
      );
    });
    await act(vi.dynamicImportSettled);
    await settle();
    expect(container.querySelector("[data-testid='bootstrap-loading']")).toBeNull();
    expect(container.querySelector("[data-testid='app-shell-frame']")).toBeTruthy();
    expect(container.querySelector("[data-testid='home-page']")).toBeTruthy();
    return navigate;
  }

  it("mounts the shell and home when the initial agent list is unavailable", async () => {
    vi.stubGlobal("fetch", async (url: string) => {
      if (url === "/api/agents") return new Response(null, { status: 400 });
      return Response.json(url === "/api/settings" ? DEFAULT_SETTINGS : { sessions: [] });
    });
    await mountHome();
  });

  it("opens home before sessions resolve and skips /api/stats through stats and back", async () => {
    await import("./components/StatsPageView");
    let resolveSessions!: (response: Response) => void;
    const paths: string[] = [];
    vi.stubGlobal("fetch", async (url: string) => {
      const path = url.split("?")[0];
      paths.push(path);
      if (path === "/api/agents") return Response.json({ agents: [] });
      if (path === "/api/settings") return Response.json(DEFAULT_SETTINGS);
      if (path === "/api/dispatched-sessions") return new Promise<Response>((resolve) => { resolveSessions = resolve; });
      return new Response(null, { status: 400 });
    });

    const navigate = await mountHome();
    await act(async () => { resolveSessions(Response.json({ sessions: [] })); });
    await act(async () => { await navigate("/stats"); });
    await settle();
    expect(container.querySelector("[data-testid='stats-page']")).toBeTruthy();
    await act(async () => { await navigate("/home"); });
    await settle();
    expect(container.querySelector("[data-testid='home-page']")).toBeTruthy();
    expect(paths).not.toContain("/api/stats");
  });

  it("handoff_page_drives_one_window_and_stops_after_done", async () => {
    vi.useFakeTimers();
    const id = "Abcd_0123456789-abcdAQ";
    const path = `/handoff/${id}`;
    const api = `/api/handoff/${id}/`;
    let socket: { onmessage?: (message: { data: Blob }) => void };
    vi.stubGlobal("WebSocket", class {
      onmessage?: (message: { data: Blob }) => void;
      close = vi.fn();
      constructor() { socket = this; }
    });
    const push = async () => act(async () => { socket.onmessage!({ data: new Blob(["jpeg"]) }); });
    const accepted = () => reply(new Response(null, { status: 204 }));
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
    const jpeg = () => new Response("jpeg", { headers: {
      "Content-Type": "image/jpeg", "x-px-w": "800", "x-px-h": "400",
    } });
    const loaded = async () => act(async () => { image().dispatchEvent(new Event("load")); });
    const frame = async () => {
      await reply(jpeg());
      await loaded();
    };
    const button = (name: string) =>
      Array.from(container.querySelectorAll("button")).find((b) => b.textContent === name)!;
    const click = async (name: string) => act(async () => { button(name).click(); });
    const body = () => JSON.parse(String(requests.at(-1)!.init.body));
    const tap = async (y: number) => act(async () => {
      image().getBoundingClientRect = () => new DOMRect(10, 20, 320, 320);
      image().setPointerCapture = vi.fn();
      for (const type of ["pointerdown", "pointerup"]) {
        image().dispatchEvent(new PointerEvent(type, { bubbles: true, clientX: 90, clientY: y }));
      }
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
      expect(requests.slice(count).map((r) => r.url)).toEqual(url === path ? [api + "screen"] : []);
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
    await frame();
    const first = image().src;
    await tick(999);
    await tap(45);
    expect(requests).toHaveLength(1);
    await tick(1);
    await push();
    await loaded();
    expect(requests).toHaveLength(1);
    expect(revoke).toHaveBeenCalledWith(first);
    await tap(140);
    expect(requests[1].url).toBe(api + "input");
    expect.soft(requests[1].init).toMatchObject(postInit);
    expect(body()).toEqual({ u: 0.25, v: 0.25 });
    const previous = image().src;
    await tick(350);
    await accepted();
    await push();
    await loaded();
    expect(image().src).not.toBe(previous);
    expect(requests).toHaveLength(2);
    await tap(180);
    expect(body()).toEqual({ u: 0.25, v: 0.5 });
    await tick(320);
    await accepted();
    await tick(100);
    expect(container.textContent).toContain("320 ms");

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
    expect(requests).toHaveLength(3);
    await click("보내기");
    expect(body()).toEqual({ text: "한글" });
    await accepted();
    expect(input.value).toBe("");
    await click("Tab");
    expect(body()).toEqual({ key: "Tab" });
    await tick(2200);
    expect(requests).toHaveLength(5);
    await accepted();
    await type("남길 글");
    await tap(180);
    expect(body()).toEqual({ u: 0.25, v: 0.5 });
    await reply(Response.json({ error: "input_refused", message: null }, { status: 409 }));
    expect(container.textContent).toContain("맥에서 직접 해야 해요");
    expect(container.querySelector("img")).not.toBeNull();
    expect(input.value).toBe("남길 글");
    await tick(1000);
    await push();
    await loaded();
    expect(container.textContent).toContain("맥에서 직접 해야 해요");
    await tap(140);
    expect(body()).toEqual({ u: 0.25, v: 0.25 });
    await accepted();
    expect(container.textContent).not.toContain("맥에서 직접 해야 해요");
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await tick(3000);
    expect(requests).toHaveLength(7);
    hidden.mockReturnValue(false);
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await tick(1000);
    expect(requests[7].url).toBe(api + "screen");
    await frame();
    await type("남은 글");
    const done = button("다 했어요");
    await act(async () => { done.click(); done.click(); });
    expect(requests).toHaveLength(9);
    expect(requests[8].url).toBe(api + "done");
    expect.soft(requests[8].init).toMatchObject(postInit);
    await tick(3000);
    expect(requests).toHaveLength(9);
    await reply(Response.json({ ok: true, resume_status: "delivered" }));
    expect(container.textContent).toContain("전달했어요");
    await stopped();

    for (const [status, error, text] of [
      [409, "window_closed", "창이 닫혔어요"],
      [403, "direct_only", "맥에서 직접"],
      [403, "handoff_peer_forbidden", "Tailscale"],
      [410, "handoff_closed", "화면 공유가 끝났어요"],
    ] as const) {
      await mount();
      await frame();
      const src = image().src;
      if (error === "window_closed") await tap(180);
      else await click("Return");
      await reply(Response.json({ error, message: status === 410 ? "아이메시지로 답해 주세요" : null }, { status }));
      expect(container.textContent).toContain(text);
      if (status === 410) expect(container.textContent).not.toContain("새 링크");
      expect(revoke).toHaveBeenCalledWith(src);
      await stopped();
      if (error === "window_closed" || error === "direct_only" || error === "handoff_closed") {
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
        if (status === 410) expect(container.textContent).toContain("새 링크");
        await stopped();
      }
      expect(container.querySelector("button")).toBeNull();
    }
    await mount();
    await frame();
    await click("다 했어요");
    await reply(Response.json({ error: "handoff_closed", message: "아이메시지로 답해 주세요" }, { status: 410 }));
    expect(container.textContent).toContain("아이메시지로 답해 주세요");
    expect(container.querySelector("button")).toBeNull();
    await stopped();

    for (const [result, text] of [
      [Response.json({ ok: true, resume_status: "failed" }), "전달하지 못했어요"],
      [Response.json({ ok: true, resume_status: "unconfirmed" }), "확인할 수 없어요"],
      [new Response(null, { status: 503 }), "확인할 수 없어요"],
    ] as const) {
      await mount();
      await frame();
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
    await reply(jpeg());
    await stopped();
    expect(peak).toBe(1);
  });
});
