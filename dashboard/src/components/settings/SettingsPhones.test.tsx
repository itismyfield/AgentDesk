// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { SettingsPhones } from "./SettingsPhones";

afterEach(() => vi.unstubAllGlobals());

it("removes a disconnected phone even when the list cannot be read again", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  let disconnected = false;
  let failedReads = 0;
  vi.stubGlobal("fetch", vi.fn(async (_url: RequestInfo | URL, init?: RequestInit) => {
    if (init?.method === "DELETE") {
      disconnected = true;
      return Response.json({ revoked: true, device_id: "phone-1" });
    }
    if (disconnected) {
      failedReads += 1;
      return Response.json({ error: "unavailable" }, { status: 503 });
    }
    return Response.json({ devices: [{ device_id: "phone-1", name: "Lost phone", connected_at: "2026-12-31T00:00:00Z" }] });
  }));
  const client = new QueryClient();
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  const button = () => container.querySelector<HTMLButtonElement>("li button");
  await act(async () => root.render(
    <QueryClientProvider client={client}><SettingsPhones isKo={false} tr={(_ko, en) => en} /></QueryClientProvider>,
  ));
  await vi.waitFor(() => act(async () => expect(button()).not.toBeNull()));
  await act(async () => button()!.click());
  await act(async () => button()!.click());
  await vi.waitFor(() => act(async () => {
    expect(failedReads).toBeGreaterThan(0);
    expect(container.textContent).toContain("Could not load the phones.");
  }));
  expect(container.textContent).not.toContain("Lost phone");
  expect(button()).toBeNull();
  await act(async () => root.unmount());
  client.clear();
  container.remove();
});
