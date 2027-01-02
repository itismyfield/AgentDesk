import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { refusalReason } from "../../api/decisions";
import { ApiRequestError, request } from "../../api/httpClient";
import { getPipelineRevision, listPipelineRevisions, savePipeline, type Project, type PipelineOptions } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { useI18n } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { WorkflowCanvas } from "../../kit/pro/workflow-canvas";
import { useReportDraft } from "../../lib/useDraftLeaveGuard";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, KitCard } from "../common/KitPrimitives";
import { onLiveSignal, paced } from "../../lib/liveChanges";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { boardKey, pipelineKey, refreshProject, usePipeline, useProjects } from "./projectQueries";
import type { Tr } from "./projectView";
import { StageChanges, useSavedBy } from "./PipelineHistory";
import { PipelineStageFields } from "./PipelineStageFields";
import { findChoice, newStage, optionsFor, stagesOf, sharedByStage, sharedRequest, stageLinks, boundStageIds, type SharedRequest, type SharedUse, type Definition, type Editable, type Stage } from "./pipelineDefinition";
import { graph } from "./pipelineGraph";
import { Bot } from "lucide-react";

interface Draft {
  base: Editable;
  definition: Definition;
  generated?: PipelineOptions;
  shared?: { request: SharedRequest; uses: SharedUse[]; label: string };
}

function problemsOf(error: unknown, def: Definition) {
  const body = error instanceof ApiRequestError ? error.body as {
    context?: { problems?: { at: string; code: string; detail: string }[] };
  } | undefined : undefined;
  const errors = new Map<string, string>();
  for (const { at, code, detail } of body?.context?.problems ?? []) {
    const stage = def.stages.find(s => at === `stages.${s.id}` || at.startsWith(`stages.${s.id}.`)
      || (s.run?.agent && !s.run.candidates && at.startsWith(`roles.${s.run.agent}[`)));
    const id = stage?.id ?? "";
    const reason = code === "cycle" ? `앞 단계가 서로 물려 시작할 수 없어요. ${detail}` : detail;
    errors.set(id, [errors.get(id), reason].filter(Boolean).join(" · "));
  }
  return errors;
}

export function useNaturalDraft() {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [needsDevice, setNeedsDevice] = useState(false);
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => { active.current?.abort(); active.current = null; }, []);
  const cancel = () => { active.current?.abort(); active.current = null; setPending(false); setError(""); setNeedsDevice(false); };
  const generate = async (body: { workspace_id: string; goal: string; project_id?: string; expected_revision?: number },
    apply: (result: { definition: Definition; options: PipelineOptions; revision: number | null }) => void) => {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setPending(true); setError(""); setNeedsDevice(false);
    try {
      const result = await request("/api/projects/pipeline/draft", {
        method: "POST", body: JSON.stringify(body), timeoutMs: 120_000, maxRetries: 0, suppressErrorToast: true, signal: controller.signal,
      }, { parse: value => value as { definition: Definition; options: PipelineOptions; revision: number | null } });
      if (active.current === controller && !controller.signal.aborted) apply(result);
    } catch (reason) {
      if (active.current === controller) {
        const problems = reason instanceof ApiRequestError && (reason.body as { context?: { problems?: { at: string; detail: string }[] } })?.context?.problems;
        const refusal = refusalReason(reason);
        const connect = !!refusal && NEEDS_DEVICE.has(refusal);
        setNeedsDevice(connect);
        const detail = connect ? "먼저 이 기기를 연결해 주세요." : reason instanceof ApiRequestError ? reason.message : "시간이 지났거나 초안을 받지 못했어요.";
        setError([detail, ...(problems || []).map(p => p.at + ": " + p.detail), "다시 시도할 수 있어요."].filter(Boolean).join(" · "));
      }
    } finally {
      if (active.current === controller) { active.current = null; setPending(false); }
    }
  };
  return { pending, error, needsDevice, generate, cancel };
}

export function DraftError({ ai, tr }: { ai: ReturnType<typeof useNaturalDraft>; tr: Tr }) {
  const [connecting, connect] = useState(false);
  return ai.error ? <div role="alert">
    {ai.error} {ai.needsDevice && <Button onClick={() => connect(true)}>{tr("이 기기 연결", "Connect this device")}</Button>}
    {connecting && <ConnectDeviceDialog tr={tr} followUp={tr("연결한 뒤 다시 시도를 눌러 주세요.", "Press Retry once connected.")} onClose={() => connect(false)} onConnected={() => connect(false)} />}
  </div> : null;
}

