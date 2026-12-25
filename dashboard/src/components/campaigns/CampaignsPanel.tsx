import { ChevronDown, ChevronLeft, Trash2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router";
import { deleteCampaign, type Campaign } from "../../api/campaigns";
import { ApiRequestError } from "../../api/httpClient";
import { PageFrame } from "../../app/PageFrame";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { useShellFocus } from "../../app/shellFocus";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { Cap, type DotTone } from "../common/KitPrimitives";
import { Modal } from "../common/overlay/Modal";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { WidgetState } from "../common/WidgetState";
import ProjectBoard from "../projects/ProjectBoard";
import ProjectList from "../projects/ProjectList";
import ProjectTaskList from "../projects/ProjectTaskList";
import { WorkspaceSwitcher } from "../projects/WorkspaceSwitcher";
import { progressOf } from "../projects/progress";
import { isWorkspaceId, useProjectScope, workspaceOf } from "../projects/workspaces";
import CampaignDetail from "./CampaignDetail";
import { campaignIssueLabel } from "./campaignModel";
import CampaignNodeDetails, { type CampaignDraft } from "./CampaignNodeDetails";
import CampaignPipeline from "./CampaignPipeline";
import { LEDGER_STATUS_LABELS, legacyEntry, legacyTask, taskCounts, type TaskView } from "./campaignOverviewModel";
import { CAMPAIGN_SCOPE, type Tr } from "./campaignPresentation";
import CampaignRelations from "./CampaignRelations";
import CampaignRelationsEditor from "./CampaignRelationsEditor";
import { campaignLocationQuery, parseCampaignLocation, type CampaignDetailView, type CampaignLocation, type EditScope } from "./relationsEditorModel";
import { currentEditorToken, isOrphanedEditorEntry, useEditorHistory } from "./useEditorHistory";
import { useLegacyCampaigns } from "./useLegacyCampaigns";
import "./campaigns.css";

const STATUS_TONE: Record<Campaign["status"], DotTone> = { active: "info", planned: "neutral", paused: "warn", completed: "ok", cancelled: "neutral" };
const POLL_MS = 60_000;
// Route paths match without regard to a trailing slash or case.
const samePage = (a: string, b: string) => a.replace(/\/+$/, "").toLowerCase() === b.replace(/\/+$/, "").toLowerCase();

export default function CampaignsPanel({ language }: { language: string }) {
  const tr: Tr = useCallback((ko, en) => language === "ko" ? ko : en, [language]);
  const [linked] = useState(() => parseCampaignLocation(window.location.search));
  const legacy = useLegacyCampaigns();
  const { campaigns, live, loading, detailError, refreshedAt, onSaved, onDeleted } = legacy;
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
  const [selectedId, setSelectedId] = useState<string | null>(() => linked?.campaign ?? null);
  const { refresh, refreshCampaign, forget } = legacy;
  const [node, setNode] = useState<string | null>(linked?.node ?? null);
  const [detailView, setDetailView] = useState<CampaignDetailView>(() => linked?.view ?? "overview");
  const [edit, setEdit] = useState<{ campaign: string; scope: EditScope } | null>(() =>
    linked?.edit && !isOrphanedEditorEntry() ? { campaign: linked.campaign, scope: linked.edit } : null,
  );
  const editing = edit?.campaign === selectedId ? edit.scope : null;
  const setEditing = (scope: EditScope | null) => setEdit(scope && selectedId ? { campaign: selectedId, scope } : null);
  const leave = useRef<((proceed: () => void) => void) | null>(null);
  const leaveEditor = (proceed: () => void) => leave.current ? leave.current(proceed) : proceed();
  const campaign = campaigns.find((value) => value.id === selectedId);
  const listReadAt = useRef(0);
  const detailReadAt = useRef(new Map<string, number>());
  const readList = useCallback((quiet: boolean) => {
    listReadAt.current = Date.now();
    void refresh(quiet);
  }, [refresh]);
  const readDetail = useCallback((id: string) => {
    detailReadAt.current.set(id, Date.now());
    void refreshCampaign(id);
  }, [refreshCampaign]);
  useEffect(() => readList(false), [readList]);
  useEffect(() => {
    if (!selectedId && Date.now() - listReadAt.current >= POLL_MS) readList(true);
    return pollWhileVisible(() => { if (selectedId) readDetail(selectedId); else readList(true); }, POLL_MS);
  }, [selectedId, readDetail, readList]);
  const listSettled = refreshedAt !== null || legacy.error !== null;
  const heldInFull = campaign !== undefined && !campaign.nodes_partial;
  useEffect(() => {
    if (!selectedId || !listSettled) return;
    const at = detailReadAt.current.get(selectedId);
    if (heldInFull && (at === undefined || Date.now() - at < POLL_MS)) return;
    readDetail(selectedId);
  }, [selectedId, listSettled, heldInFull, readDetail]);
  const failedDetail = detailError && detailError.id === selectedId ? detailError : null;
  const missing = failedDetail?.notFound === true && !(campaign && editing);
  const goneId = missing && campaign ? campaign.id : null;
  useEffect(() => { if (goneId) forget(goneId); }, [goneId, forget]);
  const error = missing ? null : failedDetail?.message ?? (campaign && selectedId ? null : legacy.error);

  const effectiveView: CampaignDetailView =
    (campaign?.nodes.length === 0 && detailView === "relations")
      ? "overview"
      : detailView;
  const viewField = effectiveView !== "overview" ? { view: effectiveView } : {};
  const place: CampaignLocation | null = selectedId ? { mode: "legacy", campaign: selectedId, node, ...viewField, ...editing ? { edit: editing } : {} } : null;
  const query = place ? campaignLocationQuery(place) : null;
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
      let left = false;
      leaveEditor(() => { left = true; setEditing(null); });
      if (!left) restoreRelationsRef.current();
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
  const routed = useLocation();
  const shownKey = useRef(routed.key);
  const currentPathname = window.location.pathname;
  const currentSearch = window.location.search;
  useEffect(() => {
    if (shownKey.current !== routed.key) return;
    const { pathname, search, hash } = window.location;
    const onEditorEntry = currentEditorToken() !== null;
    if (!samePage(pathname, home) || (!phone && !!editing !== onEditorEntry) || isOrphanedEditorEntry()) return;
    const shown = query ?? (parseCampaignLocation(search) ? "" : search);
    if (search !== shown) window.history.replaceState(window.history.state, "", `${pathname}${shown}${hash}`);
  }, [query, home, editing, phone, currentPathname, currentSearch, routed.key]);

  const navigate = useNavigate();
  useEffect(() => {
    if (shownKey.current === routed.key) return;
    shownKey.current = routed.key;
    const next = parseCampaignLocation(routed.search);
    const apply = () => {
      if (next?.edit && !isOrphanedEditorEntry()) setEdit({ campaign: next.campaign, scope: next.edit });
      else if ((next?.campaign ?? null) !== selectedId) setEdit(null);
      setSelectedId(next?.campaign ?? null);
      setNode(next?.node ?? null);
      setDetailView(next?.view ?? "overview");
    };
    if (editing && next?.campaign !== selectedId) leaveEditor(() => { relationsHistory.releaseEntry(); apply(); });
    else apply();
  });
  const scope = useProjectScope();
  const placedId = useRef<string | null>(null);
  useEffect(() => {
    if (!campaign) { placedId.current = null; return; }
    if (!scope || placedId.current === campaign.id) return;
    placedId.current = campaign.id;
    const own = workspaceOf(campaign);
    if (own !== scope.workspace.id) scope.selectWorkspace(own);
  }, [campaign, scope]);
  const listedKey = useRef<string | null>(null);
  useEffect(() => {
    if (!scope || selectedId || parseCampaignLocation(routed.search)) { listedKey.current = null; return; }
    if (listedKey.current === routed.key) return;
    listedKey.current = routed.key;
    const kept = (routed.state as { workspace?: unknown } | null)?.workspace;
    if (!isWorkspaceId(kept)) navigate({ search: routed.search }, { replace: true, state: { workspace: scope.workspace.id } });
    else if (kept !== scope.workspace.id) scope.selectWorkspace(kept);
  }, [scope, selectedId, routed, navigate]);
  const inScope = campaigns.filter((value) => !scope || workspaceOf(value) === scope.workspace.id);
  const entries = inScope.map((value) => legacyEntry(value, live[value.id], tr));

  const legacyTasks: TaskView[] = campaign ? campaign.nodes.map((value) => ({ ...legacyTask(value, live[campaign.id]?.[value.id]), live: live[campaign.id]?.[value.id], hold: value.post_merge_hold })) : [];
  const openNode = node && campaign?.nodes.find((value) => value.id === node);
  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    const targetId = deleteTarget.id;
    setDeleting(true);
    setDeleteError(null);
    try {
      await deleteCampaign(targetId);
      if (selectedId === targetId) { setSelectedId(null); setNode(null); setEdit(null); }
      onDeleted(targetId);
      setDeleteTarget(null);
      navigate("/projects");
    } catch (cause) {
      if (cause instanceof ApiRequestError && cause.status === 404) {
        if (selectedId === targetId) { setSelectedId(null); setNode(null); setEdit(null); }
        onDeleted(targetId);
        setDeleteTarget(null);
        navigate("/projects");
      } else if (cause instanceof ApiRequestError && cause.status === 409) {
        setDeleteError(tr("진행 중인 프로젝트는 삭제할 수 없어요. 먼저 일시정지하거나 취소한 뒤 다시 시도하세요.", "Active projects cannot be deleted. Pause or cancel it first."));
        readDetail(targetId);
      } else {
        setDeleteError(cause instanceof Error ? cause.message : tr("프로젝트를 삭제하지 못했습니다.", "Could not delete the project."));
      }
    } finally {
      setDeleting(false);
    }
  };
  const counts = taskCounts(legacyTasks);
  const pending = legacyTasks.filter((task) => task.status === "pending").length;
  const summary = [
    tr(`진행 ${counts.running}`, `${counts.running} running`), tr(`대기 ${pending}`, `${pending} waiting`),
    counts.approvals && tr(`승인 대기 ${counts.approvals}`, `${counts.approvals} awaiting approval`), counts.blocked && tr(`막힘 ${counts.blocked}`, `${counts.blocked} blocked`),
    counts.failed && tr(`실패 ${counts.failed}`, `${counts.failed} failed`), tr(`완료 ${counts.done}`, `${counts.done} done`), counts.skipped && tr(`건너뜀 ${counts.skipped}`, `${counts.skipped} skipped`),
  ].filter(Boolean).join(" · ");
  const legacyDetail = campaign && !missing && <CampaignDetail key={`legacy:${campaign.id}`} title={campaign.title} tr={tr}
    view={effectiveView} onViewChange={setDetailView}
    status={{ tone: STATUS_TONE[campaign.status], label: tr(...LEDGER_STATUS_LABELS[campaign.status]) }}
    summary={summary}
    progress={progressOf({ done: counts.done, total: legacyTasks.length, skipped: counts.skipped })}
    actions={<IconButton
      variant="ghost"
      size="sm"
      icon={<Trash2 aria-hidden />}
      data-testid="campaign-delete-trigger"
      disabled={campaign.status === "active"}
      label={campaign.status === "active"
        ? tr("삭제 (먼저 일시정지하거나 취소해 주세요)", "Delete (pause or cancel it first)")
        : tr("삭제", "Delete")}
      onClick={() => leaveEditor(() => { setDeleteError(null); setDeleteTarget(campaign); })}
    />}
    notes={editing && phone ? <p role="status" className="m-0 text-xs text-[var(--fg-muted)]">{tr("선행 작업 편집은 900px 넘는 화면에서 열려요. 여기서는 보기만 해요.", "Dependency editing opens on screens wider than 900px. This one only shows it.")}</p> : null}
    description={campaign.description && <details className="group min-w-0 text-xs text-[var(--fg-muted)]">
      <summary className="flex w-fit cursor-pointer list-none items-center gap-1 rounded-[var(--r-sm)] hover:text-[var(--fg)] pointer-coarse:min-h-11 [&::-webkit-details-marker]:hidden">
        <ChevronDown aria-hidden className="size-3.5 -rotate-90 transition-transform group-open:rotate-0 motion-reduce:transition-none" />{tr("설명", "Description")}
      </summary>
      <p className="campaign-description mt-1 max-w-[72ch] text-[var(--fg-dim)]">{campaign.description}</p>
    </details>}
    overview={(controls) => <ProjectTaskList tasks={legacyTasks} selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    relations={campaign.nodes.length > 0 && <CampaignRelations campaign={campaign} live={live[campaign.id]} selectedId={node} onOpen={setNode} onEdit={phone ? undefined : startEdit} tr={tr} />}
    board={(controls) => <ProjectBoard tasks={legacyTasks} selectedId={node} controls={controls} onOpen={setNode} language={language} tr={tr} />}
    pipeline={<CampaignPipeline campaign={campaign} tasks={legacyTasks} tr={tr} />}
    task={openNode ? { id: openNode.id, label: campaignIssueLabel(openNode), body: <CampaignNodeDetails key={openNode.id} campaign={campaign} node={openNode} live={live[campaign.id]?.[openNode.id]} tr={tr} onSaved={onSaved}
      editing={drafts[`${campaign.id}:${openNode.id}`] ?? null} onDraftChange={(draft, expected) => onDraftChange(`${campaign.id}:${openNode.id}`, draft, expected)} /> } : null}
    onCloseTask={() => setNode(null)} />;

  const legacyError = error && <WidgetState kind={(selectedId ? campaign : campaigns.length) ? "stale" : "error"} title={tr("프로젝트를 갱신하지 못했습니다.", "Could not refresh projects.")} description={error + ((selectedId ? campaign : campaigns.length) ? tr(" · 이전 내용을 표시 중입니다.", " · Showing the previous snapshot.") : "")} action={<Button variant="secondary" size="sm" onClick={() => { if (selectedId && listSettled) readDetail(selectedId); if (!selectedId || !campaign) readList(false); }}>{tr("다시 시도", "Retry")}</Button>} />;
  const fullEditor = editing && !phone && campaign;
  useShellFocus(!!fullEditor);
  if (fullEditor) return <section data-testid="campaigns-page" className={`${CAMPAIGN_SCOPE} h-full min-w-0 text-sm`}>
    <div className="flex h-full min-h-0 flex-col">
      {legacyError}
      <CampaignRelationsEditor key={fullEditor.id} campaign={fullEditor} scope={editing} onScope={setEditing} onExit={closeRelationsEditor} onSaved={onSaved} leave={leave} tr={tr} />
    </div>
  </section>;

  const isKo = language === "ko";
  const deleteModal = deleteTarget && <Modal
    open
    onClose={() => { if (!deleting) { setDeleteTarget(null); setDeleteError(null); } }}
    closeOnBackdrop={!deleting}
    closeOnEsc={!deleting}
    title={tr("프로젝트를 삭제할까요?", "Delete this project?")}
    size="sm"
  >
    <div className={`${CAMPAIGN_SCOPE} grid gap-3 text-sm`} data-testid="campaign-delete-modal">
      <p className="m-0 text-[var(--fg)] [word-break:keep-all]">
        <strong className="font-semibold">{deleteTarget.title}</strong>
        {tr(` (작업 ${deleteTarget.nodes.length}개)의 기록을 영구 삭제해요. 연결된 GitHub 이슈는 그대로 남아요.`, ` (${deleteTarget.nodes.length} tasks) and its history will be permanently deleted. Linked GitHub issues stay intact.`)}
      </p>
      {deleteError && <p role="alert" data-testid="campaign-delete-error" className="m-0 rounded-[var(--r-sm)] bg-[var(--err-soft)] px-3 py-2 text-xs text-[var(--err-fg)]">{deleteError}</p>}
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <Button variant="ghost" size="sm" disabled={deleting} data-testid="campaign-delete-cancel" onClick={() => { setDeleteTarget(null); setDeleteError(null); }}>{tr("취소", "Cancel")}</Button>
        <Button variant="destructive" size="sm" loading={deleting} disabled={deleting} data-testid="campaign-delete-confirm" onClick={() => void confirmDelete()}>{tr("삭제", "Delete")}</Button>
      </div>
    </div>
  </Modal>;

  if (!selectedId) return <PageFrame title={tr("프로젝트", "Projects")} testId="campaigns-page" actions={phone ? <WorkspaceSwitcher isKo={isKo} /> : null}>
    <div className="grid min-w-0 gap-4">
      {legacyError}
      {refreshedAt === null && !error ? <WidgetState kind="loading" title={tr("프로젝트를 불러오고 있어요.", "Loading projects.")} />
        : refreshedAt === null ? null : <ProjectList entries={entries} campaigns={inScope} workspaceName={scope?.workspace.label[isKo ? 0 : 1] ?? "AgentDesk"} loading={loading} onRefresh={() => readList(false)} isKo={isKo} tr={tr} />}
    </div>
  </PageFrame>;

  return <div data-testid="campaigns-page" className="h-full min-w-0 overflow-y-auto bg-[var(--bg)] text-[var(--fg)]">
    <section className={`${CAMPAIGN_SCOPE} min-w-0 px-4 pt-3 pb-8 text-sm sm:px-6 sm:pt-5`}>
      <div className="grid min-w-0 gap-3">
        {phone ? <Link to="/projects" className="flex min-h-11 w-fit items-center gap-1 text-[13px] text-[var(--fg-muted)]"><ChevronLeft size={16} aria-hidden />{tr("프로젝트", "Projects")}</Link> : null}
        {legacyError}
        {!campaign && !error && !missing ? <WidgetState kind="loading" title={tr("프로젝트를 불러오고 있어요.", "Loading the project.")} /> : null}
        {missing ? <div className="grid justify-items-center gap-2 py-16 text-center"><strong className="text-[14.5px]">{tr("이 프로젝트를 찾을 수 없어요.", "This project was not found.")}</strong><Cap><Link to="/projects" className="text-[var(--accent-fg)] underline">{tr("전체 프로젝트 보기", "See all projects")}</Link></Cap></div> : null}
        {legacyDetail}
        {deleteModal}
      </div>
    </section>
  </div>;
}
