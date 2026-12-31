// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HandoffPage } from "./HandoffPage";

type Request = { url: string; init: RequestInit; respond: (response: Response) => void };
let container: HTMLDivElement;
let root: Root;
let requests: Request[];

class Stream {
  static sockets: Stream[] = [];
  onmessage?: (event: { data: Blob }) => void;
  onclose?: (event: { code: number }) => void;
  close = vi.fn();
  constructor(public url: string) { Stream.sockets.push(this); }
}
const stream = () => Stream.sockets.at(-1)!;
const ack = () => reply(new Response(null, { status: 204 }));
const image = () => container.querySelector("img")!;
const jpeg = () => new Response("jpeg", { headers: {
  "Content-Type": "image/jpeg", "x-px-w": "800", "x-px-h": "400",
} });
const tick = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const reply = async (response: Response) => act(async () => { requests.at(-1)!.respond(response); });
const loaded = async () => act(async () => { image().dispatchEvent(new Event("load")); });
const show = async () => {
  await reply(jpeg());
  await loaded();
};
const pointer = (type: string, x: number, id = 1, y = 100, height = 200) => act(async () => {
  image().parentElement!.getBoundingClientRect = () => new DOMRect(0, 0, 400, height);
  image().getBoundingClientRect = () => {
    const [left, top, zoom] = image().style.transform.match(/-?[\d.]+/g)?.map(Number) ?? [0, 0, 1];
    return new DOMRect(200 + left * 4 - 200 * zoom, (0.5 + top / 100 - zoom / 2) * height, 400 * zoom, height * zoom);
  };
  image().setPointerCapture = vi.fn();
  image().dispatchEvent(new PointerEvent(type, { bubbles: true, pointerId: id, clientX: x, clientY: y }));
});
const tap = async (x: number) => {
  await pointer("pointerdown", x);
  await pointer("pointerup", x);
};
const inputs = () => requests.filter(({ url }) => url.endsWith("/input"))
  .map(({ init }) => JSON.parse(String(init.body)));
const at = (x: number) => ({ u: x / 400, v: 0.5 });

beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Stream.sockets = [];
  vi.stubGlobal("WebSocket", Stream);
  requests = [];
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => new Promise<Response>((respond) => {
    requests.push({ url, init, respond });
  }));
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root.render(<HandoffPage id="fixture" />); });
  await show();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("distinguishes a 9px tap from a 10px drag and serializes both", async () => {
  await pointer("pointerdown", 100);
  await pointer("pointerup", 109);
  await pointer("pointerdown", 200);
  await tick(175);
  await pointer("pointerup", 210);
  expect(inputs()).toEqual([at(100)]);
  await ack();
  expect(inputs()).toEqual([at(100), {
    start_x: 0.5, start_y: 0.5, end_x: 0.525, end_y: 0.5, duration_ms: 175,
  }]);
});

it("ends a drag released outside the image at its edge", async () => {
  await pointer("pointerdown", 410);
  await pointer("pointerup", 200);
  await pointer("pointerdown", 200);
  await tick(150);
  await pointer("pointerup", 410);
  expect(inputs()).toEqual([{ start_x: 0.5, start_y: 0.5, end_x: 1, end_y: 0.5, duration_ms: 150 }]);
  expect(container.querySelector("i")!.style.left).toBe("100%");
});

it("marks the image edge when a drag ends in the letterbox", async () => {
  await pointer("pointerdown", 200, 1, 200, 400);
  await pointer("pointerup", 200, 1, 50, 400);
  expect(inputs()).toMatchObject([{ end_x: 0.5, end_y: 0 }]);
  expect(container.querySelector("i")!.style.top).toBe("25%");
});

it("ignores cancelled gestures and other pointers", async () => {
  await pointer("pointerdown", 100);
  await pointer("pointerdown", 200, 2);
  await pointer("pointerup", 300, 2);
  await pointer("pointercancel", 100);
  await pointer("pointerup", 200);
  expect(inputs()).toEqual([]);
});

