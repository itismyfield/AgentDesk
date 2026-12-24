import type * as Wire from "./generated/dashboardResponses";
import { request } from "./httpClient";
import { credentialScope, requireAuthentication } from "./authState";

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

export const releaseNoteAssetUrl = (name: string) => `/api/release-notes/assets/${encodeURIComponent(name)}`;

export async function getProtectedReleaseNoteAsset(name: string, signal: AbortSignal): Promise<Blob> {
  const extension = name.split(".").pop()?.toLowerCase();
  const mime = extension === "mp4" ? "video/mp4" : extension === "webm" ? "video/webm" :
    extension === "png" ? "image/png" : extension === "webp" ? "image/webp" :
      extension === "jpg" || extension === "jpeg" ? "image/jpeg" : null;
  const auth = credentialScope();
  if (!mime || !auth.token) throw new Error("Invalid protected release note asset");
  const scopedSignal = AbortSignal.any([signal, auth.signal]);
  const response = await fetch(releaseNoteAssetUrl(name), {
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    headers: { Authorization: `Bearer ${auth.token}` },
    signal: scopedSignal,
  });
  scopedSignal.throwIfAborted();
  if (response.status === 401) requireAuthentication("인증이 만료되었거나 토큰이 변경되었습니다. 다시 로그인해 주세요.");
  if (!response.ok || response.headers.get("Content-Type") !== mime) throw new Error("Invalid release note asset response");
  const blob = await response.blob();
  scopedSignal.throwIfAborted();
  if (blob.size > (mime.startsWith("video/") ? 16 : 2) * 1024 * 1024) throw new Error("Release note asset exceeds its size limit");
  return blob;
}
