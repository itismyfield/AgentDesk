import { ChevronDown, Trash2 } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { deleteCampaign, type Campaign } from "../../api/campaigns";
import { ApiRequestError } from "../../api/httpClient";
import {
  DEFAULT_WORKFLOW_OPTIONS, isDefinitiveAnswer, sendServerCampaignCommand, serverCampaignProfile, serverCampaignRejection,
  type ServerCampaignCommand, type ServerCampaignDocument,
} from "../../api/serverCampaigns";
import { PageFrame } from "../../app/PageFrame";
import { useShellFocus } from "../../app/shellFocus";
import { Button } from "../../kit/free/button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { STORAGE_KEYS } from "../../lib/storageKeys";
import { readLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { Cap, Chip, KitCard, Num, ROW_HOVER_CLASS, cn } from "../common/KitPrimitives";
import { BottomSheet } from "../common/overlay/BottomSheet";
import { Modal } from "../common/overlay/Modal";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { WidgetState } from "../common/WidgetState";
import CampaignAutoQueueToggle, { useAutoQueueRequests } from "./CampaignAutoQueueToggle";
import { CampaignBatchTracker } from "./CampaignApprovalBanner";
import CampaignBoard from "./CampaignBoard";
import { legacyBoard, serverBoard } from "./campaignBoardModel";
import CampaignDetail from "./CampaignDetail";
import CampaignList, { EntrySplit } from "./CampaignList";
import { campaignIssueLabel } from "./campaignModel";
import CampaignNodeDetails, { type CampaignDraft } from "./CampaignNodeDetails";
import CampaignOverview, { type TaskView } from "./CampaignOverview";
import CampaignPipeline from "./CampaignPipeline";
import {
  LEDGER_STATUS_LABELS, entryKey, legacyEntry, legacyTask, recentServerEvents, recentTaskChanges, serverEntry, serverTasks, statusSentence, type CampaignEntry,
} from "./campaignOverviewModel";
import { Badge, CAMPAIGN_SCOPE, type Tr } from "./campaignPresentation";
import CampaignRelations from "./CampaignRelations";
import CampaignRelationsEditor from "./CampaignRelationsEditor";
import type { EditScope } from "./relationsEditorModel";
import ServerCampaignControls, { type ControlCommand } from "./ServerCampaignControls";
import ServerCampaignSections, { ServerTaskDetails } from "./ServerCampaignDetail";
import ServerCampaignForm, { createDraft, editDraft, isUntouchedCreate, type DefinitionDraft } from "./ServerCampaignForm";
import {
  DISPLAY_LABELS, campaignLocationQuery, commandAvailability, newIdempotencyKey, parseCampaignLocation, reconcileStop, rejectionText, stopRequest,
  type CampaignDetailView, type CampaignLocation, type StopIntent,
} from "./serverCampaignModel";
import { queueLocationQuery, parseQueueLocation } from "./campaignQueueModel";
import { currentEditorToken, isOrphanedEditorEntry, useEditorHistory } from "./useEditorHistory";
import { useLegacyCampaigns } from "./useLegacyCampaigns";
import { useServerCampaignHolds } from "./useServerCampaignHolds";
import { useServerCampaignReads } from "./useServerCampaignReads";
import "./campaigns.css";

const CampaignQueueTab = lazy(() => import("./CampaignQueueTab"));

type CampaignTab = "campaigns" | "queue";
// Disjoint from edit keys, so a campaign named "new" never shares the create draft.
const NEW_DRAFT = "create";
const editKey = (id: string) => `edit:${id}`;
const POLL_MS = 15_000;
// Both campaign lists are re-read on this slower beat; a failed list read is retried on the next poll.
const LIST_POLL_MS = 60_000;
// Route paths match without regard to a trailing slash or case.
const samePage = (a: string, b: string) => a.replace(/\/+$/, "").toLowerCase() === b.replace(/\/+$/, "").toLowerCase();

export default function CampaignsPanel({ language }: { language: string }) {
  const tr: Tr = useCallback((ko, en) => language === "ko" ? ko : en, [language]);
  // A link names the tab, or the mode, campaign and task; without one the legacy selection is restored.
  const [linked] = useState(() => parseCampaignLocation(window.location.search));
  const [queueLink] = useState(() => parseQueueLocation(window.location.search));
  const [tab, setTab] = useState<CampaignTab>(queueLink ? "queue" : "campaigns");
  const [queueCard, setQueueCard] = useState<string | null>(queueLink?.card ?? null);
  const legacy = useLegacyCampaigns();
  const { campaigns, live, loading, error, refreshedAt, checkedRead, onSaved, onDeleted } = legacy;
  const [deleteTarget, setDeleteTarget] = useState<Campaign | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, CampaignDraft>>({});
  const onDraftChange = (key: string, draft: CampaignDraft | null, expected?: CampaignDraft) => setDrafts((current) => {
    // A save may finish after this task was reopened and its draft changed.
    if (expected && current[key] !== expected) return current;
    const next = { ...current };
    if (draft) next[key] = draft; else delete next[key];
    return next;
  });
  const [selectedId, setSelectedId] = useState<string | null>(() => linked?.mode === "legacy" ? linked.campaign : readLocalStorageValue(STORAGE_KEYS.dashboardActiveCampaign, null, { validate: (value): value is string | null => value === null || typeof value === "string" }));
  useEffect(() => {
    if (refreshedAt === null) return;
    setSelectedId((current) => campaigns.some((value) => value.id === current) ? current : campaigns.find((value) => value.status === "active")?.id ?? campaigns[0]?.id ?? null);
  }, [campaigns, refreshedAt]);
  useEffect(() => { writeLocalStorageValue(STORAGE_KEYS.dashboardActiveCampaign, selectedId); }, [selectedId]);

  const [mode, setMode] = useState<CampaignLocation["mode"]>(linked?.mode ?? "legacy");
  // The list carries node summaries; the campaign on screen is read in full as soon as it shows.
  const selectedPartial = tab === "campaigns" && mode === "legacy" && campaigns.some((value) => value.id === selectedId && value.nodes_partial);
  const { refreshCampaign } = legacy;
  useEffect(() => { if (selectedPartial && selectedId) void refreshCampaign(selectedId); }, [selectedPartial, selectedId, refreshCampaign]);
  const [serverSelected, setServerSelected] = useState<string | null>(linked?.mode === "server" ? linked.campaign : null);
  const [node, setNode] = useState<string | null>(linked?.node ?? null);
  const [detailView, setDetailView] = useState<CampaignDetailView>(() => linked?.view ?? "overview");
  // The ledger relations editor's scope while it is open, tied to the campaign it opened on; an orphaned entry reached via
  // browser Back after navigating away stays closed (draft kept in the tab) so Back does not spin in place (P2-4).
  const [edit, setEdit] = useState<{ campaign: string; scope: EditScope } | null>(() =>
    linked?.mode === "legacy" && linked.edit && !isOrphanedEditorEntry() ? { campaign: linked.campaign, scope: linked.edit } : null,
  );
  const editing = mode === "legacy" && edit?.campaign === selectedId ? edit.scope : null;
  const setEditing = (scope: EditScope | null) => setEdit(scope && selectedId ? { campaign: selectedId, scope } : null);
  const leave = useRef<((proceed: () => void) => void) | null>(null);
  const leaveEditor = (proceed: () => void) => leave.current ? leave.current(proceed) : proceed();
  const server = useServerCampaignReads(mode === "server" ? serverSelected : null);
  const { summaries, listLoaded, listError, details, detail, events, refreshList, refreshDetail } = server;
  const serverDoc = server.doc;
  const serverDown = !!listError || server.silent;
  const connection = serverDown || detail?.error ? "stale" : "live";
  const [serverDrafts, setServerDrafts] = useState<Record<string, DefinitionDraft>>({});
  // The form the user just opened or filled takes focus once; showing it again later does not.
  const focusRequest = useRef<{ key: string; n: number } | null>(null);
  const focusCount = useRef(0);
  const [stops, setStops] = useState<Record<string, StopIntent>>({});
  // A command's progress and refusal belong to the campaign it was sent for.
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const [commandErrors, setCommandErrors] = useState<Record<string, string>>({});

  const refreshServer = useCallback((campaign: string | null) => {
    void refreshList();
    if (campaign) void refreshDetail(campaign);
  }, [refreshList, refreshDetail]);
  const refreshAll = () => { void legacy.refresh(); refreshServer(mode === "server" ? serverSelected : null); };

  // Each poll reads the campaign on screen; the lists come on a slower beat. Nothing is read while hidden.
  const listsReadAt = useRef(0);
  const readListsIfDue = () => {
    if (Date.now() - listsReadAt.current < LIST_POLL_MS && !legacy.error && !listError) return false;
    listsReadAt.current = Date.now();
    void legacy.refresh(true); void refreshList(true);
    return true;
  };
  const poll = useRef<(visible: boolean) => void>(() => {});
  poll.current = (visible) => {
    const watching = visible && tab === "campaigns";
    server.tick(watching);
    if (visible && readListsIfDue()) return;
    if (watching && mode === "legacy" && selectedId) void legacy.refreshCampaign(selectedId);
  };
  const resume = useRef<() => void>(() => {});
  resume.current = () => {
    if (readListsIfDue() || tab !== "campaigns") return;
    if (mode === "server") server.resume();
    else if (selectedId) void legacy.refreshCampaign(selectedId);
  };
  useEffect(() => {
    listsReadAt.current = Date.now();
    void legacy.refresh(); void refreshList(true);
    const interval = window.setInterval(() => poll.current(document.visibilityState === "visible"), POLL_MS);
    const onVisibility = () => { if (document.visibilityState === "visible") resume.current(); };
    document.addEventListener("visibilitychange", onVisibility);
    return () => { window.clearInterval(interval); document.removeEventListener("visibilitychange", onVisibility); };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps -- reads start once; polls read the latest state through refs

  useEffect(() => setStops((current) => {
    let changed = false;
    const next: Record<string, StopIntent> = {};
    for (const [campaign, intent] of Object.entries(current)) {
      const doc = details[campaign]?.doc ?? undefined;
      const settled = doc ? reconcileStop(intent, doc.view, events?.campaign === campaign ? events.events ?? [] : []) : intent;
      if (settled) next[campaign] = settled; else changed = true;
    }
    return changed ? next : current;
  }), [details, events]);

  const selectedLegacy = mode === "legacy" ? campaigns.find((value) => value.id === selectedId) : undefined;
  const effectiveView: CampaignDetailView =
    (mode === "server" && detailView === "relations") ||
    (mode === "legacy" && selectedLegacy !== undefined && selectedLegacy.nodes.length === 0 && detailView === "relations")
      ? "overview"
      : detailView;
  const viewField = effectiveView !== "overview" ? { view: effectiveView } : {};
  const location: CampaignLocation | null = mode === "server"
    ? serverSelected ? { mode, campaign: serverSelected, node, ...viewField } : null
    : selectedId ? { mode, campaign: selectedId, node, ...viewField, ...editing ? { edit: editing } : {} } : null;
  const query = tab === "queue" ? queueLocationQuery(queueCard) : location ? campaignLocationQuery(location) : null;
  const phone = useIsMobile();
  const [home] = useState(() => window.location.pathname);
  const targetEditorUrl = editing && selectedId
    ? `${home}${campaignLocationQuery({ mode: "legacy", campaign: selectedId, node, ...viewField, edit: editing })}`
    : undefined;
  const restoreRelationsRef = useRef<() => void>(() => {});
  const relationsHistory = useEditorHistory({
    active: !!editing,
    enabled: !phone && samePage(window.location.pathname, home),
    editorUrl: targetEditorUrl,
    onBack: () => {
      if (leave.current) restoreRelationsRef.current();
      leaveEditor(closeRelationsEditor);
    },
  });
  restoreRelationsRef.current = relationsHistory.restoreEntry;
  const closeRelationsEditor = () => {
    relationsHistory.releaseEntry();
    setEditing(null);
  };
  const startEdit = (scope: EditScope) => {
    if (selectedId) setEditing(scope);
  };
  const currentPathname = window.location.pathname;
  const currentSearch = window.location.search;
  useEffect(() => {
    const { pathname, search, hash } = window.location;
    const onEditorEntry = currentEditorToken() !== null;
    if (!query || !samePage(pathname, home) || (editing && !phone && !onEditorEntry) || isOrphanedEditorEntry()) return;
    if (search !== query) window.history.replaceState(window.history.state, "", `${pathname}${query}${hash}`);
  }, [query, home, editing, phone, currentPathname, currentSearch]);

  const selectServer = (id: string) => {
    if (mode !== "server" || serverSelected !== id) setDetailView("overview");
    setMode("server"); setServerSelected(id); setNode(null);
  };
  const runCommand = async (doc: ServerCampaignDocument, name: ControlCommand, nodeId?: string) => {
    const { view } = doc;
    const campaign = view.campaign_id;
    let key = newIdempotencyKey();
    let body: ServerCampaignCommand;
    let intent: StopIntent | null = null;
    if (name === "stop_immediate" || name === "stop_finish_stage") {
      intent = stopRequest(stops[campaign] ?? null, view, name === "stop_immediate" ? "immediate" : "finish_stage", newIdempotencyKey);
      ({ key, command: body } = intent);
      setStops((current) => ({ ...current, [campaign]: intent! }));
    } else if (name === "start") body = { command: "start", expected_definition_revision: view.definition_revision };
    else if (name === "resume") body = { command: "resume", expected_definition_revision: view.definition_revision, expected_run: view.run_id ?? "" };
    else body = { command: "retry", expected_definition_revision: view.definition_revision, expected_run: view.run_id ?? "", node_id: nodeId ?? "" };
    const forget = () => setStops((current) => { const next = { ...current }; if (next[campaign]?.key === key) delete next[campaign]; return next; });
    setBusy((current) => new Set(current).add(campaign));
    setCommandErrors((current) => { const next = { ...current }; delete next[campaign]; return next; });
    try {
      await sendServerCampaignCommand(campaign, body, key);
      forget();
    } catch (cause) {
      const refusal = serverCampaignRejection(cause);
      if (intent && !isDefinitiveAnswer(refusal)) {
        setStops((current) => ({ ...current, [campaign]: { ...intent!, status: "unconfirmed" } }));
      } else {
        forget();
        const text = !refusal ? tr("응답을 받지 못했습니다. 다음 갱신에서 결과를 확인하세요.", "No answer arrived. The next refresh shows the outcome.")
          : refusal.rejection ? rejectionText(refusal.rejection, tr) : refusal.status === 409 ? rejectionText("idempotency_conflict", tr) : refusal.message;
        setCommandErrors((current) => ({ ...current, [campaign]: text }));
      }
    } finally {
      setBusy((current) => { const next = new Set(current); next.delete(campaign); return next; });
      refreshServer(campaign); // The screen shows the server's view after a write, never one built from the reply.
    }
  };
  const setServerDraft = (key: string, update: (current: DefinitionDraft) => DefinitionDraft | null) => setServerDrafts((current) => {
    // A save answering after the draft was closed must not reopen it.
    if (!current[key]) return current;
    const draft = update(current[key]);
    const next = { ...current };
    if (draft) next[key] = draft; else delete next[key];
    return next;
  });
  const requestFocus = (key: string) => { focusRequest.current = { key, n: ++focusCount.current }; };
  const openDraft = (key: string, draft: () => DefinitionDraft) => {
    requestFocus(key);
    setServerDrafts((current) => current[key] ? { ...current } : { ...current, [key]: draft() });
  };
  // A copy fills an untouched create form; one being written is kept and says the copy was not applied.
  const copyToCreate = (definition: ServerCampaignDocument["definition"]) => {
    requestFocus(NEW_DRAFT);
    setServerDrafts((current) => {
      const existing = current[NEW_DRAFT];
      if (!existing || isUntouchedCreate(existing)) return { ...current, [NEW_DRAFT]: createDraft(definition) };
      if (existing.pending) return { ...current };
      const text = tr("작성 중인 새 캠페인이 있어 복사하지 않았습니다. 생성하거나 취소한 뒤 다시 복사하세요.", "A new campaign is already being written, so nothing was copied. Create or cancel it, then copy again.");
      return { ...current, [NEW_DRAFT]: { ...existing, status: { kind: "error", text } } };
    });
  };
  const renderForm = (key: string, disabled: boolean) => serverDrafts[key] && <ServerCampaignForm key={key}
    draft={serverDrafts[key]} disabled={disabled} tr={tr}
    focus={focusRequest.current?.key === key ? focusRequest.current.n : 0} onFocused={() => { focusRequest.current = null; }}
    onDraftChange={(update) => setServerDraft(key, update)} onCancel={() => { if (key === NEW_DRAFT) setCreatingFocus(false); setServerDraft(key, () => null); }} onConflict={() => refreshServer(key === NEW_DRAFT ? null : key.slice("edit:".length))}
    onSaved={(id) => {
      // The form keeps edits made while a create was in flight; they continue as an edit of the new campaign.
      if (key === NEW_DRAFT) {
        setCreatingFocus(false);
        setServerDrafts((current) => {
          // Only the draft the create came from moves; one opened after it stays a create.
          if (current[NEW_DRAFT]?.mode !== "edit" || current[NEW_DRAFT].id !== id) return current;
          // An edit draft already open for the campaign keeps its key; both drafts stay to be saved or cancelled.
          if (current[editKey(id)]) return current;
          const { [NEW_DRAFT]: kept, ...rest } = current;
          return { ...rest, [editKey(id)]: kept };
        });
        selectServer(id);
      }
      refreshServer(id);
    }} />;

  const holds = useServerCampaignHolds(summaries, listLoaded, tab === "queue");
  const [picking, setPicking] = useState(false);
  const [creatingFocus, setCreatingFocus] = useState(false);
  const [pipelineEditing, setPipelineEditing] = useState(false);
  const autoRuns = useAutoQueueRequests();
  const campaign = selectedLegacy;
  const entries: CampaignEntry[] = [
    ...campaigns.map((value) => legacyEntry(value, live[value.id], tr)),
    ...summaries.map((summary) => serverEntry(summary, details[summary.view.campaign_id]?.doc ?? null, tr)),
  ];
  // A linked campaign past the list's pages stays listed once its own read answers, so it can be picked again.
  if (serverDoc && !summaries.some((summary) => summary.view.campaign_id === serverDoc.view.campaign_id)) entries.push(serverEntry({ definition: serverDoc.definition, view: serverDoc.view }, serverDoc, tr));
  const selectedKey = mode === "server" ? serverSelected && entryKey("server", serverSelected) : campaign ? entryKey("legacy", campaign.id) : null;
  const selectedEntry = entries.find((entry) => entry.key === selectedKey);
  const select = (entry: CampaignEntry) => leaveEditor(() => {
    setPicking(false);
    setCreatingFocus(false);
    if (editing) relationsHistory.releaseEntry();
    if (entry.kind === "server") selectServer(entry.id);
    else {
      if (mode !== "legacy" || selectedId !== entry.id) setDetailView("overview");
      setMode("legacy"); setSelectedId(entry.id); setNode(null); setEdit(null);
    }
  });
  const createNew = () => { setPicking(false); setCreatingFocus(true); openDraft(NEW_DRAFT, () => createDraft(null)); };
  const list = <CampaignList entries={entries} selectedKey={selectedKey} onSelect={select} onCreate={createNew} createDisabled={serverDown}
    onRefresh={refreshAll} refreshing={loading} tr={tr} />;

  const legacyTasks: TaskView[] = campaign ? campaign.nodes.map((value) => ({ ...legacyTask(value, live[campaign.id]?.[value.id]), live: live[campaign.id]?.[value.id], hold: value.post_merge_hold })) : [];
  const serverEvents = server.events?.campaign === serverDoc?.view.campaign_id ? server.events?.events ?? [] : [];
  const serverTaskViews = serverDoc ? serverTasks(serverDoc, serverEvents, tr) : [];
  const openNode = node && (campaign?.nodes.find((value) => value.id === node) ?? (mode === "server" ? serverDoc?.definition.nodes.find((value) => value.id === node) : undefined));
  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    const targetId = deleteTarget.id;
    setDeleting(true);
    setDeleteError(null);
    try {
      await deleteCampaign(targetId);
      if (selectedId === targetId) { setNode(null); setEdit(null); }
      if (campaigns.length === 1 && campaigns[0]?.id === targetId && summaries.length > 0) {
        selectServer(summaries[0].view.campaign_id);
      }
      onDeleted(targetId);
      setDeleteTarget(null);
    } catch (cause) {
      if (cause instanceof ApiRequestError && cause.status === 404) {
        if (selectedId === targetId) { setNode(null); setEdit(null); }
        onDeleted(targetId);
        setDeleteTarget(null);
      } else if (cause instanceof ApiRequestError && cause.status === 409) {
        setDeleteError(tr("진행 중인 캠페인은 삭제할 수 없어요. 먼저 일시정지하거나 취소한 뒤 다시 시도하세요.", "Active campaigns cannot be deleted. Pause or cancel it first."));
        void legacy.refreshCampaign(targetId);
      } else {
        setDeleteError(cause instanceof Error ? cause.message : tr("캠페인을 삭제하지 못했습니다.", "Could not delete the campaign."));
      }
    } finally {
      setDeleting(false);
    }
  };
  const legacyDetail = campaign && <CampaignDetail key={`legacy:${campaign.id}`} title={campaign.title} showTitle={!phone} tr={tr}
    view={effectiveView} onViewChange={setDetailView}
    chips={!phone && <span className="flex flex-wrap items-center gap-2 text-xs text-[var(--fg-muted)]">
      <Chip title={tr("작업 기록부로 관리하는 캠페인", "Campaign kept as a task ledger")}>{tr("원장", "Ledger")}</Chip>
      <Num>{tr("라운드", "Round")} {campaign.round}</Num>
    </span>}
    actions={<Button
      variant="secondary"
      size="sm"
      icon={<Trash2 aria-hidden size={14} />}
      data-testid="campaign-delete-trigger"
      disabled={campaign.status === "active"}
      title={campaign.status === "active"
        ? tr("진행 중인 캠페인은 먼저 일시정지하거나 취소한 뒤 삭제할 수 있어요.", "Pause or cancel an active campaign before deleting it.")
        : undefined}
      onClick={() => leaveEditor(() => { setDeleteError(null); setDeleteTarget(campaign); })}
    >{tr("삭제", "Delete")}</Button>}
    sentence={statusSentence(tr(...LEDGER_STATUS_LABELS[campaign.status]), legacyTasks, tr)}
    tracker={<CampaignBatchTracker campaign={campaign} tasks={legacyTasks} onOpenTask={setNode} tr={tr} />}
    notes={<>
      {editing && phone && <p role="status" className="m-0 rounded-lg border border-[var(--line)] px-3 py-2 text-sm text-[var(--fg-muted)]">{tr("관계도 편집은 900px 넘는 화면에서 열려요. 여기서는 보기만 해요.", "The relations editor opens on screens wider than 900px. This screen only shows them.")}</p>}
      {campaign.status === "active" && <Cap className="hidden max-[899px]:block pointer-coarse:block">{tr("진행 중에는 일시정지·취소 후 삭제할 수 있어요.", "Pause or cancel before deleting.")}</Cap>}
    </>}
    description={campaign.description && <details className="group min-w-0 text-xs text-[var(--fg-muted)]">
      <summary className="flex w-fit cursor-pointer list-none items-center gap-1.5 rounded-[var(--r-sm)] px-1 hover:text-[var(--fg)] [&::-webkit-details-marker]:hidden">
        <ChevronDown aria-hidden className="size-3.5 -rotate-90 transition-transform group-open:rotate-0 motion-reduce:transition-none" />{tr("캠페인 설명", "Campaign description")}
      </summary>
      <p className="campaign-description mt-1 max-w-[72ch] px-1 text-[var(--fg-dim)]">{campaign.description}</p>
    </details>}
    overview={(controls) => <CampaignOverview tasks={legacyTasks} limit={null} showPr hasTracker={legacyTasks.length > 0} asOf={refreshedAt ? new Date(refreshedAt).toISOString() : null}
      summaryExtra={<CampaignAutoQueueToggle key={campaign.id} campaign={campaign} tr={tr} onSaved={onSaved} checkedRead={checkedRead} held={autoRuns(campaign.id)} />}
      recent={{ title: tr("최근 바뀐 작업", "Recently changed tasks"), entries: recentTaskChanges(legacyTasks) }}
      selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    relations={campaign.nodes.length > 0 && <CampaignRelations campaign={campaign} live={live[campaign.id]} selectedId={node} onOpen={setNode} onEdit={phone ? undefined : startEdit} tr={tr} />}
    board={(controls) => <CampaignBoard columns={legacyBoard(campaign.nodes, live[campaign.id])} tasks={legacyTasks} selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    pipeline={<CampaignPipeline source={{ kind: "legacy" }} campaign={campaign} tasks={legacyTasks} tr={tr} />}
    task={openNode && "status" in openNode ? { id: openNode.id, label: campaignIssueLabel(openNode), body: <CampaignNodeDetails key={openNode.id} campaign={campaign} node={openNode} live={live[campaign.id]?.[openNode.id]} tr={tr} onSaved={onSaved}
      editing={drafts[`${campaign.id}:${openNode.id}`] ?? null} onDraftChange={(draft, expected) => onDraftChange(`${campaign.id}:${openNode.id}`, draft, expected)} /> } : null}
    onCloseTask={() => setNode(null)} />;

  const serverDetail = serverDoc && (() => {
    const { definition, view } = serverDoc;
    const id = view.campaign_id;
    const edit = commandAvailability(view, "edit_definition", connection);
    const shown = server.events?.campaign === id ? server.events : null;
    const profile = serverCampaignProfile(view);
    const retry = commandAvailability(view, "prepare_retry", connection);
    const commands = <ServerCampaignControls view={view} connection={connection} stopIntent={stops[id] ?? null} busy={busy.has(id)} error={commandErrors[id] ?? null} onCommand={(name) => void runCommand(serverDoc, name)} tr={tr} />;
    return <CampaignDetail key={`server:${id}`} title={definition.title} showTitle={!phone} tr={tr}
      view={effectiveView} onViewChange={setDetailView}
      chips={(!phone || view.unknown) && <span className="flex flex-wrap items-center gap-2 text-xs">
        {!phone && <><Chip>{tr("서버", "Server")}</Chip><Chip className="font-mono">{definition.repository}</Chip></>}
        {view.unknown && <Badge status="blocked" label={tr("확인 불가", "Unknown")} tr={tr} />}
      </span>}
      sentence={statusSentence(tr(...DISPLAY_LABELS[view.display]), serverTaskViews, tr)}
      actions={<>
        <Button variant="secondary" size="sm" disabled={!edit.enabled} title={edit.reason ? rejectionText(edit.reason, tr) : undefined} onClick={() => openDraft(editKey(id), () => editDraft(serverDoc))}>{tr("정의 편집", "Edit definition")}</Button>
        {view.control === "succeeded" && <Button variant="secondary" size="sm" onClick={() => copyToCreate(definition)}>{tr("정의를 복사해 새 캠페인", "Copy definition to a new campaign")}</Button>}
      </>}
      notes={<>
        {detail?.error && <WidgetState kind="stale" title={tr("이 서버 캠페인을 갱신하지 못했습니다.", "Could not refresh this server campaign.")} description={detail.error + tr(" · 마지막 서버 스냅샷을 표시 중이며 중단만 보낼 수 있습니다.", " · Showing the last server snapshot; only stop can be sent.")} />}
        {!edit.enabled && edit.reason && <Cap className="hidden max-[899px]:block pointer-coarse:block">{rejectionText(edit.reason, tr)}</Cap>}
        {renderForm(editKey(id), !edit.enabled)}
        {!phone && commands}
      </>}
      overview={(controls) => <CampaignOverview tasks={serverTaskViews} limit={profile?.limits.concurrent_tasks ?? null} showPr={false} asOf={view.as_of}
        recent={{ title: tr("최근 이벤트", "Recent events"), entries: shown?.events ? recentServerEvents(shown.events) : null, note: shown && shown.failedAfter !== null ? tr("이벤트를 갱신하지 못했습니다", "Could not refresh events") : null }}
        footer={<>{phone && commands}<ServerCampaignSections document={serverDoc} link={`${window.location.origin}${window.location.pathname}${query ?? ""}`} tr={tr} /></>}
        selectedId={node} controls={controls} onOpen={setNode} campaignId={id} connection={connection} onApproved={() => refreshServer(id)} language={language} tr={tr} />}
      board={(controls) => <CampaignBoard columns={serverBoard(serverDoc, serverTaskViews, tr)} tasks={serverTaskViews} selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr}
        retry={{ enabled: retry.enabled && !busy.has(id), reason: retry.reason, onRetry: (nodeId) => runCommand(serverDoc, "prepare_retry", nodeId) }} />}
      pipeline={<CampaignPipeline source={{ kind: "server", id, stamp: view.as_of, sequence: view.last_event_sequence }} title={definition.title} dispositions={Object.fromEntries(view.nodes.map((value) => [value.id, value.runtime.disposition]))}
        approvals={definition.workflow_options ?? DEFAULT_WORKFLOW_OPTIONS} leave={leave} onEditing={setPipelineEditing} tr={tr} />}
      leave={leaveEditor} focus={!phone && pipelineEditing}
      task={openNode && !("status" in openNode) ? { id: openNode.id, label: openNode.id, body: <ServerTaskDetails document={serverDoc} nodeId={openNode.id}
        gate={serverTaskViews.find((task) => task.id === openNode.id)?.gate ?? null} connection={connection} busy={busy.has(id)} onCommand={(name, nodeId) => void runCommand(serverDoc, name, nodeId)} onApproved={() => refreshServer(id)} tr={tr} /> } : null}
      onCloseTask={() => setNode(null)} />;
  })();

  const legacyError = error && <WidgetState kind={campaigns.length ? "stale" : "error"} title={tr("캠페인을 갱신하지 못했습니다.", "Could not refresh campaigns.")} description={error + (campaigns.length ? tr(" · 이전 내용을 표시 중입니다.", " · Showing the previous snapshot.") : "")} action={<Button variant="secondary" size="sm" onClick={() => void legacy.refresh()}>{tr("다시 시도", "Retry")}</Button>} />;
  // On desktop the relations editor takes the whole window: the shell drops its rail and top bar, and no page title shows.
  const fullEditor = tab === "campaigns" && editing && !phone && campaign;
  useShellFocus(!!fullEditor);
  if (fullEditor) return <section data-testid="campaigns-page" className={`${CAMPAIGN_SCOPE} h-full min-w-0 text-sm`}>
    <div className="flex h-full min-h-0 flex-col">
      {legacyError}
      <CampaignRelationsEditor key={fullEditor.id} campaign={fullEditor} scope={editing} onScope={setEditing} onExit={closeRelationsEditor} onSaved={onSaved} leave={leave} tr={tr} />
    </div>
  </section>;

  const hideDetailForCreate = Boolean(serverDrafts[NEW_DRAFT]) && (
    mode === "legacy" || (creatingFocus && serverDoc?.view.control !== "succeeded")
  );
  // Below 1280px an open task pane leaves too little width beside the list, so the list folds into the picker.
  const folded = !phone && !!openNode && !hideDetailForCreate;
  const wideEditor = !phone && pipelineEditing;
  const pickerTitle = selectedEntry?.title ?? (mode === "server" ? serverDoc?.definition.title ?? serverSelected : null);
  return <PageFrame title={tr("캠페인", "Campaigns")} testId="campaigns-page" actions={!wideEditor && <div className="w-full sm:w-56">
    <SegmentedControl<CampaignTab> kind="tabs" variant="tray" fullWidth size="sm" aria-label={tr("캠페인 화면", "Campaign views")} value={tab} onChange={(next) => leaveEditor(() => { if (editing) closeRelationsEditor(); setTab(next); })}
      options={[{ value: "campaigns", label: tr("캠페인", "Campaigns"), controls: "campaign-panel-campaigns" }, { value: "queue", label: tr("대기열", "Queue"), controls: "campaign-panel-queue" }]} />
  </div>}>
  <section className={`${CAMPAIGN_SCOPE} min-w-0 text-sm`}>
    {tab === "queue" ? <div id="campaign-panel-queue" role="tabpanel" aria-label={tr("대기열", "Queue")} className="min-w-0">
      <Suspense fallback={<WidgetState kind="loading" title={tr("대기열을 불러오고 있습니다.", "Loading the queue.")} />}>
        <CampaignQueueTab language={language} tr={tr} campaigns={campaigns} campaignsLoaded={refreshedAt !== null && holds.loaded}
          campaignsError={refreshedAt === null ? error : null} onRetryCampaigns={() => { void legacy.refresh(); void refreshList(); }}
          heldIssueUrls={holds.issueUrls} serverHoldsIncomplete={!!listError || holds.failed > 0}
          selectedCardId={queueCard} onSelectCard={setQueueCard} onCampaignSaved={onSaved} />
      </Suspense>
    </div> : <div id="campaign-panel-campaigns" role="tabpanel" aria-label={tr("캠페인", "Campaigns")} className="grid min-w-0 gap-4">
      {/* Behind the pipeline editor nothing may take the focus. */}
      {!wideEditor && legacyError}
      {serverDown && <WidgetState kind={summaries.length || serverDoc ? "stale" : "error"} title={tr("서버 캠페인을 갱신하지 못했습니다.", "Could not refresh server campaigns.")} description={(listError ?? tr("서버가 응답하지 않습니다", "The server is not answering")) + (summaries.length || serverDoc ? tr(" · 마지막 서버 스냅샷을 표시 중이며 중단만 보낼 수 있습니다.", " · Showing the last server snapshot; only stop can be sent.") : "")} />}
      {/* The pipeline editor takes the list's width too; it comes back once editing ends. */}
      <div className={`grid min-w-0 gap-4 min-[900px]:gap-6 ${wideEditor ? "" : folded ? "min-[1280px]:grid-cols-[17.5rem_minmax(0,1fr)]" : "min-[900px]:grid-cols-[17.5rem_minmax(0,1fr)]"}`}>
        {(phone || folded) && !wideEditor && <KitCard pad="none" className={folded ? "min-[1280px]:!hidden" : undefined}>
          <button type="button" className={cn("campaign-picker m-0 flex min-h-14 w-full min-w-0 cursor-pointer items-center gap-2.5 border-0 bg-transparent px-3 py-2.5 text-left font-inherit text-inherit", ROW_HOVER_CLASS, folded && "min-[1280px]:!hidden")} aria-haspopup="dialog" onClick={() => setPicking(true)}>
            <span className="grid min-w-0 flex-1 gap-0.5">
              <span className="flex min-w-0 items-center gap-2"><strong className="truncate text-sm font-semibold text-[var(--fg)]">{pickerTitle ?? tr("캠페인 고르기", "Choose a campaign")}</strong>{selectedEntry && <Badge status={selectedEntry.status} label={selectedEntry.statusLabel} tr={tr} />}</span>
              <Cap className="truncate"><Num>{[selectedEntry && (selectedEntry.kind === "legacy" ? tr("원장", "Ledger") : selectedEntry.repo),
                selectedEntry?.total != null && tr(`작업 ${selectedEntry.done}/${selectedEntry.total} 완료`, `${selectedEntry.done}/${selectedEntry.total} done`), tr(`캠페인 ${entries.length}개 중`, `of ${entries.length} campaigns`)].filter(Boolean).join(" · ")}</Num></Cap>
              {!!selectedEntry?.split?.length && <EntrySplit entry={selectedEntry} tr={tr} className="mt-1" />}
            </span>
            <ChevronDown aria-hidden className="size-4 shrink-0 text-[var(--fg-muted)]" />
          </button>
        </KitCard>}
        {phone ? <BottomSheet open={picking} onClose={() => setPicking(false)} title={tr("캠페인 고르기", "Choose a campaign")}><div className={CAMPAIGN_SCOPE}>{list}</div></BottomSheet>
          : !wideEditor && <aside className={`min-w-0 ${folded ? "max-[1279px]:hidden" : ""}`}>{list}</aside>}
        {folded && <Modal open={picking} onClose={() => setPicking(false)} title={tr("캠페인 고르기", "Choose a campaign")} size="sm"><div className={CAMPAIGN_SCOPE}>{list}</div></Modal>}
        {deleteTarget && <Modal
          open
          onClose={() => { if (!deleting) { setDeleteTarget(null); setDeleteError(null); } }}
          closeOnBackdrop={!deleting}
          closeOnEsc={!deleting}
          title={tr("캠페인을 삭제할까요?", "Delete this campaign?")}
          size="sm"
        >
          <div className={`${CAMPAIGN_SCOPE} grid gap-3 text-sm`} data-testid="campaign-delete-modal">
            <p className="m-0 text-[var(--fg)] [word-break:keep-all]">
              <strong className="font-semibold">{deleteTarget.title}</strong>
              {tr(` (${deleteTarget.nodes.length}개 작업) 원장과 개정 기록을 영구 삭제합니다. 연결된 칸반 카드와 GitHub 이슈는 그대로 유지됩니다.`, ` (${deleteTarget.nodes.length} tasks) ledger and revision history will be permanently deleted. Linked Kanban cards and GitHub issues stay intact.`)}
            </p>
            {deleteError && <p role="alert" data-testid="campaign-delete-error" className="m-0 rounded-[var(--r-sm)] border border-[color-mix(in_oklch,var(--err)_45%,var(--line-soft))] bg-[var(--bg-2)] px-3 py-2 text-xs text-[var(--err)] [word-break:keep-all]">{deleteError}</p>}
            <div className="flex flex-wrap justify-end gap-2 pt-1">
              <Button variant="ghost" size="sm" disabled={deleting} data-testid="campaign-delete-cancel" onClick={() => { setDeleteTarget(null); setDeleteError(null); }}>{tr("취소", "Cancel")}</Button>
              <Button variant="destructive" size="sm" loading={deleting} disabled={deleting} data-testid="campaign-delete-confirm" onClick={() => void confirmDelete()}>{tr("삭제 확인", "Delete campaign")}</Button>
            </div>
          </div>
        </Modal>}
        <div className="grid min-w-0 content-start gap-4">
          {/* Nothing is called empty until both lists have answered without an error. */}
          {!campaigns.length && !summaries.length && !error && !serverDown && mode === "legacy" && !serverDrafts[NEW_DRAFT] && <WidgetState kind={loading || !listLoaded ? "loading" : "empty"} title={loading || !listLoaded ? tr("캠페인을 불러오고 있습니다.", "Loading campaigns.") : tr("등록된 캠페인이 없습니다.", "No campaigns yet.")} description={loading || !listLoaded ? undefined : tr("캠페인이 등록되면 작업 흐름과 진행 상황이 여기에 표시됩니다.", "Registered campaigns and their progress will appear here.")} />}
          {!wideEditor && renderForm(NEW_DRAFT, serverDown)}
          {!hideDetailForCreate && (mode === "legacy" ? legacyDetail : serverSelected && (serverDetail
            ?? (detail?.error ? <WidgetState kind="error" title={tr("이 서버 캠페인을 갱신하지 못했습니다.", "Could not refresh this server campaign.")} description={detail.error} />
              : <WidgetState kind={detail && !detail.loading ? "empty" : "loading"} title={detail && !detail.loading ? tr("이 서버 캠페인을 찾을 수 없습니다.", "This server campaign was not found.") : tr("서버 캠페인을 불러오고 있습니다.", "Loading server campaigns.")} />)))}
        </div>
      </div>
    </div>}
  </section>
  </PageFrame>;
}
