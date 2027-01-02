import { ChevronRight } from "lucide-react";
import { useState } from "react";
import type { Candidate, Pipeline } from "../../api/projects";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { plainLine } from "../../lib/plainLine";
import { momentLabel } from "../../lib/seoulTime";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, Chip, KitCard, Row, RowButton, SectionCard } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { stagesOf, type Definition, type Stage } from "./pipelineDefinition";
import { usePipelineRevision, usePipelineRevisions } from "./projectQueries";
import type { Tr } from "./projectView";

export function useSavedBy(isKo: boolean) {
  const roster = useWorkspaceAgents();
  return ({ actor }: Pipeline, at: string) => {
    const agent = roster?.find(({ id }) => id === actor);
    return [agent && localeName(isKo ? "ko" : "en", agent), at].filter(Boolean).join(" · ");
  };
}

const revisionName = (revision: number, tr: Tr) => tr(`${revision}번째 정의`, `Revision ${revision}`);

function stageFacts(stage: Stage, stages: Stage[], tr: Tr): string {
  const nameOf = (id: unknown) => stages.find((known) => known.id === id)?.name ?? String(id);
  const run = (stage.run ?? {}) as Stage["run"];
  const who = [...new Set(run.candidates?.map(by => by.agent))].join(", ") || run.agent;
  const needs = Array.isArray(stage.needs) ? stage.needs.map(nameOf).join(", ") : "";
  return [
    who ? tr(`담당 ${who}`, `Done by ${who}`) : run.tool ? tr(`도구 ${run.tool}`, `Tool ${run.tool}`) : run.decision ? tr("사람이 결정", "Decided by a person") : "",
    stage.judges ? tr(`${nameOf(stage.judges)} 결과를 검사`, `Checks ${nameOf(stage.judges)}`) : "",
    needs ? tr(`먼저 끝낼 단계: ${needs}`, `After ${needs}`) : "",
  ].filter(Boolean).join(" · ");
}

function pairsById<T extends { id: string }>(earlier: T[], latest: T[]) {
  const before = new Map(earlier.map(item => [item.id, item]));
  const after = new Map(latest.map(item => [item.id, item]));
  return Array.from(new Set([...after.keys(), ...before.keys()]), id => ({
    id, old: before.get(id), current: after.get(id),
  }));
}

const criteriaOf = (stage?: Stage) => Array.isArray(stage?.criteria) ? stage.criteria : [];

function sharedUpgrades(before?: Pipeline, after?: Pipeline) {
  return (after?.uses ?? []).flatMap(by => {
    const old = before?.uses?.find(use => use.name === by.name);
    return old && old.revision !== by.revision ? [`${by.name} ${old.revision} → ${by.revision}`] : [];
  });
}

