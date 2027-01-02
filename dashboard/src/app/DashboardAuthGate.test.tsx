// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getDashboardSession } from "../api/dashboardAuth";
import { DashboardAuthGate } from "./DashboardAuthGate";

vi.mock("../api/dashboardAuth", () => ({ getDashboardSession: vi.fn() }));

let root: Root;
let container: HTMLDivElement;
const session = vi.mocked(getDashboardSession);

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.useFakeTimers();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

it("waits for a server that is down without asking for a token, and asks only when the server wants one", async () => {
  session.mockRejectedValue(new Error("offline"));
  await act(async () => root.render(<DashboardAuthGate>screen</DashboardAuthGate>));
  expect(container.textContent).toContain("서버에 연결할 수 없어요.");
  expect(container.querySelector("input")).toBeNull();

  session.mockResolvedValue({ ok: true, authenticated: false, auth_enabled: true, csrf_token: "" });
  await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
  const tokenInput = container.querySelector<HTMLInputElement>("input#dashboard-token[type=password]");
  expect(tokenInput).not.toBeNull();
  expect(tokenInput!.getAttribute("autocomplete")).toBe("current-password");
  expect(tokenInput!.getAttribute("autocapitalize")).toBe("none");
  expect(tokenInput!.getAttribute("autocorrect")).toBe("off");
  expect(tokenInput!.getAttribute("spellcheck")).toBe("false");
  expect(tokenInput!.hasAttribute("data-1p-ignore")).toBe(false);
  await act(async () => container.querySelector<HTMLElement>('button[aria-label="입력한 값 보기"]')!.click());
  expect(tokenInput!.type).toBe("text");
  await act(async () => container.querySelector<HTMLElement>('button[aria-label="입력한 값 숨기기"]')!.click());
  expect(tokenInput!.type).toBe("password");

  session.mockResolvedValue({ ok: true, authenticated: true, auth_enabled: true, csrf_token: "" });
  await act(async () => container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(container.textContent).toBe("screen");
});
