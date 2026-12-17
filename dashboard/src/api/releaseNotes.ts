import { z } from "zod";
import type { ReleaseNoteSummary as WireSummary } from "./generated/dashboardResponses";
import { request } from "./httpClient";

const day = z.string().regex(/^\d{4}-\d{2}-\d{2}$/);
const summaryShape = {
  // The PG table may hand back a numeric key; the dashboard only uses it as an opaque string.
  id: z.union([z.string(), z.number()]).transform(String),
  period_start: day,
  period_end: day,
  title: z.string(),
  created_at: z.string(),
  updated_at: z.string(),
};

const releaseNoteSummarySchema = z.object(summaryShape);
const releaseNoteListSchema = z.object({ notes: z.array(releaseNoteSummarySchema) });
const releaseNoteSchema = z.object({
  ...summaryShape,
  // A2UI v1.0 messages and the numbers they bind to; the renderer validates their contents.
  messages: z.array(z.unknown()),
  data_model: z.record(z.string(), z.unknown()).nullish(),
});

export type ReleaseNoteSummary = Omit<WireSummary, "id"> & { id: string };
export type ReleaseNote = z.infer<typeof releaseNoteSchema>;

// The page draws its own loading and error states, so the global toast stays quiet.
const QUIET = { cache: "no-store", suppressErrorToast: true } as const;

export const getReleaseNotes = (signal?: AbortSignal): Promise<ReleaseNoteSummary[]> =>
  request("/api/release-notes", { ...QUIET, signal }, releaseNoteListSchema).then((body) => body.notes);

export const getReleaseNote = (id: string, signal?: AbortSignal) =>
  request(`/api/release-notes/${encodeURIComponent(id)}`, { ...QUIET, signal }, releaseNoteSchema);