function RevisionChanges({ projectId, previous, pipeline, stages, tr }: { projectId: string; previous: number; pipeline: Pipeline; stages: Stage[]; tr: Tr }) {
  const query = usePipelineRevision(projectId, previous);
  if (query.isError) {
    return <SectionErrorRetry message={tr("앞 판을 불러오지 못했어요.", "Could not load the previous revision.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />;
  }
  if (!query.data) return <CardSkeleton label={tr("앞 판과 비교하는 중", "Comparing revisions")} />;
  const earlier = stagesOf(query.data);
  return <>
    {sharedUpgrades(query.data, pipeline).map(text => <Cap key={text}>{text}</Cap>)}
    {earlier && <StageChanges earlier={earlier} stages={stages} tr={tr} />}
  </>;
}

function describe(value: unknown): string {
  if (value == null) return "";
  if (Array.isArray(value)) return value.map(describe).join(" · ");
  return typeof value === "object" ? Object.entries(value).map(([key, item]) => key + ": " + describe(item)).join("\n") : String(value);
}
const otherFields = (stage?: Stage) => Object.fromEntries(Object.entries(stage ?? {}).filter(([key]) =>
  !["id", "name", "run", "criteria", ...Object.keys(stageFields)].includes(key)));
const stageFields = { needs: "앞 단계", judges: "검사 대상", each: "반복 대상", candidates: "후보 수", outputs: "결과물", on_fail: "실패 경로", pass: "합격 조건", skip_if: "생략 조건", timeout_min: "시간 제한", level: "난이도" } as const;

export function StageChanges({ earlier, stages, earlierRoles, roles, full = false, tr }: {
  earlier: Stage[]; stages: Stage[]; earlierRoles?: Definition["roles"]; roles?: Definition["roles"]; full?: boolean; tr: Tr;
}) {
  const label = (candidates?: Candidate[]) => candidates?.map(c => [c.agent, c.provider, c.model, c.effort, c.level, c.lane, c.rework === false ? tr("재작업 제외", "No rework") : c.rework && tr("재작업", "Rework")].filter(Boolean).join(" · ")).join("\n");
  const changes = pairsById(earlier, stages).map(({ id, old, current }) => {
    const fields = [
      [tr("단계 이름", "Stage name"), old?.name, current?.name],
      [tr("지시문", "Brief"), old?.run?.brief, current?.run?.brief],
      [tr("이 단계 담당", "Assigned to this stage"), label(old?.run?.candidates), label(current?.run?.candidates)],
      [tr("질문", "Question"), old?.run?.decision?.ask, current?.run?.decision?.ask],
      ...pairsById(criteriaOf(old), criteriaOf(current)).map(criterion => [
        tr(`합격 조건 · ${criterion.id}`, `Criterion · ${criterion.id}`), criterion.old?.text, criterion.current?.text,
      ]),
      ...(full ? [
        [tr("단계 상태", "Stage status"), old && tr("있음", "Present"), current && tr("있음", "Present")],
        [tr("담당 역할", "Role"), old?.run?.agent, current?.run?.agent],
        [tr("도구", "Tool"), old?.run?.tool, current?.run?.tool],
        [tr("검사 기준 유형", "Criterion type"), typeof old?.criteria === "string" ? old.criteria : "", typeof current?.criteria === "string" ? current.criteria : ""],
        [tr("세부 설정", "Other settings"), describe(otherFields(old)), describe(otherFields(current))],
        [tr("실행 설정", "Run settings"), describe(Object.fromEntries(Object.entries(old?.run ?? {}).filter(([key]) => !["agent", "candidates", "tool", "brief", "decision"].includes(key)))), describe(Object.fromEntries(Object.entries(current?.run ?? {}).filter(([key]) => !["agent", "candidates", "tool", "brief", "decision"].includes(key))))],
        ...Object.entries(stageFields).map(([field, label]) => [label, describe(old?.[field as keyof Stage]), describe(current?.[field as keyof Stage])]),
      ] : []),
    ].filter(([, left, right]) => (left ?? "") !== (right ?? ""));
    return { id, name: current?.name ?? old?.name, fields };
  }).filter(change => change.fields.length);
  if (roles || earlierRoles) {
    for (const role of new Set([...Object.keys(earlierRoles ?? {}), ...Object.keys(roles ?? {})])) {
      const left = label(earlierRoles?.[role]), right = label(roles?.[role]);
      if (left !== right) changes.push({ id: "role:" + role, name: role, fields: [[tr("역할 담당 후보", "Role candidates"), left, right]] });
    }
  }
  if (!changes.length) return null;

  const title = full ? tr("초안 변경 내용", "Draft changes") : tr("앞 판과 달라진 글", "Text changes from the previous revision");
  return (
    <section aria-label={title} className="grid min-w-0 gap-3 [overflow-wrap:anywhere]">
      <h3 className="text-sm font-semibold">{title}</h3>
      {changes.map(({ id, name, fields }) => (
        <KitCard key={id} pad="md" className="grid min-w-0 gap-3">
          <h4 className="text-sm font-semibold">{name}</h4>
          {fields.map(([label, left, right]) => (
            <div key={label} className="grid min-w-0 gap-1.5">
              <span className="text-[13px] font-medium">{label}</span>
              <dl className="grid min-w-0 gap-3 sm:grid-cols-2">
                {[left, right].map((text, index) => (
                  <div key={index} className="min-w-0 border-l-2 border-[var(--line-soft)] pl-2">
                    <dt className="text-xs text-[var(--fg-muted)]">{index === 0 ? tr("변경 전", "Before") : tr("변경 후", "After")}</dt>
                    <dd className="mt-1 whitespace-pre-wrap text-[13.5px] leading-5">{text || tr("없음", "None")}</dd>
                  </div>
                ))}
              </dl>
            </div>
          ))}
        </KitCard>
      ))}
    </section>
  );
}

function RevisionDetail({ projectId, revision, previous, isKo, tr }: { projectId: string; revision: number; previous?: number; isKo: boolean; tr: Tr }) {
  const query = usePipelineRevision(projectId, revision);
  const savedBy = useSavedBy(isKo);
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
        <Cap>{savedBy(pipeline, momentLabel(pipeline.created_at, isKo))}</Cap>
      </div>
      {stages && previous !== undefined ? <RevisionChanges projectId={projectId} previous={previous} pipeline={pipeline} stages={stages} tr={tr} /> : null}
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
    </div>
  );
}

export function PipelineHistory({ projectId, isKo, tr }: { projectId: string; isKo: boolean; tr: Tr }) {
  const query = usePipelineRevisions(projectId);
  const savedBy = useSavedBy(isKo);
  const [opened, setOpened] = useState<{ revision: number; previous?: number } | null>(null);
  const title = opened === null ? "" : revisionName(opened.revision, tr);
  return (
    <div className="grid min-w-0 max-w-2xl gap-3">
      {query.isError ? (
        <SectionErrorRetry message={tr("정의 이력을 불러오지 못했어요.", "Could not load the definition history.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
      ) : null}
      {query.data || !query.isError ? (
        <SectionCard testId="pipeline-history" title={tr("정의 이력", "Definition history")} count={query.data?.length}>
          {query.data?.map((revision, index) => (
            <RowButton key={revision.id} data-revision={revision.revision} aria-haspopup="dialog" className="border-t border-[var(--line-soft)]" onClick={() => setOpened({ revision: revision.revision, previous: query.data?.[index + 1]?.revision })}>
              <span className="grid min-w-0 flex-1 gap-0.5">
                <span className="flex min-w-0 items-center gap-2 text-[13.5px] leading-5">
                  {revisionName(revision.revision, tr)}
                  {index === 0 ? <Chip tone="accent">{tr("지금 정의", "Current")}</Chip> : null}
                </span>
                <span className="truncate text-[13px] leading-5 text-[var(--fg-dim)]">{plainLine(revision.reason)}</span>
                {sharedUpgrades(query.data?.[index + 1], revision).map(text => <Cap key={text}>{text}</Cap>)}
                <Cap className="truncate">{savedBy(revision, momentLabel(revision.created_at, isKo))}</Cap>
              </span>
              <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
            </RowButton>
          )) ?? <CardSkeleton label={tr("정의 이력을 불러오는 중", "Loading the definition history")} />}
        </SectionCard>
      ) : null}
      <Drawer open={opened !== null} onClose={() => setOpened(null)} title={title} ariaLabel={title} width="min(560px, 100vw)">
        {opened === null ? null : <RevisionDetail projectId={projectId} {...opened} isKo={isKo} tr={tr} />}
      </Drawer>
    </div>
  );
}
