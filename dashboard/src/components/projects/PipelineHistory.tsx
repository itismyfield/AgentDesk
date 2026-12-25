import { ChevronRight } from "lucide-react";
import { useState } from "react";
import type { Pipeline } from "../../api/projects";
import { CodeBlock } from "../../kit/free/code-block-clean";
import { momentLabel } from "../../lib/seoulTime";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, Chip, KitCard, Row, RowButton, SectionCard } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { stagesOf } from "./PipelineEditor";
import { usePipelineRevision, usePipelineRevisions } from "./projectQueries";
import type { Tr } from "./projectView";

type Stage = NonNullable<ReturnType<typeof stagesOf>>[number];

const revisionName = (revision: number, tr: Tr) => tr(`${revision}번째 정의`, `Revision ${revision}`);
const savedBy = (revision: Pipeline, isKo: boolean) => `${revision.actor} · ${momentLabel(revision.created_at, isKo)}`;

function stageFacts(stage: Stage, stages: Stage[], tr: Tr): string {
  const nameOf = (id: unknown) => stages.find((known) => known.id === id)?.name ?? String(id);
  const run = (stage.run ?? {}) as { agent?: unknown; tool?: unknown; decision?: unknown };
  const needs = Array.isArray(stage.needs) ? stage.needs.map(nameOf).join(", ") : "";
  return [
    run.agent ? tr(`담당 ${run.agent}`, `Done by ${run.agent}`) : run.tool ? tr(`도구 ${run.tool}`, `Tool ${run.tool}`) : run.decision ? tr("사람이 결정", "Decided by a person") : "",
    stage.judges ? tr(`${nameOf(stage.judges)} 결과를 검사`, `Checks ${nameOf(stage.judges)}`) : "",
    needs ? tr(`먼저 끝낼 단계: ${needs}`, `After ${needs}`) : "",
  ].filter(Boolean).join(" · ");
}

function RevisionDetail({ projectId, revision, isKo, tr }: { projectId: string; revision: number; isKo: boolean; tr: Tr }) {
  const query = usePipelineRevision(projectId, revision);
  const pipeline = query.data;
  if (!pipeline) {
    return query.isError
      ? <SectionErrorRetry message={tr("이 정의를 불러오지 못했어요.", "Could not load this definition.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
      : <CardSkeleton label={tr("정의를 불러오는 중", "Loading the definition")} />;
  }
  const stages = stagesOf(pipeline);
  return (
    <div data-testid="pipeline-revision" className="grid min-w-0 gap-4">
      <div className="grid gap-0.5 text-[13.5px] leading-5 [overflow-wrap:anywhere]">
        <span>{pipeline.reason}</span>
        <Cap>{savedBy(pipeline, isKo)}</Cap>
      </div>
      {stages ? (
        <KitCard as="section" aria-label={tr("단계", "Stages")}>
          <ol className="m-0 list-none p-0">
            {stages.map((stage, index) => (
              <Row as="li" key={stage.id} className="items-start">
                <span className="w-5 shrink-0 text-right text-xs leading-5 text-[var(--fg-muted)] tabular-nums">{index + 1}</span>
                <span className="grid min-w-0 flex-1 gap-0.5 [overflow-wrap:anywhere]">
                  <span>{stage.name}</span>
                  <Cap>{stageFacts(stage, stages, tr)}</Cap>
                </span>
              </Row>
            ))}
          </ol>
        </KitCard>
      ) : <Cap>{tr("이 정의에서 단계를 읽지 못했어요.", "The stages of this definition could not be read.")}</Cap>}
      <CodeBlock code={JSON.stringify(pipeline.definition, null, 2)} language="json" filename={tr("정의 전체", "Full definition")} wrap />
    </div>
  );
}

export function PipelineHistory({ projectId, isKo, tr }: { projectId: string; isKo: boolean; tr: Tr }) {
  const query = usePipelineRevisions(projectId);
  const [opened, setOpened] = useState<number | null>(null);
  const title = opened === null ? "" : revisionName(opened, tr);
  return (
    <div className="grid min-w-0 max-w-2xl gap-3">
      {query.isError ? (
        <SectionErrorRetry message={tr("정의 이력을 불러오지 못했어요.", "Could not load the definition history.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
      ) : null}
      {query.data || !query.isError ? (
        <SectionCard testId="pipeline-history" title={tr("정의 이력", "Definition history")} count={query.data?.length}>
          {query.data?.map((revision, index) => (
            <RowButton key={revision.id} data-revision={revision.revision} aria-haspopup="dialog" className="border-t border-[var(--line-soft)]" onClick={() => setOpened(revision.revision)}>
              <span className="grid min-w-0 flex-1 gap-0.5">
                <span className="flex min-w-0 items-center gap-2 text-[13.5px] leading-5">
                  {revisionName(revision.revision, tr)}
                  {index === 0 ? <Chip tone="accent">{tr("지금 정의", "Current")}</Chip> : null}
                </span>
                <span className="truncate text-[13px] leading-5 text-[var(--fg-dim)]">{revision.reason}</span>
                <Cap className="truncate">{savedBy(revision, isKo)}</Cap>
              </span>
              <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
            </RowButton>
          )) ?? <CardSkeleton label={tr("정의 이력을 불러오는 중", "Loading the definition history")} />}
        </SectionCard>
      ) : null}
      <Drawer open={opened !== null} onClose={() => setOpened(null)} title={title} ariaLabel={title} width="min(560px, 100vw)">
        {opened === null ? null : <RevisionDetail projectId={projectId} revision={opened} isKo={isKo} tr={tr} />}
      </Drawer>
    </div>
  );
}