it("sends nothing from a two-finger gesture until every finger is lifted", async () => {
  await pointer("pointerdown", 150);
  await pointer("pointermove", 180);
  await pointer("pointerdown", 250, 2);
  await pointer("pointermove", 100);
  await pointer("pointermove", 300, 2);
  await pointer("pointerup", 300, 2);
  await pointer("pointermove", 60);
  await pointer("pointerup", 60);
  expect(inputs()).toEqual([]);
  await tap(200);
  expect(inputs()).toHaveLength(1);
});

it("maps taps and drags on a 3x zoomed image within 2 window pixels", async () => {
  await pointer("pointerdown", 90);
  await pointer("pointerdown", 110, 2);
  await pointer("pointermove", 70);
  await pointer("pointermove", 130, 2);
  await pointer("pointerup", 70);
  await pointer("pointerup", 130, 2);
  expect(image().getBoundingClientRect().width).toBeCloseTo(1200);
  image().parentElement!.getBoundingClientRect = () => new DOMRect();
  await loaded();
  await tap(160);
  await ack();
  await pointer("pointerdown", 160);
  await pointer("pointerup", 40);
  const [tapped, dragged] = inputs();
  for (const [sent, expected] of [[tapped.u, 240], [dragged.start_x, 240], [dragged.end_x, 160]]) {
    expect(Math.abs(sent * 800 - expected)).toBeLessThan(2);
  }
});

it("updates from binary JPEG, keeps only the newest pending frame and allows taps during decode", async () => {
  expect(String(stream().url)).toMatch(/^wss?:.*\/api\/handoff\/fixture\/stream$/);
  const push = (n: number) => act(async () => { stream().onmessage!({ data: new Blob([String(n)]) }); });
  const create = vi.spyOn(URL, "createObjectURL");
  const previous = image().src;
  await push(1);
  expect(image().src).not.toEqual(previous);
  await push(2);
  await push(3);
  await tap(100);
  expect(inputs()).toEqual([at(100)]);
  expect(create).toHaveBeenCalledTimes(1);
  await loaded();
  expect(create).toHaveBeenCalledTimes(2);
  expect(await (create.mock.calls[1][0] as Blob).text()).toBe("3");
});

it("reconnects with backoff but stops on session expiry", async () => {
  const close = (code: number) => act(async () => { stream().onclose!({ code }); });
  await close(1006);
  await tick(249);
  expect(requests).toHaveLength(1);
  await tick(1);
  await show();
  await close(1006);
  await tick(499);
  expect(requests).toHaveLength(2);
  await tick(1);
  await show();
  await close(4001);
  expect(container.textContent).toContain("화면 공유가 끝났어요");
  expect(container.textContent).not.toContain("새 링크");
  await tick(5000);
  expect(requests).toHaveLength(3);
  expect(image()).toBeNull();
});

it("stops viewing without reconnecting when another tab takes over", async () => {
  await act(async () => { stream().onclose!({ code: 4003 }); });
  await tick(8000);
  expect(requests.map(({ url }) => url)).toEqual(["/api/handoff/fixture/screen"]);
  expect(image()).toBeNull();
  expect(container.textContent).toContain("다른 창");
});

it("allows completion after the stream reports a closed window", async () => {
  await act(async () => { stream().onclose!({ code: 4002 }); });
  await tick(5000);
  expect(requests).toHaveLength(1);
  expect(image()).toBeNull();
  expect(container.textContent).toContain("창이 닫혔어요");
  await act(async () => { container.querySelector("button")!.click(); });
  expect(requests.at(-1)!.url).toBe("/api/handoff/fixture/done");
  await reply(Response.json({ resume_status: "delivered" }));
  expect(container.textContent).toContain("완료를 전달했어요");
});

it("sends the next queued tap when the first tap is refused", async () => {
  await tap(100);
  await tap(300);
  await reply(Response.json({ error: "input_refused" }, { status: 409 }));
  expect(inputs()).toEqual([at(100), at(300)]);
});

