import { useId, useState, type ReactNode } from "react";
import { ChevronDown } from "lucide-react";
import * as api from "../../api";
import type { AgentSkill } from "../../api/client";
import { Button } from "../../kit/free/button-clean";
import { formatDurationMs } from "../../lib/formatDuration";
import { formatEventStatus } from "./TurnTranscriptModel";
import type { AuditLogEntry } from "../../types";
import { Cap, Num } from "../common/KitPrimitives";
import { ShareRows } from "../ShareRows";
import type { Translator } from "./types";
import { timeAgo } from "./AgentInfoCardModel";
import { AgentDetailSection, DETAIL_LIST_CLASS, SectionEmpty, SectionErrorRetry, SectionLoading, type DetailFold } from "./AgentInfoCardSections";
import { useReadWhenOpen, type Read } from "./useAgentDetailData";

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

function TelemetryBlock<T>({ title, failed, read, tr, children }: {
  title: string; failed: string; read: { value: Read<T>; retry: () => void }; tr: Translator; children: (value: T) => ReactNode;
}) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <Cap>{title}</Cap>
      {read.value === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : read.value === null ? (
        <SectionErrorRetry message={failed} retryLabel={tr("다시 시도", "Retry")} onRetry={read.retry} />
      ) : children(read.value)}
    </div>
  );
}

function TimeSplit({ data, tr, isKo }: { data: api.AgentTimeSplitResponse; tr: Translator; isKo: boolean }) {
  const timed = data.coverage.tool_timed_count, calls = data.tool_calls_count;
  const toolTime = timed === 0 && data.tool_calls_ms === 0 ? tr("기록 없음", "Not recorded") : formatDurationMs(data.tool_calls_ms, isKo);
  return (
    <>
      <ShareRows
        dense
        items={[
          { id: "working", label: tr("일함", "Working"), value: data.working_ms },
          { id: "waiting", label: tr("사람 기다림", "Waiting for a person"), value: data.waiting_human_ms },
          { id: "idle", label: tr("쉼", "Idle"), value: data.idle_ms },
          { id: "unknown", label: tr("기록 없음", "Not recorded"), value: data.unknown_ms },
        ]}
        total={data.window_ms}
        ariaLabel={tr("24시간 시간 비중", "Time split over 24 hours")}
        format={(value) => formatDurationMs(value, isKo)}
        rowLabel={(label, value, share) => `${label}, ${value}, ${share}`}
        moreLabel={(rest) => tr(`${rest}개 더 보기`, `Show ${rest} more`)}
      />
      <p className="m-0 text-xs leading-5 text-(--fg-muted)">
        {tr(`도구 실행 합계 ${toolTime} (일함에 포함) · 시간이 기록된 호출 ${timed.toLocaleString()}/${calls.toLocaleString()}회`, `Tool time ${toolTime} (part of working) · ${timed.toLocaleString()}/${calls.toLocaleString()} calls timed`)}
      </p>
    </>
  );
}

