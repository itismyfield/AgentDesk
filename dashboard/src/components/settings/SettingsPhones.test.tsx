// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider, focusManager } from "@tanstack/react-query";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, expect, it, vi } from "vitest";
import SettingsView from "../SettingsView";
import { SettingsPhones } from "./SettingsPhones";

const phone = { device_id: "11111111-1111-4111-8111-0000abcd1234", name: "Lost phone", connected_at: "2026-12-31T00:00:00Z" };
const locked = () => Response.json({ context: { reason: "user_session_required" } }, { status: 403 });
const list = (...devices: typeof phone[]) => Response.json({ devices });
const client = new QueryClient();
const container = document.createElement("div");
let root: ReturnType<typeof createRoot>;
const button = () => container.querySelector<HTMLButtonElement>("li button");

afterEach(async () => {
  await act(async () => root.unmount());
  client.clear();
  container.remove();
  focusManager.setFocused(undefined);
  vi.unstubAllGlobals();
});

async function show(respond: (method: string) => Response, settings = false) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", async (url: RequestInfo | URL, init?: RequestInit) =>
    String(url).includes("/api/mobile/v2/devices") ? respond(init?.method ?? "GET") : Response.json({ entries: [], agents: [] }));
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(
    <QueryClientProvider client={client}>
      {settings ? (
        <MemoryRouter initialEntries={["/settings?category=connections"]}>
          <SettingsView isKo={false} language="en" theme="dark" onSaveSettings={vi.fn()} onNotify={vi.fn()} />
        </MemoryRouter>
      ) : <SettingsPhones isKo={false} tr={(_ko, en) => en} />}
    </QueryClientProvider>,
  ));
  await vi.waitFor(() => act(async () => expect(button()).not.toBeNull()));
}

async function disconnect() {
  await act(async () => button()!.click());
  await act(async () => button()!.click());
}

it("removes a disconnected phone even when the list cannot be read again", async () => {
  let disconnected = false;
  await show((method) => {
    if (method === "DELETE") {
      disconnected = true;
      return Response.json({ revoked: true, device_id: phone.device_id });
    }
    return disconnected ? Response.json({ error: "unavailable" }, { status: 503 }) : list(phone);
  });
  await disconnect();
  await vi.waitFor(() => act(async () => expect(container.textContent).toContain("Could not load the phones.")));
  expect(container.textContent).not.toContain("No phones are connected");
  expect(container.textContent).not.toContain(phone.name);
  expect(button()).toBeNull();
});

it("checks connected phones again from settings", async () => {
  let current = phone;
  await show(() => list(current), true);
  current = { ...phone, name: "New phone" };
  const refresh = [...container.querySelectorAll("button")].find((item) => item.textContent.includes("Check status again"));
  await act(async () => refresh!.click());
  await vi.waitFor(() => act(async () => expect(container.textContent).toContain(current.name)));
});

it.each(["GET", "DELETE"])("hides private phones after %s requires reconnection", async (method) => {
  let expired = false;
  await show(() => expired ? locked() : list(phone));
  expired = true;
  if (method === "DELETE") await disconnect();
  else await act(async () => { focusManager.setFocused(false); focusManager.setFocused(true); });
  await vi.waitFor(() => act(async () => expect(container.textContent).toContain("Connect this screen")));
  expect(container.textContent).not.toContain(phone.name);
  expect(button()).toBeNull();
});

it("distinguishes same-day phones with the same name by time and ID", async () => {
  const other = { ...phone, device_id: "22222222-2222-4222-8222-0000efab5678", connected_at: "2026-12-31T00:01:00Z" };
  await show(() => list(phone, other));
  const rows = container.querySelectorAll("li");
  [phone, other].forEach((device, index) => {
    const time = new Date(device.connected_at).toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });
    expect(rows[index].textContent).toContain(time);
    expect(rows[index].textContent).toContain(device.device_id.slice(-8));
  });
});
