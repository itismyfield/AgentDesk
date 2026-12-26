import { useMutation, useQueryClient } from "@tanstack/react-query";
import { ArrowDown, ArrowUp } from "lucide-react";
import { useState } from "react";
import { refusalReason } from "../../api/decisions";
import { ApiRequestError } from "../../api/httpClient";
import { savePipeline, type Pipeline } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, KitCard } from "../common/KitPrimitives";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { boardKey, pipelineKey, refreshProject, usePipeline } from "./projectQueries";
import type { Tr } from "./projectView";

type Stage = Record<string, unknown> & { id: string; name: string };

interface Draft {
  base: Pipeline;
  stages: Stage[];
}

const isStage = (value: unknown): value is Stage => typeof value === "object" && value !== null
  && typeof (value as Stage).id === "string" && typeof (value as Stage).name === "string";

export function stagesOf(pipeline: Pipeline): Stage[] | null {
  const stages = (pipeline.definition as { stages?: unknown } | undefined)?.stages;
  return Array.isArray(stages) && stages.every(isStage) ? stages : null;
}

export function useSavedBy(isKo: boolean) {
  const roster = useWorkspaceAgents();
  return ({ actor }: Pipeline, at: string) => {
    const agent = roster?.find(({ id }) => id === actor);
    return [agent && localeName(isKo ? "ko" : "en", agent), at].filter(Boolean).join(" · ");
  };
}

function problemsOf(error: unknown): string[] {
  const body = error instanceof ApiRequestError ? error.body as { context?: { problems?: unknown } } | undefined : undefined;
  const problems = body?.context?.problems;
  return Array.isArray(problems) ? problems.flatMap((problem: { at?: unknown; detail?: unknown }) => [[problem.at, problem.detail].filter((part) => typeof part === "string" && part).join(" — ")]).filter(Boolean) : [];
}

const NEEDS_DEVICE = new Set(["user_session_required", "actor_required"]);