it("sends five taps made within a second one at a time and in order", async () => {
  const taps = [50, 100, 150, 200, 250];
  for (const x of taps) {
    await tap(x);
    await tick(200);
  }
  expect(inputs()).toEqual([at(50)]);
  for (let sent = 1; sent < taps.length; sent += 1) {
    await ack();
    expect(inputs()).toEqual(taps.slice(0, sent + 1).map(at));
  }
  await ack();
  expect(container.textContent).toContain("창 안을 탭하거나 드래그해 주세요");
  await tick(1000);
  expect(inputs()).toHaveLength(taps.length);
  expect(requests).toHaveLength(6);
});

it("asks for a text field first and keeps the screen and the text when none is focused", async () => {
  const field = container.querySelector("input")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, "한글");
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => {
    Array.from(container.querySelectorAll("button")).find((b) => b.textContent === "보내기")!.click();
  });
  expect(inputs()).toEqual([{ text: "한글" }]);
  await reply(Response.json({ error: "no_focused_text_input", message: null }, { status: 409 }));
  expect(container.textContent).toContain("글자를 넣을 칸을 먼저 탭해 주세요");
  expect(field.value).toBe("한글");
  await tap(100);
  expect(inputs()).toHaveLength(2);
});

it("keeps completion available after an interrupted send without resuming screen input", async () => {
  const press = () => act(async () => {
    const button = container.querySelector<HTMLButtonElement>(".handoff-done");
    expect(button?.disabled).toBe(false);
    button!.click();
  });
  await act(async () => { stream().onclose!({ code: 1006 }); });
  await tick(250);
  await reply(new Response(null, { status: 410 }));
  expect(image()).toBeNull();
  await press();
  await reply(new Response(null, { status: 503 }));
  expect(container.textContent).not.toContain("완료를 전달했어요");
  expect(image()).toBeNull();
  await press();
  expect(requests.at(-1)!.url).toBe("/api/handoff/fixture/done");
  await reply(Response.json({ resume_status: "delivered" }));
  expect(container.textContent).toContain("완료를 전달했어요");
});

it("shows why the screen did not open and asks again only when pressed", async () => {
  await act(async () => { root.render(<HandoffPage id="remote" />); });
  expect(container.textContent).toContain("10");
  await reply(Response.json({
    error: "screen_failed", message: "작업 공간이 닫혔어요.", message_en: "The task space is closed.", agent_notified: true,
  }, { status: 503 }));
  expect(container.textContent).toMatch(/작업 공간이 닫혔어요|task space is closed/);
  expect(container.textContent).toMatch(/에이전트|agent/);
  const asked = requests.length;
  await tick(60000);
  expect(requests).toHaveLength(asked);
  await act(async () => { container.querySelector("button")!.click(); });
  expect(requests).toHaveLength(asked + 1);
  expect(requests.at(-1)).toMatchObject({ url: "/api/handoff/remote/screen", init: { method: "POST" } });
});

it("does not press again by itself when the first open times out", async () => {
  await act(async () => { root.render(<HandoffPage id="remote" />); });
  const asked = requests.length;
  await reply(Response.json({ code: "session_forward_failed", may_have_delivered: true }, { status: 502 }));
  await tick(60000);
  expect(requests).toHaveLength(asked);
  expect(container.querySelector("button")!.textContent).toMatch(/화면 열기|Open screen/);
});

it("moves only to the verified TailRemote screen and warns when other windows show", async () => {
  const replace = vi.spyOn(location, "replace").mockImplementation(() => {});
  await act(async () => { root.render(<HandoffPage id="remote" />); });
  await reply(Response.json({ url: "https://elsewhere.example/display/D1" }));
  await tick(0);
  expect(replace).not.toHaveBeenCalled();
  await act(async () => { container.querySelector("button")!.click(); });
  const url = "https://node-a.tail1234.ts.net:7443/display/screen_A%3A2";
  await reply(Response.json({ url, shared: true }));
  expect(container.textContent).toMatch(/다른 창|Other windows/);
  await tick(1500);
  expect(replace).toHaveBeenCalledExactlyOnceWith(url);
});
