/** A draft belongs to one editor and campaign in this browser tab. */
export function createEditorDraftStore<T extends object>(
  kind: "relations" | "pipeline",
  decode: (value: unknown, id: string) => T | null,
  encode: (value: T) => string = JSON.stringify,
) {
  const key = (id: string) => `agentdesk.campaign-editor-draft.v1:${kind}:${id}`;
  // Stable snapshots for subscribers, and a fallback when storage is unavailable or full.
  const drafts = new Map<string, T>();
  const listeners = new Set<() => void>();
  const warn = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = ""; };
  const guard = () => {
    if (drafts.size) window.addEventListener("beforeunload", warn);
    else window.removeEventListener("beforeunload", warn);
  };

  const get = (id: string): T | null => {
    const cached = drafts.get(id);
    if (cached) return cached;
    try {
      const raw = window.sessionStorage.getItem(key(id));
      const draft = raw === null ? null : decode(JSON.parse(raw), id);
      if (draft) { drafts.set(id, draft); guard(); }
      return draft;
    } catch {
      return null;
    }
  };

  return {
    get,
    set(id: string, draft: T | null, expected?: T) {
      // A response can arrive after another mount edited or discarded the same draft.
      if (expected && get(id) !== expected) return;
      if (draft) drafts.set(id, draft);
      else drafts.delete(id);
      try {
        if (draft) window.sessionStorage.setItem(key(id), encode(draft));
        else window.sessionStorage.removeItem(key(id));
      } catch {
        // If the new draft exceeds quota, avoid restoring an older copy after reload.
        try { window.sessionStorage.removeItem(key(id)); } catch { /* Storage is unavailable. */ }
      }
      guard();
      for (const listener of listeners) listener();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
  };
}
