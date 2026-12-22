import { useId, useState } from "react";
import { ChevronDown } from "lucide-react";
import type * as api from "../../api";
import type { AgentSkill } from "../../api/client";
import { Button } from "../../kit/free/button-clean";
import { formatDurationMs } from "../../lib/formatDuration";
import { formatEventStatus } from "./TurnTranscriptModel";
import type { AuditLogEntry } from "../../types";
import { Cap } from "../common/KitPrimitives";
import { ShareRows } from "../ShareRows";
import type { Translator } from "./types";
import { timeAgo } from "./AgentInfoCardModel";
import { AgentDetailSection, DETAIL_LIST_CLASS, SectionEmpty, SectionErrorRetry, SectionLoading, type DetailFold } from "./AgentInfoCardSections";
import type { Read } from "./useAgentDetailData";

const loadingText = (tr: Translator) => tr("불러오는 중...", "Loading...");

function isExecutionDurationEvent(ev: api.TimelineEvent): ev is api.TimelineEvent & { duration_ms: number } {
  return ev.source === "session" && typeof ev.duration_ms === "number" && Number.isFinite(ev.duration_ms) && ev.duration_ms > 0;
}

function RoutingDecision({ trace, tr }: { trace: api.RoutingDecisionTrace; tr: Translator }) {
  return <div className="text-xs text-(--fg-muted) [overflow-wrap:anywhere]">
    {tr("배정 정책", "Routing policy")}: {trace.policy_name} · {trace.hit_policy}
    {trace.matched_rule_ids.length > 0 && ` · ${tr("적용 규칙", "Matched rules")}: ${trace.matched_rule_ids.join(", ")}`}
    {trace.inputs.target_instance_id && ` · ${tr("대상 노드", "Target node")}: ${trace.inputs.target_instance_id}`}
    {trace.inputs.eligible_candidates != null && ` · ${tr("적격 후보", "Eligible candidates")}: ${trace.inputs.eligible_candidates}`}
  </div>;
}

function SkillDetail({ name, own, shared, tr }: { name: string; own: AgentSkill[]; shared: AgentSkill[]; tr: Translator }) {
  const ownSkill = own.find((skill) => skill.name === name);
  const skill = ownSkill ?? shared.find((entry) => entry.name === name);
  return (
    <div data-testid="agent-skill-drilldown" className="flex min-w-0 flex-col gap-0.5 text-xs leading-5 text-(--fg-dim)">
      <span className="text-(--fg-muted)">{ownSkill ? tr("전용 스킬", "Agent-specific") : skill ? tr("공유 스킬", "Shared") : tr("목록에 없는 스킬", "Not in the catalog")}</span>
      {skill?.description ? <span className="[overflow-wrap:anywhere]">{skill.description}</span> : null}
    </div>
  );
}

function SkillNames({ id, skills }: { id?: string; skills: AgentSkill[] }) {
  return (
    <ul id={id} className="m-0 flex list-none flex-wrap gap-x-3 gap-y-1 p-0 text-[13px] leading-5 text-(--fg-dim)">
      {skills.map((skill) => <li key={skill.id} title={skill.description ?? undefined} className="max-w-full [overflow-wrap:anywhere]">{skill.name ?? skill.id}</li>)}
    </ul>
  );
}