const NEEDS_DEVICE = new Set(["user_session_required", "actor_required"]);

export default function PipelineEditor({ project, locked, isKo, tr, report }: { project: Project; locked: boolean; isKo: boolean; tr: Tr; report: (dirty: boolean) => void }) {
  const { id: projectId, stage_counts: counts } = project;
  const client = useQueryClient();
  const query = usePipeline(projectId);
  const sources = useProjects();
  const savedBy = useSavedBy(isKo);
  const ai = useNaturalDraft();
  const [goal, setGoal] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  useReportDraft(draft !== null, report);
  const [connecting, setConnecting] = useState<{ retry: () => void; followUp: string } | null>(null);
  const [selected, select] = useState<string>();
  const [choice, setChoice] = useState<{ base: Editable; group?: SharedUse; revision?: number } | null>(null);
  useEffect(() => {
    if (client.getQueryData<Editable>(pipelineKey(projectId))?.uses?.length) {
      void client.invalidateQueries({ queryKey: pipelineKey(projectId), exact: true });
    }
    const refresh = paced(() => void client.invalidateQueries({ queryKey: pipelineKey(projectId), exact: true }), 2_000);
    const stop = onLiveSignal(signal => {
      if (signal.kind !== "changed" || signal.change.topic !== "project" || signal.change.id === projectId) return;
      const uses = client.getQueryData<Editable>(pipelineKey(projectId))?.uses;
      if (uses?.some(group => group.project === signal.change.id)) {
        refresh.request();
      }
    });
    return () => { stop(); refresh.cancel(); };
  }, [client, projectId]);
  const [notice, setNotice] = useState<{ bad: boolean; text: string; problems?: Map<string, string> } | null>(null);

  const showLatest = () => Promise.all([
    client.invalidateQueries({ queryKey: pipelineKey(projectId) }),
    refreshProject(client, projectId),
    client.invalidateQueries({ queryKey: boardKey(projectId) }),
  ]);

  const connectFor = (error: unknown, followUp: string, retry: () => void) => {
    const reason = refusalReason(error);
    if (!reason || !NEEDS_DEVICE.has(reason)) return false;
    setConnecting({ followUp, retry });
    return true;
  };

  const save = useMutation({
    retry: false, networkMode: "always",
    mutationFn: async ({ base, definition, generated, shared }: Draft) => {
      const body = {
        ...(shared?.request ?? { definition }),
        expected_revision: base.revision,
        reason: tr("대시보드에서 파이프라인 변경", "Pipeline edited in the dashboard"),
      };
      if (generated) await savePipeline(projectId, { ...body, dry_run: true });
      return savePipeline(projectId, body);
    },
    onSuccess: async (saved) => {
      if (saved.definition && saved.uses) {
        client.setQueryData<Editable>(pipelineKey(projectId), current => current && current.revision <= saved.revision
          ? { ...current, definition: saved.definition, uses: saved.uses, revision: saved.revision, updates: [] }
          : current);
      }
      await showLatest();
      setDraft(null);
      setNotice({
        bad: false,
        text: saved.old_definition_items > 0
          ? tr(`저장했어요. 이미 진행 중인 일감 ${saved.old_definition_items}개는 이전 정의를 그대로 따라요.`, `Saved. ${saved.old_definition_items} items already under way keep the earlier definition.`)
          : tr("저장했어요.", "Saved."),
      });
    },
    onError: async (error, tried) => {
      if (connectFor(error, tr("누르면 바꾼 단계가 이어서 저장돼요.", "Your stage changes are saved right after that."), () => save.mutate(tried))) return;
      const reason = refusalReason(error);
      if (reason === "pipeline_revision_conflict") {
        await showLatest();
        setNotice({ bad: true, text: tr("다른 곳에서 먼저 바꿔 저장하지 않았어요. 초안은 그대로예요.", "Someone saved first. Your draft is still here.") });
        return;
      }
      const problems = problemsOf(error, tried.definition);
      const first = [...problems.keys()].find(Boolean);
      if (first) focusStage(first);
      setNotice({ bad: true, text: reason?.startsWith("shared_stage_") && error instanceof ApiRequestError
        ? error.message : tr("저장하지 못했어요.", "Could not save."), problems });
    },
  });

  const preview = useMutation({
    retry: false, networkMode: "always",
    mutationFn: async ({ base, request, label }: { base: Editable; request: SharedRequest; label: string }) => {
      const result = await savePipeline(projectId, { ...request, expected_revision: base.revision, dry_run: true,
        reason: tr("단계 묶음 미리 보기", "Preview shared stages") });
      if (!result.dry_run || result.revision !== base.revision || !result.definition || !Array.isArray(result.uses)) {
        throw new Error(tr("펼친 단계 묶음을 확인하지 못했어요.", "Could not read the expanded bundle."));
      }
      return { base, definition: result.definition as Definition, shared: { request, uses: result.uses, label } };
    },
    onSuccess: result => { setChoice(null); setNotice(null); setDraft(result); select(undefined); },
    onError: (error, tried) => {
      if (connectFor(error, tr("누르면 단계 묶음 미리 보기가 이어서 열려요.", "The shared stage preview opens right after that."), () => preview.mutate(tried))) return;
      const reason = error instanceof ApiRequestError ? error.message : String(error);
      setNotice({ bad: true, text: reason, problems: problemsOf(error, (query.data?.definition ?? { stages: [] }) as Definition) });
      if (refusalReason(error) === "pipeline_revision_conflict") void showLatest();
    },
  });

  const failure = query.isError ? (
    <SectionErrorRetry message={tr("파이프라인을 불러오지 못했어요.", "Could not load the pipeline.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
  ) : null;
  if (!query.data) return failure ?? <KitCard><CardSkeleton label={tr("파이프라인을 불러오는 중", "Loading the pipeline")} /></KitCard>;

  const shown = draft?.base ?? choice?.base ?? query.data;
  const base = shown.definition as Definition;
  const visible = (id: string) => !sources.isError && !sources.isStale && sources.data?.some(p => p.id === id && (!p.private || p.owner.id === project.owner.id));
  const hiddenGroup = (group: SharedUse) => !!group.project && !!query.data.uses?.some(current => current.name === group.name && !current.project);
  const denied = !!draft?.shared?.request.definition.stages.some(stage =>
    "use" in stage && (!stage.use.project || !visible(stage.use.project) || hiddenGroup(stage.use)));
  const sourceBlocked = !!choice?.group && hiddenGroup(choice.group);
  const def = denied ? base : draft?.definition ?? base;
  const changed = shown.revision !== query.data.revision;
  const latest = changed && stagesOf(query.data);
  const blocked = denied || sourceBlocked || locked || query.isError || query.isStale || query.isFetching || changed
    || project.controls?.edit_denied !== null || shown.revision !== project.pipeline_revision || project.status === "archived";
  const options = draft?.generated ?? shown.options;
  if (!stagesOf(shown)) return <Cap>{tr("이 정의에서 단계를 읽지 못했어요.", "The stages of this definition could not be read.")}</Cap>;
  if (!options) return <Cap>{tr("작업 공간의 선택 목록을 불러올 수 없어요.", "Workspace options are unavailable.")}</Cap>;

  const focusStage = (id: string) => {
    select(id);
    requestAnimationFrame(() => document.querySelector(`[data-stage-id="${CSS.escape(id)}"]`)?.scrollIntoView?.({ block: "center" }));
  };
  const busy = save.isPending || ai.pending || preview.isPending;
  const uses = (!denied ? draft?.shared?.uses : undefined) ?? (shown.revision === query.data.revision ? query.data.uses : shown.uses) ?? [];
  const visibleUses = uses.map(group => hiddenGroup(group) ? { ...group, project: undefined } : group);
  const manageBlocked = busy || blocked || !!draft || !!choice;
  const begin = (request: SharedRequest, label: string) => {
    if (!busy && !blocked && !draft) { setNotice(null); preview.mutate({ base: shown, request, label }); }
  };
  const edit = (definition: Definition) => {
    if (busy || draft?.shared || choice) return;
    setNotice(null);
    setDraft(draft?.generated ? { ...draft, definition } : JSON.stringify(definition) === JSON.stringify(base) ? null : { base: shown, definition });
  };
  const errors = (denied || sourceBlocked ? undefined : notice?.problems) ?? new Map<string, string>();
  const unnamed = def.stages.some(s => !s.name.trim());
  const incomplete = def.stages.some(s => s.pass?.some(g => g.value == null));
  return (
    <section data-testid="pipeline-editor" aria-label={tr("파이프라인", "Pipeline")} className="grid min-w-0 gap-3">
      {failure}
      <div className="sticky top-0 z-10 flex min-w-0 flex-wrap items-center gap-2 bg-[var(--bg)] py-2">
        <Button disabled={blocked || busy || !draft || unnamed || incomplete} loading={busy} onClick={() => { if (draft) save.mutate(draft); }}>{tr("저장", "Save")}</Button>
        <Button variant="secondary" disabled={(!draft && !ai.pending && !choice) || save.isPending || preview.isPending} onClick={() => { ai.cancel(); setDraft(null); setChoice(null); setNotice(null); }}>{ai.pending || draft?.generated ? tr("버리기", "Discard") : tr("초안 버리기", "Discard draft")}</Button>
        <Cap>{tr(`${shown.revision}번째 정의`, `Revision ${shown.revision}`)} · {savedBy(shown, formatRelativeTime(Date.parse(shown.created_at), isKo))}</Cap>
        <Cap>{tr("아래 점을 다른 상자로 끌어 이어요. 점선은 실패할 때 돌아갈 길이에요.", "Drag the bottom dot to another step. Dashed lines show where failures go.")}</Cap>
        {draft && blocked && !changed && <Cap>{tr("서버에서 편집 가능 여부를 확인할 때까지 초안만 유지해요.", "Your draft stays here until the server confirms you can edit.")}</Cap>}
        {unnamed || incomplete ? <p role="alert" className="m-0 text-[13px] text-[var(--err-fg)]">{unnamed ? tr("단계 이름을 적어 주세요.", "Name every stage.") : tr("합격 기준을 적어 주세요.", "Fill in the pass criteria.")}</p> : null}
        {notice && !denied && !sourceBlocked && <div role={notice.bad ? "alert" : "status"} className="text-[13px] leading-5" style={{ color: notice.bad ? "var(--err-fg)" : "var(--fg-dim)" }}>
          {notice.text} {errors.get("")}
        </div>}
      </div>
      <div className="grid gap-2">
        <TextArea label={tr("원하는 파이프라인을 한 문장으로 설명해 주세요", "Describe the pipeline in one sentence")} name="pipeline_goal"
          minRows={2} value={goal} disabled={!!draft || busy || !!choice} onChange={e => setGoal(e.target.value)} />
        <Button disabled={blocked || !!draft || busy || !!choice || !goal.trim()} onClick={() => {
          const base = query.data!;
          void ai.generate({ workspace_id: project.workspace_id, goal: goal.trim(), project_id: projectId, expected_revision: base.revision }, result => {
            if (result.revision !== base.revision) throw new ApiRequestError("다른 곳에서 정의를 바꿨어요. 최신 정의를 확인해 주세요.", { status: 409 });
            setDraft({ base, definition: result.definition, generated: result.options }); setNotice(null); select(undefined);
          });
        }} loading={ai.pending}>{ai.error ? tr("다시 시도", "Retry") : tr("초안 만들기", "Make draft")}</Button>
        <DraftError ai={ai} tr={tr} />
      </div>
      <div className="grid gap-2">
        <Button variant="secondary" disabled={manageBlocked} onClick={() => setChoice({ base: shown })}>{tr("단계 묶음 가져오기", "Import stage bundle")}</Button>
        {visibleUses.map(group => {
          const newer = group.project ? query.data.updates?.find(update => update.name === group.name)?.revision : undefined;
          return <KitCard key={group.name} pad="md" className="grid gap-2">
            <div>{group.name} · {group.project || tr("비공개 원본", "Private source")} · {tr(`${group.revision}번째 정의`, `Revision ${group.revision}`)}</div>
            <div className="flex flex-wrap gap-2">
              {!!newer && <Button variant="secondary" disabled={manageBlocked} onClick={() => setChoice({ base: shown, group, revision: newer })}>
                {tr(`새 판으로 올리기 (${newer})`, `Upgrade to revision ${newer}`)}
              </Button>}
              {group.project && <Button variant="secondary" disabled={manageBlocked} onClick={() => setChoice({ base: shown, group, revision: group.revision })}>{tr("이을 단계 바꾸기", "Change bound stages")}</Button>}
              <Button variant="secondary" disabled={manageBlocked} onClick={() => begin({ definition: def, detach: [group.name] }, tr(`${group.name} 떼어 내기`, `Detach ${group.name}`))}>{tr("떼어 내기", "Detach")}</Button>
            </div>
          </KitCard>;
        })}
        {choice && <SharedStageForm project={project} def={def} uses={visibleUses} choice={choice} tr={tr} busy={busy} blocked={blocked} sourceBlocked={sourceBlocked}
          cancel={() => { setChoice(null); setNotice(null); }}
          preview={(group) => begin(sharedRequest(def, group, choice.group), tr(`${group.name} · ${group.revision}번째 정의`, `${group.name} · revision ${group.revision}`))} />}
      </div>
      {denied && <p role="alert">{tr("원본을 더는 볼 수 없어요. 초안은 그대로이며 저장할 수 없어요.", "The source is no longer visible. Your draft is kept, but cannot be saved.")}</p>}
      {draft?.shared && !denied && <Cap>{tr("미리 본 변경을 저장하면 적용돼요.", "Save to apply these previewed changes.")} · {draft.shared.label}</Cap>}
      {draft?.shared && !denied && base.stages.map(s => s.id).join(" ") !== def.stages.map(s => s.id).join(" ") &&
        <KitCard as="section" aria-label={tr("단계 차례 변경", "Stage order changes")} pad="md">
          <Cap>{tr("단계 차례 변경", "Stage order changes")}</Cap>
          <dl className="grid gap-2 sm:grid-cols-2">
            <div><dt>{tr("변경 전", "Before")}</dt><dd>{base.stages.map(s => `${s.name} (${s.id})`).join(" → ")}</dd></div>
            <div><dt>{tr("변경 후", "After")}</dt><dd>{def.stages.map(s => `${s.name} (${s.id})`).join(" → ")}</dd></div>
          </dl>
        </KitCard>}
      {!denied && (draft?.generated || draft?.shared) && <StageChanges earlier={base.stages} stages={def.stages} earlierRoles={base.roles} roles={def.roles} full tr={tr} />}
      {latest ? <div className="grid min-w-0 gap-2">
        <Cap>{tr(`서버는 ${query.data.revision}번째 정의예요. 초안을 버리면 새 정의가 열려요.`, `The server is on revision ${query.data.revision}. Discard your draft to open it.`)}</Cap>
        <StageChanges earlier={base.stages} stages={latest} tr={tr} />
      </div> : null}
      <PipelineDraftCanvas def={def} options={options} counts={counts} errors={errors} selected={selected}
        select={select} focusStage={focusStage} edit={edit} busy={busy || !!draft?.shared || !!choice} creating={!!draft?.generated} uses={visibleUses} displayLanguage={isKo ? "ko" : "en"} />
      {connecting ? (
        <ConnectDeviceDialog
          tr={tr}
          followUp={connecting.followUp}
          onClose={() => setConnecting(null)}
          onConnected={() => { setConnecting(null); if (!blocked) connecting.retry(); }}
        />
      ) : null}
    </section>
  );
}

export function PipelineDraftCanvas({ def, options: offered, counts = [], errors = new Map(), selected, select, focusStage, edit, busy, creating = false, uses = [], displayLanguage }: {
  def: Definition; options: PipelineOptions; counts?: Project["stage_counts"]; errors?: Map<string, string>;
  selected?: string; select: (id?: string) => void; focusStage: (id: string) => void;
  edit: (definition: Definition) => void; busy: boolean; creating?: boolean; uses?: SharedUse[]; displayLanguage?: ReturnType<typeof useI18n>["language"];
}) {
  const options = optionsFor(def, offered);
  const roster = useWorkspaceAgents() ?? [];
  const locale = useI18n();
  const language = displayLanguage ?? locale.language;
  const [expanded, expand] = useState<Set<string>>(new Set());
  const linked = sharedByStage(uses);
  const linkedStages = new Set(linked.keys());
  const { rows, before, palette, groups } = graph(def, options, counts, errors, roster, language, uses, expanded);
  const replace = (next: Stage) => {
    if (!busy && !linkedStages.has(next.id)) edit({ ...def, stages: def.stages.map(s => s.id === next.id ? next : s) });
  };
  const connect = (from: string, to: string) => {
    const stage = def.stages.find(s => s.id === to);
    if (busy || groups.has(from) || groups.has(to) || linkedStages.has(to) || !stage || from === to || stage.needs?.includes(from) || stage.judges === from || (stage.needs?.length ?? 0) >= 10) return;
    replace({ ...stage, needs: [...stage.needs ?? [], from] });
    focusStage(to);
  };
  const add = (id: string, parent?: string) => {
    const action = findChoice(options.actions, id);
    if (busy || (parent && groups.has(parent)) || !action || def.stages.length >= 30) return;
    const next = newStage(def.stages, action, parent);
    if (creating && !id) {
      const role = options.roles[0];
      if (!role) return;
      next.run = { agent: role.value, brief: "" };
      next.outputs = { result: "data" };
    }
    edit({ ...def, stages: [...def.stages, next] });
    focusStage(next.id);
  };
  const agent = creating && options.roles.length && findChoice(options.actions, "");
  const choices = agent ? [{ id: "", name: agent.label, description: agent.description, icon: <Bot /> }, ...palette] : palette;
  const stage = def.stages.find(s => s.id === selected);
  const selectedGroup = selected !== undefined ? linked.get(selected) : undefined;
  const onSelect = (id?: string) => {
    const group = id ? groups.get(id) : undefined;
    if (group) { expand(old => new Set([...old, group.name])); select(undefined); }
    else select(id);
  };
  return <div className="min-w-0 [&_[data-stage-id^='$shared:']_[data-out]]:hidden"><WorkflowCanvas rows={rows} selected={selected} onSelect={onSelect} onConnect={connect} onAdd={add}
    palette={def.stages.length < 30 ? choices : []} disabled={busy}>
    {stage && <fieldset disabled={busy} className="grid min-w-0 grid-cols-1 gap-4 border-none p-0">
      {selectedGroup && expanded.has(selectedGroup.name) && <Button variant="secondary" onClick={() => {
        expand(old => new Set([...old].filter(name => name !== selectedGroup.name))); select(undefined);
      }}>{selectedGroup.name} {language === "en" ? "Collapse" : "접기"}</Button>}
      <PipelineStageFields readonlyStage={!!selectedGroup} linkedStages={linkedStages} def={def} s={stage} options={options} before={before} connect={connect} edit={next => { if (!selectedGroup && !busy) edit(next); }} replace={replace} creating={creating} roster={roster} language={language} />
    </fieldset>}
  </WorkflowCanvas></div>;
}

function SharedStageForm({ project, def, uses, choice, tr, busy, blocked, sourceBlocked, cancel, preview }: {
  project: Project; def: Definition; uses: SharedUse[]; choice: { group?: SharedUse; revision?: number }; tr: Tr; busy: boolean; blocked: boolean; sourceBlocked: boolean;
  cancel: () => void; preview: (group: SharedUse) => void;
}) {
  const projects = useProjects();
  const candidates = (projects.data ?? []).filter(p => p.id !== project.id && (!p.private || p.owner.id === project.owner.id) && (!sourceBlocked || p.id !== choice.group?.project));
  const [source, setSource] = useState(choice.group?.project ?? "");
  const [revision, setRevision] = useState(choice.revision ?? 0);
  const [name, setName] = useState(choice.group?.name ?? "");
  const [picked, pick] = useState(choice.group?.stages ?? []);
  const [bind, setBind] = useState(choice.group?.bind ?? {});
  const allowed = !projects.isError && !projects.isStale && candidates.some(p => p.id === source);
  const revisions = useQuery({ queryKey: ["shared-source", source, "revisions"], enabled: allowed,
    queryFn: ({ signal }) => listPipelineRevisions(source, signal), retry: false });
  const origin = useQuery({ queryKey: ["shared-source", source, revision], enabled: allowed && revision > 0,
    queryFn: ({ signal }) => getPipelineRevision(source, revision, signal), retry: false });
  const sourceStages = allowed && origin.data ? stagesOf(origin.data) ?? [] : [];
  const nested = sharedByStage(origin.data?.uses ?? []);
  const chosen = choice.group ? picked.flatMap(id => sourceStages.find(stage => stage.id === id) ?? []) : sourceStages.filter(stage => picked.includes(stage.id));
  const selected = chosen.filter(stage => !nested.has(stage.id));
  const selectedIds = new Set(selected.map(stage => stage.id));
  const removed = new Set(choice.group ? boundStageIds(choice.group) : []);
  const targets = def.stages.filter(stage => !removed.has(stage.id));
  const outside = [...new Set(selected.flatMap(stageLinks))].filter(id => !selectedIds.has(id));
  const valid = !!name.trim() && !uses.some(group => group.name === name.trim() && group.name !== choice.group?.name)
    && selected.length > 0 && selected.length === picked.length && outside.every(id => targets.some(s => s.id === bind[id]));
  const setBinding = (id: string, value: string) => setBind(old => ({ ...old, [id]: value }));
  const field = "block w-full min-w-0 rounded-md border border-[var(--line)] bg-[var(--bg)] p-2 text-inherit";
  return <KitCard as="section" aria-label={tr("단계 묶음 선택", "Choose shared stages")} pad="md" className="grid gap-3">
    <fieldset disabled={busy} className="grid min-w-0 gap-3 border-none p-0">
      <label>{tr("원본 프로젝트", "Source project")}
        <select className={field} aria-label={tr("원본 프로젝트", "Source project")} value={source} disabled={!!choice.group}
          onChange={e => {
            const project = candidates.find(p => p.id === e.target.value);
            setSource(e.target.value); setRevision(project?.pipeline_revision ?? 0); pick([]); setBind({});
          }}>
          <option value="">{tr("프로젝트 선택", "Choose project")}</option>
          {candidates.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
      </label>
      {allowed && <label>{tr("원본 판", "Source revision")}
        <select className={field} aria-label={tr("원본 판", "Source revision")} value={revision} onChange={e => setRevision(Number(e.target.value))}>
          {!revisions.data?.some(p => p.revision === revision) && !!revision && <option value={revision}>{revision}</option>}
          {revisions.data?.map(p => <option key={p.revision} value={p.revision}>{p.revision}</option>)}
        </select></label>}
      <label>{tr("묶음 이름", "Bundle name")}
        <input className={field} aria-label={tr("묶음 이름", "Bundle name")} value={name} readOnly={!!choice.group} onChange={e => setName(e.target.value)} />
      </label>
      {(!allowed && !!source || origin.isError || revisions.isError) && <p role="alert">{tr("원본 판을 확인하지 못했어요.", "Could not load the source revision.")}</p>}
      {sourceStages.map(stage => <label key={stage.id}>
        <input type="checkbox" checked={picked.includes(stage.id)} disabled={nested.has(stage.id) && !picked.includes(stage.id)}
          onChange={e => pick(old => e.target.checked ? [...old, stage.id] : old.filter(id => id !== stage.id))} />
        {stage.name} · {stage.id}{nested.has(stage.id) && tr(" (가져온 단계)", " (Imported stage)")}
      </label>)}
      {picked.filter(id => allowed && !sourceStages.some(stage => stage.id === id) && !!origin.data).map(id => <label key={id}>
        <input type="checkbox" checked onChange={() => pick(old => old.filter(item => item !== id))} />{id} · {tr("새 판에 없는 단계", "Missing in this revision")}
      </label>)}
      {selected.map(stage => <label key={stage.id}>{tr(`${stage.id} 단계 이름 바꾸기 (선택)`, `Rename ${stage.id} (optional)`)}
        <input className={field} aria-label={`bind ${stage.id}`} value={bind[stage.id] ?? ""} placeholder={stage.id} onChange={e => setBinding(stage.id, e.target.value)} />
      </label>)}
      {outside.map(id => <label key={id}>{tr(`${id}에 이을 단계`, `Bind ${id}`)}
        <select className={field} aria-label={`bind ${id}`} value={bind[id] ?? ""} onChange={e => setBinding(id, e.target.value)}>
          <option value="">{tr("단계 선택", "Choose stage")}</option>
          {targets.map(stage => <option key={stage.id} value={stage.id}>{stage.name} · {stage.id}</option>)}
        </select>
      </label>)}
    </fieldset>
    <div className="flex flex-wrap gap-2">
      <Button disabled={busy || blocked || !allowed || !origin.isSuccess || !valid || revisions.isError} onClick={() => {
        const keys = [...selectedIds, ...outside];
        const mapping = Object.fromEntries(keys.filter(id => bind[id]?.trim()).map(id => [id, bind[id].trim()]));
        preview({ project: source, revision, name: name.trim(), stages: selected.map(stage => stage.id), bind: mapping });
      }}>{tr("미리 보기", "Preview")}</Button>
      <Button variant="secondary" disabled={busy} onClick={cancel}>{tr("취소", "Cancel")}</Button>
    </div>
  </KitCard>;
}
