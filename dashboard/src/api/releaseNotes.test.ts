import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { beginAuthentication } from "./authState";
import { ApiRequestError, onApiError } from "./httpClient";
import { getReleaseNote, getReleaseNotes } from "./releaseNotes";

const fetchMock = vi.fn<typeof fetch>();
const response = (payload: unknown, status = 200) =>
  new Response(JSON.stringify(payload), { status, headers: { "Content-Type": "application/json" } });
const summary = { period_start: "2026-11-27", period_end: "2026-12-03", title: "첫 호", created_at: "2026-12-03T00:00:00Z", updated_at: "2026-12-03T00:00:00Z" };

beforeEach(() => {
  beginAuthentication(null);
  fetchMock.mockReset();
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
  onApiError(null);
  vi.unstubAllGlobals();
});

it("lists every page of notes and treats a numeric key as an opaque string", async () => {
  fetchMock.mockResolvedValueOnce(response({ notes: [{ id: 7, ...summary }], next_cursor: "a&b" }));
  fetchMock.mockResolvedValueOnce(response({ notes: [{ id: 3, ...summary }], next_cursor: null }));
  await expect(getReleaseNotes()).resolves.toEqual([{ id: "7", ...summary }, { id: "3", ...summary }]);
  expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
    "/api/release-notes?limit=200",
    "/api/release-notes?limit=200&cursor=a%26b",
  ]);
});

it("reads one note with its messages and data model", async () => {
  const body = { id: "7", ...summary, messages: [{ version: "1.0" }], data_model: { stats: [] } };
  fetchMock.mockResolvedValueOnce(response(body));
  await expect(getReleaseNote("7")).resolves.toEqual(body);
  expect(fetchMock.mock.calls[0][0]).toBe("/api/release-notes/7");
});

it("rejects a missing note without the global toast", async () => {
  const toast = vi.fn();
  onApiError(toast);
  fetchMock.mockResolvedValueOnce(response({ error: "not found", code: "not_found" }, 404));
  await expect(getReleaseNote("9")).rejects.toBeInstanceOf(ApiRequestError);
  expect(toast).not.toHaveBeenCalled();
});
