import { ChevronDown, Trash2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { deleteCampaign, type Campaign } from "../../api/campaigns";
import { ApiRequestError } from "../../api/httpClient";
import { PageFrame } from "../../app/PageFrame";
import { useShellFocus } from "../../app/shellFocus";
import { Button } from "../../kit/free/button-clean";
import { STORAGE_KEYS } from "../../lib/storageKeys";
import { readLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { Cap, Chip, KitCard, Num, ROW_HOVER_CLASS, cn } from "../common/KitPrimitives";
import { BottomSheet } from "../common/overlay/BottomSheet";
import { Modal } from "../common/overlay/Modal";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { WidgetState } from "../common/WidgetState";
import { CampaignBatchTracker } from "./CampaignBatchTracker";
import CampaignBoard from "./CampaignBoard";
import { legacyBoard } from "./campaignBoardModel";
import CampaignDetail from "./CampaignDetail";
import CampaignList, { EntrySplit } from "./CampaignList";
import { campaignIssueLabel } from "./campaignModel";
import CampaignNodeDetails, { type CampaignDraft } from "./CampaignNodeDetails";
import CampaignOverview, { type TaskView } from "./CampaignOverview";
import CampaignPipeline from "./CampaignPipeline";
import {
  LEDGER_STATUS_LABELS, entryKey, legacyEntry, legacyTask, recentTaskChanges, statusSentence, type CampaignEntry,
} from "./campaignOverviewModel";
import { Badge, CAMPAIGN_SCOPE, type Tr } from "./campaignPresentation";
import CampaignRelations from "./CampaignRelations";
import CampaignRelationsEditor from "./CampaignRelationsEditor";
import { campaignLocationQuery, parseCampaignLocation, type CampaignDetailView, type CampaignLocation, type EditScope } from "./relationsEditorModel";
import { currentEditorToken, isOrphanedEditorEntry, useEditorHistory } from "./useEditorHistory";
import { useLegacyCampaigns } from "./useLegacyCampaigns";
import "./campaigns.css";

const POLL_MS = 15_000;
const LIST_POLL_MS = 60_000;
// Route paths match without regard to a trailing slash or case.
const samePage = (a: string, b: string) => a.replace(/\/+$/, "").toLowerCase() === b.replace(/\/+$/, "").toLowerCase();

export default function CampaignsPanel({ language }: { language: string }) {
  const tr: Tr = useCallback((ko, en) => language === "ko" ? ko : en, [language]);
  const [linked] = useState(() => parseCampaignLocation(window.location.search));
  const legacy = useLegacyCampaigns();
  const { campaigns, live, loading, error, refreshedAt, onSaved, onDeleted } = legacy;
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
  const [selectedId, setSelectedId] = useState<string | null>(() => linked?.campaign ?? readLocalStorageValue(STORAGE_KEYS.dashboardActiveCampaign, null, { validate: (value): value is string | null => value === null || typeof value === "string" }));
  useEffect(() => {
    if (refreshedAt === null) return;
    setSelectedId((current) => campaigns.some((value) => value.id === current) ? current : campaigns.find((value) => value.status === "active")?.id ?? campaigns[0]?.id ?? null);
  }, [campaigns, refreshedAt]);
  useEffect(() => { writeLocalStorageValue(STORAGE_KEYS.dashboardActiveCampaign, selectedId); }, [selectedId]);

  // The list carries node summaries; the campaign on screen is read in full as soon as it shows.
  const selectedPartial = campaigns.some((value) => value.id === selectedId && value.nodes_partial);
  const { refresh, refreshCampaign } = legacy;
  useEffect(() => { if (selectedPartial && selectedId) void refreshCampaign(selectedId); }, [selectedPartial, selectedId, refreshCampaign]);
  const [node, setNode] = useState<string | null>(linked?.node ?? null);
  const [detailView, setDetailView] = useState<CampaignDetailView>(() => linked?.view ?? "overview");
  // The ledger relations editor's scope while it is open, tied to the campaign it opened on; an orphaned entry reached via
  // browser Back after navigating away stays closed (draft preserved in memory) so Back does not spin in place (P2-4).
  const [edit, setEdit] = useState<{ campaign: string; scope: EditScope } | null>(() =>
    linked?.edit && !isOrphanedEditorEntry() ? { campaign: linked.campaign, scope: linked.edit } : null,
  );
  const editing = edit?.campaign === selectedId ? edit.scope : null;
  const setEditing = (scope: EditScope | null) => setEdit(scope && selectedId ? { campaign: selectedId, scope } : null);
  const leave = useRef<((proceed: () => void) => void) | null>(null);
  const leaveEditor = (proceed: () => void) => leave.current ? leave.current(proceed) : proceed();
  // Each poll reads the campaign on screen; the lists come on a slower beat. Nothing is read while hidden.
  const listsReadAt = useRef(0);
  const readListsIfDue = () => {
    if (Date.now() - listsReadAt.current < LIST_POLL_MS && !legacy.error) return false;
    listsReadAt.current = Date.now();
    void legacy.refresh(true);
    return true;
  };
  const poll = useRef<(visible: boolean) => void>(() => {});
  poll.current = (visible) => {
    if (visible && readListsIfDue()) return;
    if (visible && selectedId) void legacy.refreshCampaign(selectedId);
  };
  useEffect(() => {
    listsReadAt.current = Date.now();
    void refresh();
    const interval = window.setInterval(() => poll.current(document.visibilityState === "visible"), POLL_MS);
    const onVisibility = () => { if (document.visibilityState === "visible") poll.current(true); };
    document.addEventListener("visibilitychange", onVisibility);
    return () => { window.clearInterval(interval); document.removeEventListener("visibilitychange", onVisibility); };
  }, [refresh]);

  const campaign = campaigns.find((value) => value.id === selectedId);
  const effectiveView: CampaignDetailView =
    (campaign?.nodes.length === 0 && detailView === "relations")
      ? "overview"
      : detailView;
  const viewField = effectiveView !== "overview" ? { view: effectiveView } : {};
  const location: CampaignLocation | null = selectedId ? { mode: "legacy", campaign: selectedId, node, ...viewField, ...editing ? { edit: editing } : {} } : null;
  const query = location ? campaignLocationQuery(location) : null;
  const phone = useIsMobile();
  const targetEditorUrl = editing && selectedId
    ? `${window.location.pathname}${campaignLocationQuery({ mode: "legacy", campaign: selectedId, node, ...viewField, edit: editing })}`
    : undefined;
  const restoreRelationsRef = useRef<() => void>(() => {});
  const relationsHistory = useEditorHistory({
    active: !!editing,
    enabled: !phone,
    editorUrl: targetEditorUrl,
    onBack: () => {
      if (leave.current) restoreRelationsRef.current();
      leaveEditor(() => setEditing(null));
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
  const [home] = useState(() => window.location.pathname);
  const currentPathname = window.location.pathname;
  const currentSearch = window.location.search;
  useEffect(() => {
    const { pathname, search, hash } = window.location;
    const onEditorEntry = currentEditorToken() !== null;
    if (!query || !samePage(pathname, home) || (editing && !phone && !onEditorEntry) || isOrphanedEditorEntry()) return;
    if (search !== query) window.history.replaceState(window.history.state, "", `${pathname}${query}${hash}`);
  }, [query, home, editing, phone, currentPathname, currentSearch]);

  const [picking, setPicking] = useState(false);
  const entries = campaigns.map((value) => legacyEntry(value, live[value.id], tr));
  const selectedKey = campaign ? entryKey(campaign.id) : null;
  const selectedEntry = entries.find((entry) => entry.key === selectedKey);
  const select = (entry: CampaignEntry) => leaveEditor(() => {
    setPicking(false);
    if (editing) relationsHistory.releaseEntry();
    if (selectedId !== entry.id) setDetailView("overview");
    setSelectedId(entry.id); setNode(null); setEdit(null);
  });
  const list = <CampaignList entries={entries} selectedKey={selectedKey} onSelect={select}
    onRefresh={() => void refresh()} refreshing={loading} tr={tr} />;

  const legacyTasks: TaskView[] = campaign ? campaign.nodes.map((value) => ({ ...legacyTask(value, live[campaign.id]?.[value.id]), live: live[campaign.id]?.[value.id], hold: value.post_merge_hold })) : [];
  const openNode = node && campaign?.nodes.find((value) => value.id === node);
  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    const targetId = deleteTarget.id;
    setDeleting(true);
    setDeleteError(null);
    try {
      await deleteCampaign(targetId);
      if (selectedId === targetId) { setNode(null); setEdit(null); }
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
      recent={{ title: tr("최근 바뀐 작업", "Recently changed tasks"), entries: recentTaskChanges(legacyTasks, tr) }}
      selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    relations={campaign.nodes.length > 0 && <CampaignRelations campaign={campaign} live={live[campaign.id]} selectedId={node} onOpen={setNode} onEdit={phone ? undefined : startEdit} tr={tr} />}
    board={(controls) => <CampaignBoard columns={legacyBoard(campaign.nodes, live[campaign.id])} tasks={legacyTasks} selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    pipeline={<CampaignPipeline campaign={campaign} tasks={legacyTasks} tr={tr} />}
    task={openNode ? { id: openNode.id, label: campaignIssueLabel(openNode), body: <CampaignNodeDetails key={openNode.id} campaign={campaign} node={openNode} live={live[campaign.id]?.[openNode.id]} tr={tr} onSaved={onSaved}
      editing={drafts[`${campaign.id}:${openNode.id}`] ?? null} onDraftChange={(draft, expected) => onDraftChange(`${campaign.id}:${openNode.id}`, draft, expected)} /> } : null}
    onCloseTask={() => setNode(null)} />;

  const legacyError = error && <WidgetState kind={campaigns.length ? "stale" : "error"} title={tr("캠페인을 갱신하지 못했습니다.", "Could not refresh campaigns.")} description={error + (campaigns.length ? tr(" · 이전 내용을 표시 중입니다.", " · Showing the previous snapshot.") : "")} action={<Button variant="secondary" size="sm" onClick={() => void legacy.refresh()}>{tr("다시 시도", "Retry")}</Button>} />;
  // On desktop the relations editor takes the whole window: the shell drops its rail and top bar, and no page title shows.
  const fullEditor = editing && !phone && campaign;
  useShellFocus(!!fullEditor);
  if (fullEditor) return <section data-testid="campaigns-page" className={`${CAMPAIGN_SCOPE} h-full min-w-0 text-sm`}>
    <div className="flex h-full min-h-0 flex-col">
      {legacyError}
      <CampaignRelationsEditor key={fullEditor.id} campaign={fullEditor} scope={editing} onScope={setEditing} onExit={closeRelationsEditor} onSaved={onSaved} leave={leave} tr={tr} />
    </div>
  </section>;

  // Below 1280px an open task pane leaves too little width beside the list, so the list folds into the picker.
  const folded = !phone && !!openNode;
  const pickerTitle = selectedEntry?.title;
  return <PageFrame title={tr("캠페인", "Campaigns")} testId="campaigns-page">
  <section className={`${CAMPAIGN_SCOPE} min-w-0 text-sm`}>
    <div id="campaign-panel-campaigns" className="grid min-w-0 gap-4">
      {legacyError}
      <div className={`grid min-w-0 gap-4 min-[900px]:gap-6 ${folded ? "min-[1280px]:grid-cols-[17.5rem_minmax(0,1fr)]" : "min-[900px]:grid-cols-[17.5rem_minmax(0,1fr)]"}`}>
        {(phone || folded) && <KitCard pad="none" className={folded ? "min-[1280px]:!hidden" : undefined}>
          <button type="button" className={cn("campaign-picker m-0 flex min-h-14 w-full min-w-0 cursor-pointer items-center gap-2.5 border-0 bg-transparent px-3 py-2.5 text-left font-inherit text-inherit", ROW_HOVER_CLASS, folded && "min-[1280px]:!hidden")} aria-haspopup="dialog" onClick={() => setPicking(true)}>
            <span className="grid min-w-0 flex-1 gap-0.5">
              <span className="flex min-w-0 items-center gap-2"><strong className="truncate text-sm font-semibold text-[var(--fg)]">{pickerTitle ?? tr("캠페인 고르기", "Choose a campaign")}</strong>{selectedEntry && <Badge status={selectedEntry.status} label={selectedEntry.statusLabel} tr={tr} />}</span>
              <Cap className="truncate"><Num>{[selectedEntry && tr("원장", "Ledger"),
                selectedEntry?.total != null && tr(`작업 ${selectedEntry.done}/${selectedEntry.total} 완료`, `${selectedEntry.done}/${selectedEntry.total} done`), tr(`캠페인 ${entries.length}개 중`, `of ${entries.length} campaigns`)].filter(Boolean).join(" · ")}</Num></Cap>
              {!!selectedEntry?.split?.length && <EntrySplit entry={selectedEntry} tr={tr} className="mt-1" />}
            </span>
            <ChevronDown aria-hidden className="size-4 shrink-0 text-[var(--fg-muted)]" />
          </button>
        </KitCard>}
        {phone ? <BottomSheet open={picking} onClose={() => setPicking(false)} title={tr("캠페인 고르기", "Choose a campaign")}><div className={CAMPAIGN_SCOPE}>{list}</div></BottomSheet>
          : <aside className={`min-w-0 ${folded ? "max-[1279px]:hidden" : ""}`}>{list}</aside>}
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
              {tr(` (${deleteTarget.nodes.length}개 작업) 원장과 개정 기록을 영구 삭제합니다. 연결된 GitHub 이슈는 그대로 유지됩니다.`, ` (${deleteTarget.nodes.length} tasks) ledger and revision history will be permanently deleted. Linked GitHub issues stay intact.`)}
            </p>
            {deleteError && <p role="alert" data-testid="campaign-delete-error" className="m-0 rounded-[var(--r-sm)] border border-[color-mix(in_oklch,var(--err)_45%,var(--line-soft))] bg-[var(--bg-2)] px-3 py-2 text-xs text-[var(--err)] [word-break:keep-all]">{deleteError}</p>}
            <div className="flex flex-wrap justify-end gap-2 pt-1">
              <Button variant="ghost" size="sm" disabled={deleting} data-testid="campaign-delete-cancel" onClick={() => { setDeleteTarget(null); setDeleteError(null); }}>{tr("취소", "Cancel")}</Button>
              <Button variant="destructive" size="sm" loading={deleting} disabled={deleting} data-testid="campaign-delete-confirm" onClick={() => void confirmDelete()}>{tr("삭제 확인", "Delete campaign")}</Button>
            </div>
          </div>
        </Modal>}
        <div className="grid min-w-0 content-start gap-4">
          {!campaigns.length && !error && <WidgetState kind={loading ? "loading" : "empty"} title={loading ? tr("캠페인을 불러오고 있습니다.", "Loading campaigns.") : tr("등록된 캠페인이 없습니다.", "No campaigns yet.")} description={loading ? undefined : tr("캠페인이 등록되면 작업 흐름과 진행 상황이 여기에 표시됩니다.", "Registered campaigns and their progress will appear here.")} />}
          {legacyDetail}
        </div>
      </div>
    </div>
  </section>
  </PageFrame>;
}
