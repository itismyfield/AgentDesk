// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DashboardUser } from "../../api/projects";
import MembersPage from "./MembersPage";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let users: DashboardUser[];
let writes: unknown[];
let root: Root;
let container: HTMLDivElement;

function respond(method: string, body: Record<string, any>): [number, unknown] {
  if (method === "GET") return [200, { users }];
  writes.push(body);
  if (method === "POST") {
    users = [...users, { id: "u_1", role: "member", revision: 1, name: body.name, color: body.color, discord_user_id: body.discord_user_id }];
    return [201, { user: users[1] }];
  }
  const { expected_revision, ...change } = body;
  if (expected_revision !== users[1].revision) return [409, { error: "conflict", context: { reason: "user_revision_conflict" } }];
  users = [users[0], { ...users[1], ...change, revision: expected_revision + 1 }];
  return [200, { user: users[1] }];
}

const until = (check: () => void) => vi.waitFor(async () => {
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)); });
  check();
}, { timeout: 4_000, interval: 10 });
const open = async () => {
  root = createRoot(container);
  await act(async () => root.render(<QueryClientProvider client={new QueryClient()}><MemoryRouter><MembersPage isKo /></MemoryRouter></QueryClientProvider>));
  await until(() => expect(container.querySelector('[data-user-id="u_owner"]')).not.toBeNull());
};
const press = (name: string) => act(async () => [...document.querySelectorAll("button")].find((item) => (item.getAttribute("aria-label") ?? item.textContent) === name)!.click());
const fill = (index: number, value: string) => act(async () => {
  const input = document.querySelectorAll<HTMLInputElement>('[data-testid="member-form"] input')[index];
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const formClosed = () => until(() => expect(document.querySelector('[data-testid="member-form"]')).toBeNull());

beforeEach(() => {
  users = [{ id: "u_owner", name: "소유자", role: "owner", color: "#6E56CF", discord_user_id: null, revision: 1 }];
  writes = [];
  vi.stubGlobal("fetch", async (_path: string, init: RequestInit = {}) => {
    const [status, body] = respond(init.method ?? "GET", init.body ? JSON.parse(String(init.body)) : {});
    return new Response(JSON.stringify(body), { status });
  });
  container = document.body.appendChild(document.createElement("div"));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

it("adds a member, then changes only the color over someone else's rename, and shows both after a reload", async () => {
  await open();
  await press("멤버 추가");
  await fill(0, "지민");
  await fill(1, "#112233");
  await fill(2, "123456789012345678");
  await press("저장");
  await formClosed();
  expect(writes).toEqual([{ name: "지민", color: "#112233", discord_user_id: "123456789012345678" }]);

  await press("지민 수정");
  users = [users[0], { ...users[1], name: "박지민", revision: 2 }];
  await fill(1, "#445566");
  await press("저장");
  await until(() => expect(document.querySelector('[role="alert"]')?.textContent).toContain("다른 곳에서"));
  await press("저장");
  await formClosed();
  expect(writes.slice(1)).toEqual([{ color: "#445566", expected_revision: 1 }, { color: "#445566", expected_revision: 2 }]);

  await act(async () => root.unmount());
  await open();
  expect(container.querySelector('[data-user-id="u_1"]')?.textContent).toContain("박지민");
});
