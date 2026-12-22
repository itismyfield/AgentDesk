// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HandoffPage } from "./HandoffPage";

type Request = { url: string; init: RequestInit; respond: (response: Response) => void };
let container: HTMLDivElement;
let root: Root;
let requests: Request[];

const image = () => container.querySelector("img")!;
const png = (seq: number, status = 200) => new Response("png", { status, headers: {
  "Content-Type": "image/png", "x-frame-seq": String(seq), "x-px-w": "800", "x-px-h": "400",
} });
const tick = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const reply = async (response: Response) => act(async () => { requests.at(-1)!.respond(response); });
const loaded = async () => act(async () => { image().dispatchEvent(new Event("load")); });
const show = async (seq: number, status = 200) => {
  await reply(png(seq, status));
  await loaded();
};
const tap = async (x: number) => act(async () => {
  image().getBoundingClientRect = () => new DOMRect(0, 0, 400, 200);
  image().dispatchEvent(new MouseEvent("click", { bubbles: true, clientX: x, clientY: 100 }));
});
const inputs = () => requests.filter(({ url }) => url.endsWith("/input"))
  .map(({ init }) => JSON.parse(String(init.body)));
const at = (x: number, frame_seq: number) => ({ u: x / 400, v: 0.5, frame_seq });

beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  requests = [];
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => new Promise<Response>((respond) => {
    requests.push({ url, init, respond });
  }));
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root.render(<HandoffPage id="fixture" />); });
  await show(4);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("keeps the screen tappable during a background refresh and sends the tap for the screen the user saw", async () => {
  await tick(1000);
  expect(requests).toHaveLength(2);
  expect(image().getAttribute("aria-disabled")).toBe("false");
  expect(container.textContent).not.toContain("갱신 중");
  await tap(100);
  await reply(png(5));
  await tap(200);
  expect(inputs()).toEqual([]);
  await loaded();
  expect(inputs()).toEqual([at(100, 4)]);
  await show(5, 409);
  expect(container.textContent).toContain("화면이 바뀌었어요");
  expect(inputs()).toHaveLength(1);
  await tap(300);
  expect(inputs()).toEqual([at(100, 4), at(300, 5)]);
});

it("keeps a tap on the newly displayed frame after an older tap conflicts", async () => {
  await tick(1000);
  await tap(100);
  await show(5);
  await tap(300);
  await show(5, 409);
  expect(inputs()).toEqual([at(100, 4), at(300, 5)]);
});

it("sends five taps made within a second one at a time and in order", async () => {
  const taps = [50, 100, 150, 200, 250];
  for (const x of taps) {
    await tap(x);
    await tick(200);
  }
  expect(inputs()).toEqual([at(50, 4)]);
  for (let sent = 1; sent < taps.length; sent += 1) {
    await show(4);
    expect(inputs()).toEqual(taps.slice(0, sent + 1).map((x) => at(x, 4)));
  }
  await show(4);
  expect(container.textContent).toContain("창 안을 탭해 주세요");
  await tick(1000);
  expect(inputs()).toHaveLength(taps.length);
  expect(requests.at(-1)!.url).toContain("/frame");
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
