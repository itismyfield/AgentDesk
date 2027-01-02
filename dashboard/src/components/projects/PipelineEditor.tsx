import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { refusalReason } from "../../api/decisions";
import { ApiRequestError, request } from "../../api/httpClient";
import { savePipeline, type Project, type PipelineOptions } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { useI18n } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { WorkflowCanvas } from "../../kit/pro/workflow-canvas";
import { useReportDraft } from "../../lib/useDraftLeaveGuard";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, KitCard } from "../common/KitPrimitives";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { boardKey, pipelineKey, refreshProject, usePipeline } from "./projectQueries";
import type { Tr } from "./projectView";
import { StageChanges, useSavedBy } from "./PipelineHistory";
import { PipelineStageFields } from "./PipelineStageFields";
import { findChoice, newStage, optionsFor, stagesOf, type Definition, type Editable, type Stage } from "./pipelineDefinition";
import { graph } from "./pipelineGraph";
import { Bot } from "lucide-react";

interface Draft {
  base: Editable;
  definition: Definition;
  generated?: PipelineOptions;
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
  const savedBy = useSavedBy(isKo);
  const ai = useNaturalDraft();
  const [goal, setGoal] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  useReportDraft(draft !== null, report);
  const [connecting, setConnecting] = useState<Draft | null>(null);
  const [selected, select] = useState<string>();
  const [notice, setNotice] = useState<{ bad: boolean; text: string; problems?: Map<string, string> } | null>(null);

  const showLatest = () => Promise.all([
    client.invalidateQueries({ queryKey: pipelineKey(projectId) }),
    refreshProject(client, projectId),
    client.invalidateQueries({ queryKey: boardKey(projectId) }),
  ]);

  const save = useMutation({
    retry: false, networkMode: "always",
    mutationFn: async ({ base, definition, generated }: Draft) => {
      const body = {
        definition,
        expected_revision: base.revision,
        reason: tr("대시보드에서 파이프라인 변경", "Pipeline edited in the dashboard"),
      };
      if (generated) await savePipeline(projectId, { ...body, dry_run: true });
      return savePipeline(projectId, body);
    },
    onSuccess: async (saved) => {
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
      const reason = refusalReason(error);
      if (reason && NEEDS_DEVICE.has(reason)) {
        setConnecting(tried);
        return;
      }
      if (reason === "pipeline_revision_conflict") {
        await showLatest();
        setNotice({ bad: true, text: tr("다른 곳에서 먼저 바꿔 저장하지 않았어요. 초안은 그대로예요.", "Someone saved first. Your draft is still here.") });
        return;
      }
      const problems = problemsOf(error, tried.definition);
      const first = [...problems.keys()].find(Boolean);
      if (first) focusStage(first);
      setNotice({ bad: true, text: tr("저장하지 못했어요.", "Could not save."), problems });
    },
  });