export default function PipelineEditor({ projectId, isKo, tr }: { projectId: string; isKo: boolean; tr: Tr }) {
  const client = useQueryClient();
  const query = usePipeline(projectId);
  const savedBy = useSavedBy(isKo);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [connecting, setConnecting] = useState<Draft | null>(null);
  const [notice, setNotice] = useState<{ bad: boolean; text: string; problems?: string[] } | null>(null);

  const showLatest = () => Promise.all([
    client.invalidateQueries({ queryKey: pipelineKey(projectId) }),
    refreshProject(client, projectId),
    client.invalidateQueries({ queryKey: boardKey(projectId) }),
  ]);

  const save = useMutation({
    mutationFn: ({ base, stages }: Draft) => savePipeline(projectId, {
      definition: { ...base.definition as object, stages },
      expected_revision: base.revision,
      reason: tr("대시보드에서 단계 이름·순서 변경", "Stage names or order changed in the dashboard"),
    }),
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
        setDraft(null);
        setNotice({ bad: true, text: tr("다른 곳에서 먼저 바꿔 저장하지 않았어요. 아래는 새 정의예요. 확인하고 다시 바꿔 주세요.", "Someone changed it first, so nothing was saved. This is the new definition; please review it and edit again.") });
        return;
      }
      setNotice({ bad: true, text: tr("저장하지 못했어요.", "Could not save."), problems: problemsOf(error) });
    },
  });

  const failure = query.isError ? (
    <SectionErrorRetry message={tr("파이프라인을 불러오지 못했어요.", "Could not load the pipeline.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
  ) : null;
  if (!query.data) return failure ?? <KitCard><CardSkeleton label={tr("파이프라인을 불러오는 중", "Loading the pipeline")} /></KitCard>;

  const shown = draft?.base ?? query.data;
  const stages = draft?.stages ?? stagesOf(shown);
  if (!stages) return <Cap>{tr("이 정의에서 단계를 읽지 못했어요.", "The stages of this definition could not be read.")}</Cap>;

  const edit = (next: Stage[]) => {
    setNotice(null);
    setDraft(JSON.stringify(next) === JSON.stringify(stagesOf(shown)) ? null : { base: shown, stages: next });
  };
  const rename = (index: number, name: string) => edit(stages.map((stage, at) => (at === index ? { ...stage, name } : stage)));
  const move = (index: number, by: -1 | 1) => {
    const next = [...stages];
    [next[index], next[index + by]] = [next[index + by], next[index]];
    edit(next);
  };
  const busy = save.isPending;
  const unnamed = stages.some((stage) => !stage.name.trim());

  return (
    <section data-testid="pipeline-editor" aria-label={tr("파이프라인", "Pipeline")} className="grid min-w-0 max-w-2xl gap-3">
      {failure}
      <p className="m-0 text-[13px] leading-5 text-[var(--fg-muted)] [word-break:keep-all]">
        {tr("위에서 아래 순서가 보드에 놓이는 순서예요. 일감은 아직 끝나지 않은 첫 단계의 칸에 놓여요.", "Top to bottom is the order of the board columns. An item sits in the first stage it has not finished.")}
      </p>
      <KitCard>
        <ol className="m-0 list-none p-0">
          {stages.map((stage, index) => (
            <li key={stage.id} data-stage-id={stage.id} className="flex min-w-0 items-center gap-2 border-t border-[var(--line-soft)] px-3 py-2 first:border-t-0">
              <span className="w-5 shrink-0 text-right text-xs text-[var(--fg-muted)] tabular-nums">{index + 1}</span>
              <div className="min-w-0 flex-1">
                <TextField size="sm" value={stage.name} disabled={busy} maxLength={60} aria-label={tr(`${index + 1}번째 단계 이름`, `Name of stage ${index + 1}`)} onChange={(event) => rename(index, event.target.value)} />
              </div>
              <IconButton variant="ghost" size="sm" icon={<ArrowUp aria-hidden />} disabled={busy || index === 0} label={tr(`${stage.name} 위로`, `Move ${stage.name} up`)} onClick={() => move(index, -1)} />
              <IconButton variant="ghost" size="sm" icon={<ArrowDown aria-hidden />} disabled={busy || index === stages.length - 1} label={tr(`${stage.name} 아래로`, `Move ${stage.name} down`)} onClick={() => move(index, 1)} />
            </li>
          ))}
        </ol>
      </KitCard>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <Button disabled={!draft || unnamed} loading={busy} onClick={() => { if (draft) save.mutate(draft); }}>{tr("저장", "Save")}</Button>
        <Button variant="secondary" disabled={!draft || busy} onClick={() => { setDraft(null); setNotice(null); }}>{tr("되돌리기", "Discard")}</Button>
        <Cap>{tr(`${shown.revision}번째 정의`, `Revision ${shown.revision}`)} · {savedBy(shown, formatRelativeTime(Date.parse(shown.created_at), isKo))}</Cap>
      </div>
      {unnamed ? <p role="alert" className="m-0 text-[13px] text-[var(--err-fg)]">{tr("단계 이름을 비워 둘 수 없어요.", "A stage needs a name.")}</p> : null}
      {notice ? (
        <div role={notice.bad ? "alert" : "status"} className="grid gap-1 text-[13px] leading-5" style={{ color: notice.bad ? "var(--err-fg)" : "var(--fg-dim)" }}>
          <p className="m-0">{notice.text}</p>
          {notice.problems?.map((problem) => <p key={problem} className="m-0 [overflow-wrap:anywhere]">{problem}</p>)}
        </div>
      ) : null}
      {connecting ? (
        <ConnectDeviceDialog
          tr={tr}
          followUp={tr("누르면 바꾼 단계가 이어서 저장돼요.", "Your stage changes are saved right after that.")}
          onClose={() => setConnecting(null)}
          onConnected={() => { setConnecting(null); save.mutate(connecting); }}
        />
      ) : null}
    </section>
  );
}
