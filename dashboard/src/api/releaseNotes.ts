import type * as Wire from "./generated/dashboardResponses";
import { request } from "./httpClient";

export type ReleaseNoteSummary = Omit<Wire.ReleaseNoteSummary, "id"> & { id: string };
export type ReleaseNote = ReleaseNoteSummary & { messages: unknown[]; data_model: Record<string, unknown> | null };

const QUIET = { cache: "no-store", suppressErrorToast: true } as const;

export async function getReleaseNotes(signal?: AbortSignal): Promise<ReleaseNoteSummary[]> {
  const notes: Wire.ReleaseNoteSummary[] = [];
  let cursor: string | null = null;
  do {
    const query = new URLSearchParams({ limit: "200", ...(cursor && { cursor }) });
    const page: Wire.ReleaseNoteList = await request(`/api/release-notes?${query}`, { ...QUIET, signal }, "ReleaseNoteList");
    notes.push(...page.notes);
    cursor = page.next_cursor;
  } while (cursor);
  return notes.map(note => ({ ...note, id: String(note.id) }));
}

export async function getReleaseNote(id: string, signal?: AbortSignal): Promise<ReleaseNote> {
  return request(`/api/release-notes/${encodeURIComponent(id)}`, { ...QUIET, signal }, {
    parse(note: Wire.ReleaseNote) {
      const { messages, data_model } = note;
      if (!Array.isArray(messages) || typeof data_model !== "object" || Array.isArray(data_model)) {
        throw new Error("Invalid release note content");
      }
      return { ...note, id: String(note.id), messages, data_model };
    },
  });
}