  const failure = query.isError ? (
    <SectionErrorRetry message={tr("파이프라인을 불러오지 못했어요.", "Could not load the pipeline.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
  ) : null;
  if (!query.data) return failure ?? <KitCard><CardSkeleton label={tr("파이프라인을 불러오는 중", "Loading the pipeline")} /></KitCard>;

  const shown = draft?.base ?? query.data;
  const base = shown.definition as Definition;
  const def = draft?.definition ?? base;
  const changed = shown.revision !== query.data.revision;
  const latest = changed && stagesOf(query.data);
  const blocked = locked || query.isError || query.isStale || query.isFetching || changed
    || project.controls?.edit_denied !== null || shown.revision !== project.pipeline_revision || project.status === "archived";
  const options = draft?.generated ?? shown.options;
  if (!stagesOf(shown)) return <Cap>{tr("이 정의에서 단계를 읽지 못했어요.", "The stages of this definition could not be read.")}</Cap>;
  if (!options) return <Cap>{tr("작업 공간의 선택 목록을 불러올 수 없어요.", "Workspace options are unavailable.")}</Cap>;

  const focusStage = (id: string) => {
    select(id);
    requestAnimationFrame(() => document.querySelector(`[data-stage-id="${CSS.escape(id)}"]`)?.scrollIntoView?.({ block: "center" }));
  };
  const busy = save.isPending || ai.pending;
  const edit = (definition: Definition) => {
    if (busy) return;
    setNotice(null);
    setDraft(draft?.generated ? { ...draft, definition } : JSON.stringify(definition) === JSON.stringify(base) ? null : { base: shown, definition });
  };
  const errors = notice?.problems ?? new Map<string, string>();
  const unnamed = def.stages.some(s => !s.name.trim());
  const incomplete = def.stages.some(s => s.pass?.some(g => g.value == null));
  return (
    <section data-testid="pipeline-editor" aria-label={tr("파이프라인", "Pipeline")} className="grid min-w-0 gap-3">
      {failure}
      <div className="sticky top-0 z-10 flex min-w-0 flex-wrap items-center gap-2 bg-[var(--bg)] py-2">
        <Button disabled={blocked || busy || !draft || unnamed || incomplete} loading={busy} onClick={() => { if (draft) save.mutate(draft); }}>{tr("저장", "Save")}</Button>
        <Button variant="secondary" disabled={(!draft && !ai.pending) || save.isPending} onClick={() => { ai.cancel(); setDraft(null); setNotice(null); }}>{ai.pending || draft?.generated ? tr("버리기", "Discard") : tr("초안 버리기", "Discard draft")}</Button>
        <Cap>{tr(`${shown.revision}번째 정의`, `Revision ${shown.revision}`)} · {savedBy(shown, formatRelativeTime(Date.parse(shown.created_at), isKo))}</Cap>
        <Cap>{tr("아래 점을 다른 상자로 끌어 이어요. 점선은 실패할 때 돌아갈 길이에요.", "Drag the bottom dot to another step. Dashed lines show where failures go.")}</Cap>
        {draft && blocked && !changed && <Cap>{tr("서버에서 편집 가능 여부를 확인할 때까지 초안만 유지해요.", "Your draft stays here until the server confirms you can edit.")}</Cap>}
        {unnamed || incomplete ? <p role="alert" className="m-0 text-[13px] text-[var(--err-fg)]">{unnamed ? tr("단계 이름을 적어 주세요.", "Name every stage.") : tr("합격 기준을 적어 주세요.", "Fill in the pass criteria.")}</p> : null}
        {notice && <div role={notice.bad ? "alert" : "status"} className="text-[13px] leading-5" style={{ color: notice.bad ? "var(--err-fg)" : "var(--fg-dim)" }}>
          {notice.text} {errors.get("")}
        </div>}
      </div>
      <div className="grid gap-2">
        <TextArea label={tr("원하는 파이프라인을 한 문장으로 설명해 주세요", "Describe the pipeline in one sentence")} name="pipeline_goal"
          minRows={2} value={goal} disabled={!!draft || busy} onChange={e => setGoal(e.target.value)} />
        <Button disabled={blocked || !!draft || busy || !goal.trim()} onClick={() => {
          const base = query.data!;
          void ai.generate({ workspace_id: project.workspace_id, goal: goal.trim(), project_id: projectId, expected_revision: base.revision }, result => {
            if (result.revision !== base.revision) throw new ApiRequestError("다른 곳에서 정의를 바꿨어요. 최신 정의를 확인해 주세요.", { status: 409 });
            setDraft({ base, definition: result.definition, generated: result.options }); setNotice(null); select(undefined);
          });
        }} loading={ai.pending}>{ai.error ? tr("다시 시도", "Retry") : tr("초안 만들기", "Make draft")}</Button>
        <DraftError ai={ai} tr={tr} />
      </div>
      {draft?.generated && <StageChanges earlier={base.stages} stages={def.stages} earlierRoles={base.roles} roles={def.roles} full tr={tr} />}
      {latest ? <div className="grid min-w-0 gap-2">
        <Cap>{tr(`서버는 ${query.data.revision}번째 정의예요. 초안을 버리면 새 정의가 열려요.`, `The server is on revision ${query.data.revision}. Discard your draft to open it.`)}</Cap>
        <StageChanges earlier={base.stages} stages={latest} tr={tr} />
      </div> : null}
      <PipelineDraftCanvas def={def} options={options} counts={counts} errors={errors} selected={selected}
        select={select} focusStage={focusStage} edit={edit} busy={busy} creating={!!draft?.generated} />
      {connecting ? (
        <ConnectDeviceDialog
          tr={tr}
          followUp={tr("누르면 바꾼 단계가 이어서 저장돼요.", "Your stage changes are saved right after that.")}
          onClose={() => setConnecting(null)}
          onConnected={() => { setConnecting(null); if (!blocked) save.mutate(connecting); }}
        />
      ) : null}
    </section>
  );
}

export function PipelineDraftCanvas({ def, options: offered, counts = [], errors = new Map(), selected, select, focusStage, edit, busy, creating = false }: {
  def: Definition; options: PipelineOptions; counts?: Project["stage_counts"]; errors?: Map<string, string>;
  selected?: string; select: (id?: string) => void; focusStage: (id: string) => void;
  edit: (definition: Definition) => void; busy: boolean; creating?: boolean;
}) {
  const options = optionsFor(def, offered);
  const roster = useWorkspaceAgents() ?? [];
  const { language } = useI18n();
  const replace = (next: Stage) => edit({ ...def, stages: def.stages.map(s => s.id === next.id ? next : s) });
  const connect = (from: string, to: string) => {
    const stage = def.stages.find(s => s.id === to);
    if (!stage || from === to || stage.needs?.includes(from) || stage.judges === from || (stage.needs?.length ?? 0) >= 10) return;
    replace({ ...stage, needs: [...stage.needs ?? [], from] });
    focusStage(to);
  };
  const add = (id: string, parent?: string) => {
    const action = findChoice(options.actions, id);
    if (!action || def.stages.length >= 30) return;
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
  const { rows, before, palette } = graph(def, options, counts, errors, roster, language);
  const agent = creating && options.roles.length && findChoice(options.actions, "");
  const choices = agent ? [{ id: "", name: agent.label, description: agent.description, icon: <Bot /> }, ...palette] : palette;
  const stage = def.stages.find(s => s.id === selected);
  return <WorkflowCanvas rows={rows} selected={selected} onSelect={select} onConnect={connect} onAdd={add}
    palette={def.stages.length < 30 ? choices : []} disabled={busy}>
    {stage && <fieldset disabled={busy} className="grid min-w-0 grid-cols-1 gap-4 border-none p-0">
      <PipelineStageFields def={def} s={stage} options={options} before={before} connect={connect} edit={edit} replace={replace} creating={creating} roster={roster} language={language} />
    </fieldset>}
  </WorkflowCanvas>;
}
