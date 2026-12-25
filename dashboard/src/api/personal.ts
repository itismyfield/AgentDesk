import type * as Wire from "./generated/dashboardResponses";
import { request } from "./httpClient";

export type { CalendarEntry, CalendarSourceName, MyTask, MyTaskList, MyTaskPage, PersonalSource } from "./generated/dashboardResponses";

export type CalendarEntryChange = Partial<Pick<Wire.CalendarEntry, "title" | "description" | "all_day" | "starts_at" | "ends_at" | "start_date" | "end_date">>;
export type MyTaskChange = Partial<Pick<Wire.MyTask, "title" | "notes" | "due_at" | "completed" | "list_id">>;

const QUIET = { suppressErrorToast: true } as const;
const PAGE = "200";
const send = (method: "POST" | "PATCH", body: unknown) => ({ ...QUIET, method, body: JSON.stringify(body) });
const entryPath = (id: string) => `/api/calendar/entries/${encodeURIComponent(id)}`;
const taskPath = (id: string) => `/api/my-tasks/${encodeURIComponent(id)}`;

export async function listCalendarEntries(source: Wire.CalendarSourceName, from: string, to: string, signal?: AbortSignal) {
  const entries: Wire.CalendarEntry[] = [];
  for (let cursor: string | null = null; ;) {
    const query = new URLSearchParams({ from, to, source, limit: PAGE, ...(cursor && { cursor }) });
    const page: Wire.CalendarEntryPage = await request(`/api/calendar/entries?${query}`, { ...QUIET, signal }, "CalendarEntryPage");
    entries.push(...page.entries);
    cursor = page.next_cursor;
    if (!cursor) return { entries, state: page.sources[source] };
  }
}

export const createCalendarEntry = (change: CalendarEntryChange, idempotency_key: string) =>
  request("/api/calendar/entries", send("POST", { ...change, idempotency_key }), "CalendarEntryResponse");

export const updateCalendarEntry = (id: string, expected_revision: number, change: CalendarEntryChange) =>
  request(entryPath(id), send("PATCH", { ...change, expected_revision }), "CalendarEntryResponse");

export const deleteCalendarEntry = (id: string, revision: number) =>
  request(`${entryPath(id)}?expected_revision=${revision}`, { ...QUIET, method: "DELETE" }, "CalendarEntryDeleted");

export function listMyTasks(completed: boolean, cursor: string | null, signal?: AbortSignal) {
  const query = new URLSearchParams({ completed: String(completed), limit: PAGE, ...(cursor && { cursor }) });
  return request(`/api/my-tasks?${query}`, { ...QUIET, signal }, "MyTaskPage");
}

export async function listOpenTasks(signal?: AbortSignal): Promise<Wire.MyTaskPage> {
  let page = await listMyTasks(false, null, signal);
  const tasks = [...page.tasks];
  while (page.next_cursor) {
    page = await listMyTasks(false, page.next_cursor, signal);
    tasks.push(...page.tasks);
  }
  return { ...page, tasks };
}

export const createMyTask = (change: MyTaskChange, idempotency_key: string) =>
  request("/api/my-tasks", send("POST", { ...change, idempotency_key }), "MyTaskResponse");

export const updateMyTask = (id: string, expected_revision: number, change: MyTaskChange) =>
  request(taskPath(id), send("PATCH", { ...change, expected_revision }), "MyTaskResponse");

export const deleteMyTask = (id: string, revision: number) =>
  request(`${taskPath(id)}?expected_revision=${revision}`, { ...QUIET, method: "DELETE" }, "MyTaskResponse");
