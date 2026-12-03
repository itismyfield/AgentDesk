import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type RefObject } from "react";
import { z } from "zod";
import {
  getServerCampaignPipeline, pipelineRefusal, pipelineSchema, saveServerCampaignPipeline, validateServerCampaignPipeline,
  type CampaignPipeline as Detail, type PipelineDefinition, type PipelineDiagnostic,
} from "../../api/serverCampaignPipeline";
import type { Tr } from "./campaignPresentation";
import { createEditorDraftStore } from "./editorDraftStorage";
import { diagnosticPlace, draftChanges } from "./pipelineEdit";
import { newIdempotencyKey, rejectionText } from "./serverCampaignModel";
import { useEditorHistory } from "./useEditorHistory";

type Edit = { base: PipelineDefinition; revision: number; draft: PipelineDefinition; past: PipelineDefinition[] };
const UNDO_CAP = 40;
type Sent = { body: string; key: string };
export type Checks = { errors: PipelineDiagnostic[]; warnings: PipelineDiagnostic[]; pending: boolean; failed: string | null };
export type Notice = { kind: "saved"; revision: number } | { kind: "lost" } | { kind: "error"; text: string } | { kind: "conflict"; latest: Detail };

type Kept = { edit: Edit; sent: Sent | null };
const keptSchema = z.object({
  edit: z.object({ base: pipelineSchema, revision: z.number().int(), draft: pipelineSchema }),
  sent: z.object({ body: z.string(), key: z.string() }).nullable(),
});
const drafts = createEditorDraftStore<Kept>("pipeline", (value) => {
  if (!keptSchema.safeParse(value).success) return null;
  // Keep the serialized draft's property order for exact request matching after reload.
  const { edit, sent } = value as z.infer<typeof keptSchema>;
  return { edit: { ...edit, past: [] }, sent };
}, ({ edit: { base, revision, draft }, sent }) => JSON.stringify({ edit: { base, revision, draft }, sent }));

const watchers = new Set<() => void>();
const tell = () => { for (const watcher of watchers) watcher(); };
/** Saves that landed after their page left, by campaign: the page showing it next reads it again and says so. */
const landed = new Map<string, number>();
const watch = (watcher: () => void) => { watchers.add(watcher); return () => { watchers.delete(watcher); }; };

/** A draft of a server campaign's pipeline over the revision it was read at: the server checks it shortly after each
 * change and again, quietly, whenever the run moves (`runtime`), and a save replaces the pipeline only if the definition has not moved since. */