export function AgentSkillsSection({ tr, fold, calls, skills, onRetryCalls, onRetrySkills }: {
  tr: Translator; fold: DetailFold;
  calls: Read<Array<{ id: string; label: string; value: number }>>;
  skills: Read<{ skills: AgentSkill[]; sharedSkills: AgentSkill[] }>;
  onRetryCalls?: () => void; onRetrySkills?: () => void;
}) {
  const [showShared, setShowShared] = useState(false);
  const [selectedSkill, setSelectedSkill] = useState<string | null>(null);
  const sharedId = useId();
  const total = calls?.reduce((sum, row) => sum + row.value, 0);
  const own = skills?.skills ?? [], shared = skills?.sharedSkills ?? [];
  const totalLabel = total === undefined ? undefined : tr(`30일 ${total.toLocaleString()}회`, `${total.toLocaleString()} calls in 30 days`);

  return (
    <AgentDetailSection title={tr("스킬", "Skills")} summary={totalLabel} fold={fold} testId="agent-detail-skills">
      {calls === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : calls === null ? (
        <SectionErrorRetry message={tr("호출 수를 불러오지 못했어요", "Could not load skill calls")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetryCalls} />
      ) : calls.length === 0 ? (
        <SectionEmpty>{tr("30일 동안 부른 스킬이 없어요", "No skill calls in 30 days")}</SectionEmpty>
      ) : (
        <ShareRows
          dense
          limit={5}
          items={calls}
          ariaLabel={tr("스킬별 호출 수와 비중", "Calls and share by skill")}
          format={(value) => value.toLocaleString()}
          rowLabel={(label, value, share) => tr(`${label}, ${value}회, 전체의 ${share}`, `${label}, ${value} calls, ${share} of all`)}
          selectedId={selectedSkill}
          onSelect={(id) => setSelectedSkill((current) => (current === id ? null : id))}
          renderDetail={(id) => <SkillDetail name={id} own={own} shared={shared} tr={tr} />}
          moreLabel={(rest) => tr(`${rest}개 더 보기`, `Show ${rest} more`)}
        />
      )}

      {skills === undefined ? null : skills === null ? (
        <SectionErrorRetry message={tr("스킬 목록을 불러오지 못했어요", "Could not load skills")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetrySkills} />
      ) : own.length === 0 && shared.length === 0 ? (
        <SectionEmpty>{tr("등록된 스킬이 없습니다", "No skills")}</SectionEmpty>
      ) : (
        <>
          {own.length > 0 ? (
            <div className="flex min-w-0 flex-col gap-1">
              <Cap>{tr("전용 스킬", "Agent-specific")}</Cap>
              <SkillNames skills={own} />
            </div>
          ) : null}
          {shared.length > 0 ? (
            <div className="flex min-w-0 flex-col items-start gap-1">
              <Button variant="ghost" size="sm" className="-ml-2" aria-expanded={showShared} aria-controls={showShared ? sharedId : undefined} iconRight={<ChevronDown aria-hidden size={14} className={`transition-transform motion-reduce:transition-none ${showShared ? "rotate-180" : ""}`} />} onClick={() => setShowShared((v) => !v)}>
                {tr(`공유 스킬 ${shared.length}`, `Shared ${shared.length}`)}
              </Button>
              {showShared ? <SkillNames id={sharedId} skills={shared} /> : null}
            </div>
          ) : null}
        </>
      )}
    </AgentDetailSection>
  );
}

export function AgentActivitySection({ tr, isKo, fold, timeline, audit, onRetryTimeline, onRetryAudit }: {
  tr: Translator; isKo: boolean; fold: DetailFold;
  timeline: Read<api.TimelineEvent[]>; audit: Read<AuditLogEntry[]>;
  onRetryTimeline?: () => void; onRetryAudit?: () => void;
}) {
  return (
    <AgentDetailSection title={tr("활동", "Activity")} summary={fold.foldable && !fold.open ? tr("카드·세션 기록, 최근 변경", "Card and session log, changes") : undefined} fold={fold} testId="agent-detail-activity">
      <Cap>{tr("카드·세션 기록", "Card and session log")}</Cap>
      {timeline === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : timeline === null ? (
        <SectionErrorRetry message={tr("활동 기록을 불러오지 못했어요", "Could not load activity timeline")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetryTimeline} />
      ) : timeline.length === 0 ? (
        <SectionEmpty>{tr("활동 없음", "No activity")}</SectionEmpty>
      ) : (
        <ul className={DETAIL_LIST_CLASS}>
          {timeline.map((event) => (
            <li key={`${event.source}-${event.id}`} className="min-w-0 border-t border-(--line-soft) py-2 text-xs first:border-t-0">
              <div className="text-[13px] leading-5 text-(--fg) [overflow-wrap:anywhere]">{event.title}</div>
              {event.decision_trace && <RoutingDecision trace={event.decision_trace} tr={tr} />}
              <div className="flex flex-wrap gap-x-2 text-(--fg-muted)">
                {event.timestamp != null && <span className="tabular-nums">{timeAgo(event.timestamp, isKo)}</span>}
                <span>{formatEventStatus(event.status, tr) ?? ""}</span>
                {isExecutionDurationEvent(event) ? <span className="tabular-nums">{formatDurationMs(event.duration_ms, isKo)}</span> : null}
              </div>
            </li>
          ))}
        </ul>
      )}
      <Cap className="mt-2">{tr("최근 변경", "Recent changes")}</Cap>
      {audit === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : audit === null ? (
        <SectionErrorRetry message={tr("변경 로그를 불러오지 못했어요", "Could not load audit changes")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetryAudit} />
      ) : audit.length === 0 ? (
        <SectionEmpty>{tr("관련 변경 로그가 없습니다", "No related audit logs")}</SectionEmpty>
      ) : (
        <ul className={DETAIL_LIST_CLASS}>
          {audit.map((log) => (
            <li key={log.id} className="min-w-0 border-t border-(--line-soft) py-2 text-[13px] leading-5 first:border-t-0">
              <div className="text-(--fg)">{log.summary}</div>
              {log.decision_trace && <RoutingDecision trace={log.decision_trace} tr={tr} />}
              <div className="text-xs text-(--fg-muted)">{log.action} · <span className="tabular-nums">{timeAgo(log.created_at, isKo)}</span></div>
            </li>
          ))}
        </ul>
      )}
    </AgentDetailSection>
  );
}