function LatencyHours({ data, tr, isKo }: { data: api.LatencyRangeResponse; tr: Translator; isKo: boolean }) {
  const buckets = data.buckets.filter((bucket) => bucket.count > 0);
  if (buckets.length === 0) return <SectionEmpty>{tr("24시간 동안 끝난 턴이 없어요", "No turns finished in 24 hours")}</SectionEmpty>;
  const hour = new Intl.DateTimeFormat(isKo ? "ko-KR" : "en-US", { timeZone: data.timezone, month: "numeric", day: "numeric", hour: "2-digit", hourCycle: "h23" });
  const latency = (ms: number | null) => (ms === null ? tr("기록 없음", "Not recorded") : formatDurationMs(ms, isKo));
  return (
    <table className="w-full table-fixed border-collapse text-xs leading-5 text-(--fg-dim)">
      <thead>
        <tr className="text-right text-(--fg-muted)">
          <th scope="col" className="py-1 text-left font-normal">{tr("시간대", "Hour")}</th>
          <th scope="col" className="py-1 font-normal">p50</th>
          <th scope="col" className="py-1 font-normal">p95</th>
          <th scope="col" className="py-1 font-normal">{tr("표본", "Samples")}</th>
        </tr>
      </thead>
      <tbody>
        {buckets.map((bucket) => (
          <tr key={bucket.bucket_start} className="border-t border-(--line-soft) text-right tabular-nums">
            <th scope="row" className="py-1 text-left font-normal">{hour.format(new Date(bucket.bucket_start))}</th>
            <td className="py-1">{latency(bucket.p50_ms)}</td>
            <td className="py-1">{latency(bucket.p95_ms)}</td>
            <td className="py-1">{bucket.count.toLocaleString()}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

const TOOL_LIMIT = 5;

function ToolCalls({ data, tr }: { data: api.ToolActivityResponse; tr: Translator }) {
  const [all, setAll] = useState(false);
  if (data.series.length === 0) return <SectionEmpty>{tr(`${data.days}일 동안 기록된 도구 호출이 없어요`, `No tool calls recorded in ${data.days} days`)}</SectionEmpty>;
  const shown = all ? data.series : data.series.slice(0, TOOL_LIMIT);
  const rest = data.series.length - shown.length;
  return (
    <>
      <ul className={DETAIL_LIST_CLASS}>
        {shown.map((tool) => (
          <li key={tool.name} className="flex min-w-0 flex-col gap-1 border-t border-(--line-soft) py-2 first:border-t-0">
            <div className="flex min-w-0 flex-wrap justify-between gap-x-3 text-[13px] leading-5">
              <span className="min-w-0 text-(--fg) [overflow-wrap:anywhere]">{tool.name}</span>
              <Num className="text-xs leading-5 text-(--fg-muted)">
                {tr(`${data.days}일 ${tool.total_calls.toLocaleString()}회 · 오늘 ${tool.today_calls.toLocaleString()}회`, `${tool.total_calls.toLocaleString()} in ${data.days} days · ${tool.today_calls.toLocaleString()} today`)}
              </Num>
            </div>
            <ol className="m-0 grid list-none grid-cols-7 gap-x-1 gap-y-1 p-0 text-center text-xs leading-4" aria-label={tr(`${tool.name} 날짜별 호출 수`, `${tool.name} calls by date`)}>
              {data.dates.map((date, index) => (
                <li key={date} className="flex min-w-0 flex-col">
                  <time dateTime={date} className="text-(--fg-muted)">{date.slice(5)}</time>
                  <Num className="text-(--fg-dim) [overflow-wrap:anywhere]">{tool.daily[index].toLocaleString()}</Num>
                </li>
              ))}
            </ol>
          </li>
        ))}
      </ul>
      {rest > 0 ? <Button variant="ghost" size="sm" className="-ml-2 self-start" onClick={() => setAll(true)}>{tr(`${rest}개 더 보기`, `Show ${rest} more`)}</Button> : null}
    </>
  );
}

const readTimeSplit = (agentId: string) => api.getAgentTimeSplit(agentId);
const readLatency = (agentId: string) => api.getAgentLatencyRange(agentId);
const readTools = (agentId: string) => api.getAgentToolActivity(agentId);

export function AgentTelemetrySection({ agentId, tr, isKo, fold }: { agentId: string; tr: Translator; isKo: boolean; fold: DetailFold }) {
  const timeSplit = useReadWhenOpen(fold.open, agentId, readTimeSplit);
  const latency = useReadWhenOpen(fold.open, agentId, readLatency);
  const tools = useReadWhenOpen(fold.open, agentId, readTools);
  return (
    <AgentDetailSection title={tr("실행 통계", "Run stats")} summary={fold.open ? undefined : tr("시간 비중·응답 지연·도구 호출", "Time split, latency, tool calls")} fold={fold} testId="agent-detail-telemetry">
      <TelemetryBlock title={tr("시간 비중 · 24시간", "Time split · 24 hours")} failed={tr("시간 비중을 불러오지 못했어요", "Could not load the time split")} read={timeSplit} tr={tr}>
        {(data) => <TimeSplit data={data} tr={tr} isKo={isKo} />}
      </TelemetryBlock>
      <TelemetryBlock title={tr("응답 지연 · 24시간", "Latency · 24 hours")} failed={tr("응답 지연을 불러오지 못했어요", "Could not load latency")} read={latency} tr={tr}>
        {(data) => <LatencyHours data={data} tr={tr} isKo={isKo} />}
      </TelemetryBlock>
      <TelemetryBlock title={tr("도구 호출 · 14일", "Tool calls · 14 days")} failed={tr("도구 호출을 불러오지 못했어요", "Could not load tool calls")} read={tools} tr={tr}>
        {(data) => <ToolCalls key={data.agent_id} data={data} tr={tr} />}
      </TelemetryBlock>
    </AgentDetailSection>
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