export function usePipelineEditor({ id, runtime, detail, reload, leave, entry, tr }: {
  id: string | null; runtime: string; detail: Detail | null; reload: () => void; leave?: RefObject<((proceed: () => void) => void) | null>;
  /** Opens with its own history entry (the full-window editor). */
  entry: boolean; tr: Tr;
}) {
  const [edit, setEdit] = useState<Edit | null>(null);
  const waiting = useSyncExternalStore(drafts.subscribe, () => id ? drafts.get(id) : null);
  const arrived = useSyncExternalStore(watch, () => id ? landed.get(id) ?? null : null);
  const [checks, setChecks] = useState<Checks | null>(null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [leaving, setLeaving] = useState<(() => void) | null>(null);
  // A key belongs to the exact request it was made for; one that got no answer is resent under it.
  const sent = useRef<Sent | null>(null);
  const changes = useMemo(() => edit && draftChanges(edit.base, edit.draft), [edit]);
  const dirty = !!changes?.count;
  const canUndo = (edit?.past.length ?? 0) > 0;
  const draft = edit?.draft;

  // A recheck of a draft already checked (only the run moved) keeps the last result on screen and the save open meanwhile.
  const checked = useRef<PipelineDefinition | null>(null);
  useEffect(() => {
    if (!draft || !id) return;
    const abort = new AbortController(), quiet = checked.current === draft;
    if (!quiet) setChecks((current) => ({ errors: current?.errors ?? [], warnings: current?.warnings ?? [], pending: true, failed: null }));
    const timer = window.setTimeout(() => validateServerCampaignPipeline(id, draft, abort.signal).then(
      ({ errors, warnings }) => { checked.current = draft; setChecks({ errors, warnings, pending: false, failed: null }); },
      (cause: unknown) => { if (!abort.signal.aborted) setChecks((current) => quiet ? current && { ...current, pending: false } : { errors: [], warnings: [], ...current, pending: false, failed: cause instanceof Error ? cause.message : String(cause) }); }), quiet ? 0 : 400);
    return () => { window.clearTimeout(timer); abort.abort(); };
  }, [id, draft, runtime]);

  // While a save is out the draft holds still, whatever asks to change it: what it sends is what closes.
  const busy = useRef(false);

  // In-page navigation asks through `leave`, while the tab store guards reload.
  const ask = useCallback((proceed: () => void) => setLeaving(() => proceed), []);
  useEffect(() => {
    if (!leave || (!dirty && !saving)) return;
    leave.current = ask;
    return () => { leave.current = null; };
  }, [leave, dirty, saving, ask]);
  const kept = useRef<Kept | null>(null);
  const remember = useCallback((next: Edit): Kept => {
    if (kept.current?.edit === next && kept.current.sent === sent.current) return kept.current;
    const snapshot = { edit: next, sent: sent.current };
    kept.current = snapshot;
    if (id) drafts.set(id, snapshot);
    return snapshot;
  }, [id]);
  const dropOwned = useCallback(() => {
    if (id && kept.current) drafts.set(id, null, kept.current);
    kept.current = null;
  }, [id]);
  useLayoutEffect(() => {
    if (edit && dirty) remember(edit);
    else if (!busy.current) dropOwned();
  }, [edit, dirty, remember, dropOwned]);
  const forget = () => { if (id) drafts.set(id, null); };
  useEffect(() => { if (!id || arrived === null) return; landed.delete(id); setNotice({ kind: "saved", revision: arrived }); reload(); }, [id, arrived]); // eslint-disable-line react-hooks/exhaustive-deps

  const live = useRef(true);
  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);
  const releaseRef = useRef<() => void>(() => {});
  const restoreRef = useRef<() => void>(() => {});
  const stop = () => {
    dropOwned(); checked.current = null; setEdit(null); setChecks(null); sent.current = null;
    releaseRef.current();
  };
  const history = useEditorHistory({
    active: !!edit,
    enabled: entry,
    onBack: () => {
      if (!dirty && !busy.current) { stop(); return; }
      restoreRef.current();
      setLeaving(() => stop);
    },
  });
  releaseRef.current = history.releaseEntry;
  restoreRef.current = history.restoreEntry;

  const open = (next: Edit) => { setNotice(null); setEdit(next); };
  const begin = (from: Detail) => {
    forget(); kept.current = null; sent.current = null;
    open({ base: from.pipeline, revision: from.definition_revision, draft: from.pipeline, past: [] });
  };
  const save = async (over?: Detail) => {
    if (!edit || !id || busy.current) return;
    const next = over ? { ...edit, base: over.pipeline, revision: over.definition_revision, past: [] } : edit;
    if (over) setEdit(next);
    const body = JSON.stringify([next.revision, next.draft]);
    const key = sent.current?.body === body ? sent.current.key : newIdempotencyKey();
    sent.current = { body, key };
    const request = remember(next);
    setSaving(true); busy.current = true;
    setNotice(null);
    try {
      const result = await saveServerCampaignPipeline(id, next.revision, next.draft, key);
      if (live.current) {
        setLeaving(null);
        stop();
        setNotice({ kind: "saved", revision: result.definition_revision });
        reload();
      } else {
        drafts.set(id, null, request);
        landed.set(id, result.definition_revision); tell();
      }
    } catch (cause) {
      const refusal = pipelineRefusal(cause);
      if (!refusal || refusal.status >= 500) { if (live.current) setNotice({ kind: "lost" }); return; }
      sent.current = null;
      if (!live.current) { drafts.set(id, { edit: next, sent: null }, request); return; }
      remember(next);
      if (refusal.rejection === "stale_definition") {
        // The newer graph shows beside the draft; the draft itself is never overwritten.
        const latest = await getServerCampaignPipeline(id).catch(() => null);
        if (live.current) setNotice(latest ? { kind: "conflict", latest } : { kind: "error", text: tr("다른 곳에서 파이프라인이 바뀌었어요. 초안은 그대로 둬요.", "The pipeline changed elsewhere. Your draft is kept.") });
        return reload();
      }
      if (refusal.diagnostics.length) setChecks({ errors: refusal.diagnostics, warnings: [], pending: false, failed: null });
      const places = refusal.rejection === "state_in_use" ? `: ${refusal.diagnostics.map((value) => diagnosticPlace(value, [edit.draft, edit.base], tr)).join(", ")}` : "";
      setNotice({ kind: "error", text: (refusal.rejection ? rejectionText(refusal.rejection, tr) : refusal.status === 409 ? rejectionText("idempotency_conflict", tr)
        : refusal.status === 422 ? tr("서버 검사에서 오류가 나왔어요. 아래 목록을 확인해 주세요.", "The server's checks found errors. See the list below.") : refusal.message) + places });
    } finally {
      setSaving(false); busy.current = false;
    }
  };

  return {
    edit, changes, dirty, canUndo, checks, saving, notice, leaving, waiting: waiting?.edit ?? null,
    begin, save, forget,
    /** Picks up the kept draft over the revision it was made against; a save then reports any newer one as a conflict. */
    resume: () => { if (waiting) { kept.current = waiting; sent.current = waiting.sent; open(waiting.edit); } },
    update: (change: (draft: PipelineDefinition) => PipelineDefinition) => {
      if (busy.current) return;
      setEdit((current) => {
        if (!current) return current;
        const next = change(current.draft);
        return next === current.draft ? current : { ...current, draft: next, past: [...current.past, current.draft].slice(-UNDO_CAP) };
      });
    },
    undo: () => {
      if (busy.current) return;
      setEdit((current) =>
        current && current.past.length
          ? { ...current, draft: current.past[current.past.length - 1], past: current.past.slice(0, -1) }
          : current,
      );
    },
    revert: () => {
      if (busy.current) return;
      setEdit((current) =>
        current && current.draft !== current.base
          ? { ...current, draft: current.base, past: [...current.past, current.draft].slice(-UNDO_CAP) }
          : current,
      );
    },
    close: () => { if (busy.current) return; if (dirty) setLeaving(() => stop); else stop(); },
    decide: (discard: boolean) => { if (discard && busy.current) return; const proceed = leaving; setLeaving(null); if (discard) { stop(); proceed?.(); } },
  };
}
export type PipelineEditor = ReturnType<typeof usePipelineEditor>;
