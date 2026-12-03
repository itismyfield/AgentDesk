import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type RefObject } from "react";
import { z } from "zod";
import {
  getServerCampaignPipeline, pipelineRefusal, pipelineSaveBody, pipelineSchema, saveServerCampaignPipeline, validateServerCampaignPipeline,
  type CampaignPipeline as Detail, type PipelineDefinition, type PipelineDiagnostic,
} from "../../api/serverCampaignPipeline";
import type { Tr } from "./campaignPresentation";
import { campaignSessionDrafts, warnBeforeUnload } from "./campaignSessionDrafts";
import { diagnosticPlace, draftChanges } from "./pipelineEdit";
import { newIdempotencyKey, rejectionText } from "./serverCampaignModel";
import { useEditorHistory } from "./useEditorHistory";

type Edit = { base: PipelineDefinition; revision: number; draft: PipelineDefinition; past: PipelineDefinition[] };
const UNDO_CAP = 40;
type Sent = { body: string; key: string };
export type Checks = { errors: PipelineDiagnostic[]; warnings: PipelineDiagnostic[]; pending: boolean; failed: string | null };
export type Notice = { kind: "saved"; revision: number } | { kind: "lost" } | { kind: "error"; text: string } | { kind: "conflict"; latest: Detail };

type KeptDraft = { edit: Edit; sent: Sent | null };
const storedPipeline = pipelineSchema.extend({ events: pipelineSchema.shape.events.unwrap() });
const draftSchema = z.object({
  edit: z.object({ base: storedPipeline, revision: z.int().nonnegative(), draft: storedPipeline }),
  sent: z.object({ body: z.string(), key: z.string().min(1) }).nullable(),
});
const kept = campaignSessionDrafts<KeptDraft>("pipeline", (value) => {
  if (!draftSchema.safeParse(value).success) return null;
  // Parsing can reorder pipeline fields. Keep the original JSON order for exact request retries.
  const { edit, sent } = value as KeptDraft;
  return { edit: { ...edit, past: [] }, sent };
}, ({ edit: { base, revision, draft }, sent }) => ({ edit: { base, revision, draft }, sent }));

const watchers = new Set<() => void>();
const tell = () => { for (const watcher of watchers) watcher(); };
/** Saves that landed after their page left, by campaign: the page showing it next reads it again and says so. */
const landed = new Map<string, number>();
const watch = (watcher: () => void) => { watchers.add(watcher); return () => { watchers.delete(watcher); }; };

/** A draft over the revision it was read at. CampaignsPanel keys its detail by campaign, giving each id its own
 * editor lifetime. The server checks changes and runtime moves, and a save uses the draft's original revision. */
export function usePipelineEditor({ id, runtime, detail, reload, leave, entry, tr }: {
  id: string | null; runtime: string; detail: Detail | null; reload: () => void; leave?: RefObject<((proceed: () => void) => void) | null>;
  /** Opens with its own history entry (the full-window editor). */
  entry: boolean; tr: Tr;
}) {
  const [edit, setEdit] = useState<Edit | null>(null);
  const waiting = useSyncExternalStore(watch, () => id ? kept.read(id) : null);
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

  // Leaving with unsaved changes (or while saving): the page asks through `leave` (tabs, another campaign), a reload or close through beforeunload.
  const ask = useCallback((proceed: () => void) => setLeaving(() => proceed), []);
  useEffect(() => {
    if (!leave || (!dirty && !saving)) return;
    leave.current = ask;
    return () => { leave.current = null; };
  }, [leave, dirty, saving, ask]);
  // Leaving any other way keeps the draft to pick up later; a decision (save, discard, close) clears `keep` first.
  const keep = useRef<Edit | null>(null);
  keep.current = dirty || saving ? edit : null;
  const stash = useCallback(() => {
    if (!id) return;
    if (keep.current) { kept.keep(id, { edit: keep.current, sent: sent.current }, keep); tell(); }
    else if (kept.drop(id, keep)) tell();
  }, [id]);
  useEffect(() => () => stash(), [stash]);
  useEffect(() => {
    if (!dirty && !saving) return;
    const beforeUnload = (event: BeforeUnloadEvent) => {
      stash();
      if (keep.current) warnBeforeUnload(event);
    };
    window.addEventListener("beforeunload", beforeUnload);
    return () => window.removeEventListener("beforeunload", beforeUnload);
  }, [dirty, saving, stash]);
  useEffect(() => { if (id && !dirty && !saving && kept.drop(id, keep)) tell(); }, [id, dirty, saving]);
  const forget = () => { if (id && kept.drop(id)) tell(); };
  useEffect(() => { if (!id || arrived === null) return; landed.delete(id); setNotice({ kind: "saved", revision: arrived }); reload(); }, [id, arrived]); // eslint-disable-line react-hooks/exhaustive-deps

  const live = useRef(true);
  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);
  const releaseRef = useRef<() => void>(() => {});
  const restoreRef = useRef<() => void>(() => {});
  const stop = () => {
    keep.current = null; checked.current = null; setEdit(null); setChecks(null); sent.current = null;
    if (id && kept.drop(id, keep)) tell();
    releaseRef.current();
  };
  const history = useEditorHistory({
    active: !!edit,
    enabled: entry,
    closeEntryOnMount: id !== null,
    onBack: () => {
      if (!keep.current && !busy.current) { stop(); return; }
      restoreRef.current();
      setLeaving(() => stop);
    },
  });
  releaseRef.current = history.releaseEntry;
  restoreRef.current = history.restoreEntry;

  const open = (next: Edit, request: Sent | null = null) => { sent.current = request; forget(); setNotice(null); setEdit(next); };
  const begin = (from: Detail) => open({ base: from.pipeline, revision: from.definition_revision, draft: from.pipeline, past: [] });
  const save = async (over?: Detail) => {
    if (!edit || !id || busy.current) return;
    const revision = over?.definition_revision ?? edit.revision;
    const submitted = over ? { ...edit, base: over.pipeline, revision, past: [] } : edit;
    if (over) setEdit(submitted);
    keep.current = submitted;
    const previous = sent.current;
    const key = previous && previous.body === pipelineSaveBody(revision, edit.draft, previous.key) ? previous.key : newIdempotencyKey();
    const attempt = { body: pipelineSaveBody(revision, edit.draft, key), key };
    sent.current = attempt;
    setSaving(true); busy.current = true;
    setNotice(null);
    try {
      const result = await saveServerCampaignPipeline(id, revision, edit.draft, key);
      if (!live.current || sent.current !== attempt) {
        if (kept.owns(id, keep) && kept.read(id)?.sent === attempt && kept.drop(id, keep)) {
          landed.set(id, result.definition_revision); tell();
        }
        return;
      }
      setLeaving(null);
      stop();
      setNotice({ kind: "saved", revision: result.definition_revision });
      reload();
    } catch (cause) {
      const refusal = pipelineRefusal(cause);
      const current = live.current && sent.current === attempt;
      if (!refusal || refusal.status >= 500) { if (current) setNotice({ kind: "lost" }); return; }
      if (sent.current === attempt) sent.current = null;
      const waiting = kept.owns(id, keep) ? kept.read(id) : null;
      if (waiting?.sent === attempt) { kept.keep(id, { ...waiting, sent: null }, keep); tell(); }
      if (!current) return;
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
    resume: () => { if (waiting) open(waiting.edit, waiting.sent); },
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
