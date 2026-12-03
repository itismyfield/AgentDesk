const prefix = "agentdesk.campaign-draft.v1:";

export const warnBeforeUnload = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = ""; };

/** The memory copy also backs editors when session storage is blocked or full. */
export function campaignSessionDrafts<Draft>(
  editor: "relations" | "pipeline",
  decode: (value: unknown, id: string) => Draft | null,
  encode: (draft: Draft) => unknown = (draft) => draft,
) {
  const kept = new Map<string, { draft: Draft; owner: object | null }>();
  const key = (id: string) => prefix + JSON.stringify([editor, id]);
  // Each store has its own listener so another editor's cleanup cannot remove it.
  const warn = (event: BeforeUnloadEvent) => warnBeforeUnload(event);
  const guard = () => kept.size ? window.addEventListener("beforeunload", warn) : window.removeEventListener("beforeunload", warn);
  const erase = (id: string) => {
    try { window.sessionStorage.removeItem(key(id)); } catch { /* Storage can be disabled. */ }
  };
  const owns = (id: string, owner: object) => kept.get(id)?.owner === owner;
  return {
    owns,
    read(id: string): Draft | null {
      const current = kept.get(id);
      if (current) return current.draft;
      try {
        const raw = window.sessionStorage.getItem(key(id));
        const draft = raw === null ? null : decode(JSON.parse(raw), id);
        if (draft) { kept.set(id, { draft, owner: null }); guard(); }
        else if (raw !== null) erase(id);
        return draft;
      } catch { return null; }
    },
    keep(id: string, draft: Draft, owner: object) {
      kept.set(id, { draft, owner });
      guard();
      try { window.sessionStorage.setItem(key(id), JSON.stringify(encode(draft))); }
      catch { erase(id); } // A stale copy must not replace the newer memory draft on reload.
    },
    drop(id: string, owner?: object): boolean {
      if (owner && !owns(id, owner)) return false;
      const removed = kept.delete(id);
      erase(id);
      guard();
      return removed;
    },
  };
}
