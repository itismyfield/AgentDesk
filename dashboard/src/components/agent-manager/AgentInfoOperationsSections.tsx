import { useId, useMemo, useState } from "react";
import { ChevronDown, X } from "lucide-react";
import type * as api from "../../api";
import type { AgentSkill, CronJob } from "../../api/client";
import { Badge } from "../../kit/free/badge-clean";
import { Button } from "../../kit/free/button-clean";
import { AgentTimeSplit, formatAgentDuration, type TimeSlice } from "../../kit/pro/agent-time-split";
import { CompactBreakdown } from "../../kit/pro/compact-breakdown";
import { LatencyRange, type LatencyPoint } from "../../kit/pro/latency-range";
import type { AuditLogEntry } from "../../types";
import { Cap, Chip } from "../common/KitPrimitives";
import type { Translator } from "./types";
import { formatDuration, formatSchedule, timeAgo } from "./AgentInfoCardModel";
import { AgentDetailSection, SectionEmpty, SectionErrorRetry, SectionLoading, type DetailFold } from "./AgentInfoCardSections";
import type { Read } from "./useAgentDetailData";

const TIMELINE_SOURCE: Record<string, { letter: string; color: string }> = {
  dispatch: { letter: "D", color: "var(--ok)" },
  session: { letter: "S", color: "var(--info)" },
  kanban: { letter: "K", color: "var(--accent)" },
};

const KST_OFFSET_MS = 9 * 3_600_000;
const TIMELINE_LATENCY_TARGET_MS = 60_000;
const MAX_LATENCY_BUCKETS = 16;

const cronDot = (job: CronJob) => (!job.enabled ? "var(--fg-faint)" : job.state?.lastStatus === "ok" ? "var(--ok)" : "var(--warn)");
const loadingText = (tr: Translator) => tr("불러오는 중...", "Loading...");
const pad2 = (value: number) => String(value).padStart(2, "0");

function sourceLabel(source: string, tr: Translator): string {
  if (source === "dispatch") return tr("디스패치 (dispatch)", "Dispatch");
  if (source === "session") return tr("세션 (session)", "Session");
  if (source === "kanban") return tr("칸반 (kanban)", "Kanban");
  return source;
}

const IDLE_QUEUE_STATUSES = new Set([
  "backlog",
  "todo",
  "ready",
  "pending",
  "queued",
  "archived",
  "inbox",
]);

function isExecutionDurationEvent(ev: api.TimelineEvent): ev is api.TimelineEvent & { duration_ms: number } {
  if (typeof ev.duration_ms !== "number" || !Number.isFinite(ev.duration_ms) || ev.duration_ms <= 0) {
    return false;
  }
  const normalizedStatus = (ev.status ?? "").trim().toLowerCase();
  return !IDLE_QUEUE_STATUSES.has(normalizedStatus);
}

function formatTimelineDuration(ms: number, isKo: boolean): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0ms";
  if (ms < 1_000) return `${Math.round(ms)}ms`;
  if (!isKo) return formatAgentDuration(ms);
  const totalSecs = Math.round(ms / 1_000);
  if (totalSecs < 60) return `${totalSecs}초`;
  const totalMins = Math.floor(totalSecs / 60);
  const remSecs = totalSecs % 60;
  if (totalMins < 60) return remSecs > 0 ? `${totalMins}분 ${remSecs}초` : `${totalMins}분`;
  const totalHours = Math.floor(totalMins / 60);
  const remMins = totalMins % 60;
  if (totalHours < 24) return remMins > 0 ? `${totalHours}시간 ${remMins}분` : `${totalHours}시간`;
  const days = Math.floor(totalHours / 24);
  const remHours = totalHours % 24;
  return remHours > 0 ? `${days}일 ${remHours}시간` : `${days}일`;
}

function formatTimelineEventStatus(status: string | null | undefined, tr: Translator): string {
  const raw = (status ?? "").trim();
  if (!raw) return "";
  const key = raw.toLowerCase();
  if (key === "completed" || key === "done" || key === "success") return tr("완료", raw);
  if (key === "in_progress" || key === "running" || key === "working") return tr("진행 중", raw);
  if (key === "disconnected" || key === "closed") return tr("연결 종료", raw);
  if (key === "connected" || key === "active") return tr("연결됨", raw);
  if (key === "idle") return tr("유휴", raw);
  if (key === "backlog") return tr("백로그", raw);
  if (key === "todo" || key === "ready") return tr("대기", raw);
  if (key === "review") return tr("리뷰", raw);
  if (key === "blocked") return tr("막힘", raw);
  if (key === "failed" || key === "error") return tr("실패", raw);
  if (key === "pending" || key === "queued" || key === "requested") return tr("대기 중", raw);
  return raw;
}

function percentile(sortedAsc: number[], q: number): number {
  if (sortedAsc.length === 0) return 0;
  if (sortedAsc.length === 1) return Math.round(sortedAsc[0]);
  const pos = (sortedAsc.length - 1) * q;
  const low = Math.floor(pos);
  const high = Math.ceil(pos);
  const weight = pos - low;
  return Math.round(sortedAsc[low] * (1 - weight) + sortedAsc[high] * weight);
}

/** Aggregates positive `duration_ms` timeline events by source (`dispatch`, `session`, `kanban`, etc.). */
export function buildTimelineTimeSlices(events: api.TimelineEvent[], tr: Translator): TimeSlice[] {
  const sums = new Map<string, number>();
  for (const ev of events) {
    if (!isExecutionDurationEvent(ev)) continue;
    const key = ev.source || "other";
    sums.set(key, (sums.get(key) ?? 0) + ev.duration_ms);
  }
  return Array.from(sums.entries())
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([source, ms]) => ({
      id: source,
      label: sourceLabel(source, tr),
      ms: Math.round(ms),
    }));
}

/** Buckets timed timeline events chronologically (KST day/hour/15m) and computes p50/p95 when >= 2 buckets exist. */
export function buildTimelineLatencyPoints(events: api.TimelineEvent[]): LatencyPoint[] {
  const timed = events
    .filter(
      (ev): ev is api.TimelineEvent & { duration_ms: number } =>
        isExecutionDurationEvent(ev) &&
        typeof ev.timestamp === "number" &&
        Number.isFinite(ev.timestamp) &&
        ev.timestamp > 0,
    )
    .map((ev) => ({
      ms: ev.timestamp < 1e11 ? ev.timestamp * 1000 : ev.timestamp,
      duration: ev.duration_ms,
    }))
    .sort((a, b) => a.ms - b.ms);

  if (timed.length < 2) return [];

  const toKstParts = (epochMs: number) => {
    const d = new Date(epochMs + KST_OFFSET_MS);
    const year = d.getUTCFullYear();
    const month = d.getUTCMonth() + 1;
    const date = d.getUTCDate();
    const hour = d.getUTCHours();
    const min = d.getUTCMinutes();
    return {
      dateKey: `${year}-${pad2(month)}-${pad2(date)}`,
      shortDate: `${month}/${date}`,
      hour,
      min,
    };
  };

  const firstParts = toKstParts(timed[0].ms);
  const lastParts = toKstParts(timed[timed.length - 1].ms);
  const sameDay = firstParts.dateKey === lastParts.dateKey;
  const spanMs = timed[timed.length - 1].ms - timed[0].ms;

  const bucketBy = (mode: "day" | "hour" | "quarter") => {
    const map = new Map<string, { label: string; values: number[] }>();
    for (const item of timed) {
      const p = toKstParts(item.ms);
      let key: string;
      let label: string;
      if (mode === "day") {
        key = p.dateKey;
        label = p.shortDate;
      } else if (mode === "hour") {
        key = `${p.dateKey}T${pad2(p.hour)}`;
        label = sameDay ? `${pad2(p.hour)}:00` : `${p.shortDate} ${pad2(p.hour)}:00`;
      } else {
        const q = Math.floor(p.min / 15) * 15;
        key = `${p.dateKey}T${pad2(p.hour)}:${pad2(q)}`;
        label = sameDay ? `${pad2(p.hour)}:${pad2(q)}` : `${p.shortDate} ${pad2(p.hour)}:${pad2(q)}`;
      }
      const existing = map.get(key);
      if (existing) {
        existing.values.push(item.duration);
      } else {
        map.set(key, { label, values: [item.duration] });
      }
    }
    return Array.from(map.values());
  };

  const candidates: Array<"day" | "hour" | "quarter"> =
    spanMs >= 36 * 3_600_000 ? ["day", "hour", "quarter"] : ["hour", "quarter"];

  let chosen: Array<{ label: string; values: number[] }> = [];
  for (const mode of candidates) {
    const grouped = bucketBy(mode);
    if (grouped.length >= 2) {
      chosen = grouped;
      break;
    }
  }

  if (chosen.length < 2) return [];

  return chosen.slice(-MAX_LATENCY_BUCKETS).map((bucket) => {
    const sorted = [...bucket.values].sort((a, b) => a - b);
    return {
      label: bucket.label,
      p50: percentile(sorted, 0.5),
      p95: percentile(sorted, 0.95),
      runs: sorted.length,
    };
  });
}

/** Skills: 30-day calls per skill with interactive drilldown (`onSelect`), plus agent-specific and shared skill lists. */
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

  const toggleSkill = (id: string) => setSelectedSkill((prev) => {
    const next = prev === id ? null : id;
    if (next && shared.some((s) => s.name === next)) setShowShared(true);
    return next;
  });

  const selectedCall = selectedSkill ? calls?.find((r) => r.id === selectedSkill) : undefined;
  const selectedOwn = selectedSkill ? own.find((s) => s.name === selectedSkill) : undefined;
  const selectedShared = selectedSkill ? shared.find((s) => s.name === selectedSkill) : undefined;
  const selectedMeta = selectedOwn ?? selectedShared;
  const visibleOwn = selectedSkill ? own.filter((s) => s.name === selectedSkill) : own;
  const visibleShared = selectedSkill ? shared.filter((s) => s.name === selectedSkill) : shared;

  return (
    <AgentDetailSection title={tr("스킬 · 30일 호출", "Skills · 30-day calls")} summary={fold.foldable && total !== undefined ? tr(`${total.toLocaleString()}회`, `${total.toLocaleString()} calls`) : undefined} fold={fold} testId="agent-detail-skills">
      {calls === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : calls === null ? (
        <SectionErrorRetry message={tr("호출 수를 불러오지 못했어요", "Could not load skill calls")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetryCalls} />
      ) : calls.length === 0 ? (
        <SectionEmpty>{tr("30일 동안 부른 스킬이 없어요", "No skill calls in 30 days")}</SectionEmpty>
      ) : (
        <CompactBreakdown
          items={calls.map((row) => ({ ...row, color: "var(--accent)" }))}
          title={tr("스킬별 호출", "Calls by skill")}
          totalLabel={tr("전체 호출", "All calls")}
          format={(value) => Math.round(value).toLocaleString()}
          selectedId={selectedSkill}
          onSelect={toggleSkill}
          hideFooter
          labels={{
            list: tr("스킬별 호출 수와 비중", "Calls and share by skill"),
            row: (label, value, share) => tr(`${label}, ${value}회, 전체의 ${share}`, `${label}, ${value} calls, ${share} of all`),
            summary: (name, amount) => `${name}: ${amount}`,
            empty: tr("30일 동안 부른 스킬이 없어요", "No skill calls in 30 days"),
            selectHint: tr("누르면 스킬 설명과 분류를 확인해요.", "Select to inspect skill details and filter."),
          }}
        />
      )}

      {selectedSkill ? (
        <div data-testid="agent-skill-drilldown" className="flex min-w-0 flex-col gap-1.5 rounded-(--r-md) border border-(--line-soft) bg-(--bg-2) px-3 py-2.5 text-xs leading-5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex min-w-0 flex-wrap items-center gap-1.5">
              <span className="font-mono font-semibold text-(--fg)">{selectedSkill}</span>
              <Chip tone={selectedOwn ? "accent" : selectedShared ? "info" : "neutral"}>
                {selectedOwn ? tr("전용 스킬", "Agent-specific") : selectedShared ? tr("공유 스킬", "Shared") : tr("기록 전용", "Logged call")}
              </Chip>
              {selectedCall ? <Cap className="tabular-nums">{tr(`30일 ${selectedCall.value.toLocaleString()}회`, `${selectedCall.value.toLocaleString()} calls in 30d`)}</Cap> : null}
            </div>
            <Button variant="ghost" size="sm" icon={<X size={13} aria-hidden />} onClick={() => setSelectedSkill(null)}>{tr("필터 해제", "Clear")}</Button>
          </div>
          {selectedMeta?.description ? <p className="m-0 text-(--fg-dim) [overflow-wrap:anywhere]">{selectedMeta.description}</p> : <Cap>{tr("등록된 상세 설명이 없는 스킬이에요.", "No registered description for this skill.")}</Cap>}
        </div>
      ) : null}

      {skills === undefined ? null : skills === null ? (
        <SectionErrorRetry message={tr("스킬 목록을 불러오지 못했어요", "Could not load skills")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetrySkills} />
      ) : own.length === 0 && shared.length === 0 ? (
        <SectionEmpty>{tr("등록된 스킬이 없습니다", "No skills")}</SectionEmpty>
      ) : (
        <div className="flex flex-col gap-2">
          {visibleOwn.length > 0 ? (
            <div>
              <Cap className="mb-1.5 block">{tr("전용 스킬", "Agent-specific")}</Cap>
              <ul className="m-0 flex list-none flex-wrap gap-1.5 p-0">
                {visibleOwn.map((skill) => (
                  <li key={skill.name} title={skill.description} className="max-w-full rounded-(--r-sm) bg-(--accent-soft) px-2 py-0.5 text-xs leading-5 text-(--fg) [overflow-wrap:anywhere]">{skill.name}</li>
                ))}
              </ul>
            </div>
          ) : null}
          {shared.length > 0 ? (
            <div className="flex flex-col items-start gap-1.5">
              <Button variant="ghost" size="sm" className="-ml-2" aria-expanded={showShared} aria-controls={showShared ? sharedId : undefined} iconRight={<ChevronDown aria-hidden size={14} className={`transition-transform motion-reduce:transition-none ${showShared ? "rotate-180" : ""}`} />} onClick={() => setShowShared((v) => !v)}>
                {`${tr("공유 스킬", "Shared")} (${visibleShared.length})`}
              </Button>
              {showShared && visibleShared.length > 0 ? (
                <ul id={sharedId} className="m-0 flex list-none flex-wrap gap-1.5 p-0">
                  {visibleShared.map((skill) => (
                    <li key={skill.name} title={skill.description} className="max-w-full rounded-(--r-sm) px-2 py-0.5 text-xs leading-5 text-(--fg-muted) shadow-[inset_0_0_0_1px_var(--line-soft)] [overflow-wrap:anywhere]">{skill.name}</li>
                  ))}
                </ul>
              ) : null}
            </div>
          ) : null}
        </div>
      )}
    </AgentDetailSection>
  );
}

/** Activity, read when opened: the card, dispatch and session timeline, then recent audited changes. */
export function AgentActivitySection({ tr, isKo, fold, timeline, audit, onRetryTimeline, onRetryAudit }: {
  tr: Translator; isKo: boolean; fold: DetailFold;
  timeline: Read<api.TimelineEvent[]>; audit: Read<AuditLogEntry[]>;
  onRetryTimeline?: () => void; onRetryAudit?: () => void;
}) {
  const timeSlices = useMemo(
    () => (Array.isArray(timeline) ? buildTimelineTimeSlices(timeline, tr) : []),
    [timeline, tr],
  );
  const latencyPoints = useMemo(
    () => (Array.isArray(timeline) ? buildTimelineLatencyPoints(timeline) : []),
    [timeline],
  );
  const splitTitle = tr("소스별 누적 소요시간", "Cumulative duration by source");
  const latencyTitle = tr("최근 타임라인 소요시간 p50–p95", "Recent timeline duration p50–p95");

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
        <>
          {timeSlices.length > 0 || latencyPoints.length >= 2 ? (
            <div
              data-testid="agent-timeline-metrics"
              className="flex min-w-0 flex-col gap-2.5 [&_.aui-agent-time-split]:h-auto! [&_.aui-agent-time-split]:max-w-none! [&_.aui-agent-time-split-frame]:gap-2.5! [&_.aui-agent-time-split-frame]:p-3! [&_.aui-agent-time-split-total]:text-xl! [&_.aui-latency-range]:h-auto! [&_.aui-latency-range]:max-w-none! [&_.aui-latency-range-frame]:gap-2.5! [&_.aui-latency-range-frame]:p-3! [&_.aui-latency-range-latest-val]:text-xl!"
            >
              {timeSlices.length > 0 ? (
                <div data-testid="agent-timeline-time-split" className="min-w-0">
                  <AgentTimeSplit
                    slices={timeSlices}
                    ticks={48}
                    title={splitTitle}
                    formatDuration={(ms) => formatTimelineDuration(ms, isKo)}
                    labels={{
                      title: splitTitle,
                      actionLabel: tr("열기", "Open"),
                      liveBadge: tr("실시간", "Live"),
                      empty: tr("집계된 소요시간이 없어요.", "No recorded duration."),
                      otherLabel: (count) => tr(`기타 (${count})`, `Other (${count})`),
                    }}
                  />
                </div>
              ) : null}
              {latencyPoints.length >= 2 ? (
                <div data-testid="agent-timeline-latency-range" className="min-w-0">
                  <LatencyRange
                    points={latencyPoints}
                    target={TIMELINE_LATENCY_TARGET_MS}
                    title={latencyTitle}
                    formatMs={(ms) => formatTimelineDuration(ms, isKo)}
                    labels={{
                      title: latencyTitle,
                      actionLabel: tr("열기", "Open"),
                      latestPrefix: tr("최근 구간 p50–p95", "Latest p50–p95"),
                      targetPrefix: tr("기준", "Target"),
                      withinTarget: tr("p95 기준 이내", "Within p95 target"),
                      empty: tr("집계된 소요시간 구간이 없어요.", "No duration buckets recorded."),
                      chartAria: tr("구간별 p50–p95 소요시간 차트", "Bucketed p50–p95 duration chart"),
                      overTargetCount: (count) => tr(`기준 초과 ${count}구간`, `${count} buckets above target`),
                      pointDetail: (time, p50, p95, runs, overTarget) => {
                        const runsPart =
                          typeof runs === "number" && Number.isFinite(runs)
                            ? tr(` · ${runs}건`, ` · ${runs} runs`)
                            : "";
                        const overPart = overTarget ? tr(" · 기준 초과", " · above target") : "";
                        return `${time} · p50 ${p50} – p95 ${p95}${runsPart}${overPart}`;
                      },
                    }}
                  />
                </div>
              ) : null}
            </div>
          ) : null}
          <ul className="m-0 flex max-h-64 list-none flex-col gap-2 overflow-y-auto overscroll-contain p-0">
            {timeline.map((event) => {
              const source = TIMELINE_SOURCE[event.source] ?? TIMELINE_SOURCE.kanban;
              const showDuration = isExecutionDurationEvent(event);
              const duration = showDuration ? formatTimelineDuration(event.duration_ms, isKo) : null;
              return (
                <li key={`${event.source}-${event.id}`} className="flex items-start gap-2 text-xs">
                  <span aria-hidden className="mt-0.5 flex size-4 shrink-0 items-center justify-center rounded-full text-[10px] font-bold" style={{ background: `color-mix(in oklch, ${source.color} 18%, transparent)`, color: source.color }}>{source.letter}</span>
                  <div className="min-w-0 flex-1">
                    <div className="text-[13px] leading-5 text-(--fg) [overflow-wrap:anywhere]">{event.title}</div>
                    <div className="flex flex-wrap gap-x-2 text-(--fg-muted)">
                      <span className="tabular-nums">{timeAgo(event.timestamp, isKo)}</span>
                      <span>{formatTimelineEventStatus(event.status, tr)}</span>
                      {duration ? <span className="tabular-nums">{duration}</span> : null}
                      {event.detail && "issue" in event.detail ? <span>#{String(event.detail.issue)}</span> : null}
                    </div>
                  </div>
                </li>
              );
            })}
          </ul>
        </>
      )}
      <Cap className="mt-2">{tr("최근 변경", "Recent changes")}</Cap>
      {audit === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : audit === null ? (
        <SectionErrorRetry message={tr("변경 로그를 불러오지 못했어요", "Could not load audit changes")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetryAudit} />
      ) : audit.length === 0 ? (
        <SectionEmpty>{tr("관련 변경 로그가 없습니다", "No related audit logs")}</SectionEmpty>
      ) : (
        <ul className="m-0 flex list-none flex-col gap-2 p-0">
          {audit.map((log) => (
            <li key={log.id} className="min-w-0 text-[13px] leading-5">
              <div className="text-(--fg)">{log.summary}</div>
              <div className="text-xs text-(--fg-muted)">{log.action} · <span className="tabular-nums">{timeAgo(log.created_at, isKo)}</span></div>
            </li>
          ))}
        </ul>
      )}
    </AgentDetailSection>
  );
}

/** Cron jobs, read when opened; the count shows once read. */
export function AgentCronSection({ tr, isKo, fold, jobs, onRetry }: { tr: Translator; isKo: boolean; fold: DetailFold; jobs: Read<CronJob[]>; onRetry?: () => void }) {
  return (
    <AgentDetailSection title={tr("시스템 공용 크론", "System-wide cron")} summary={jobs ? jobs.length : undefined} fold={fold} testId="agent-detail-cron">
      {jobs === undefined ? (
        <SectionLoading label={loadingText(tr)} />
      ) : jobs === null ? (
        <SectionErrorRetry message={tr("크론을 불러오지 못했어요", "Could not load cron jobs")} retryLabel={tr("다시 시도", "Retry")} onRetry={onRetry} />
      ) : jobs.length === 0 ? (
        <SectionEmpty>{tr("등록된 크론 작업이 없습니다", "No cron jobs")}</SectionEmpty>
      ) : (
        <ul className="m-0 flex list-none flex-col gap-2 p-0">
          {jobs.map((job) => (
            <li key={job.id} className="flex min-w-0 items-start gap-2.5 text-[13px] leading-5">
              <span aria-hidden className="mt-1.5 size-2 shrink-0 rounded-full" style={{ background: cronDot(job) }} />
              <div className="min-w-0 flex-1">
                <div className="truncate font-medium text-(--fg)" title={job.name}>{job.name}</div>
                <div className="flex flex-wrap items-center gap-x-2 text-xs text-(--fg-muted)">
                  <span className="font-mono">{formatSchedule(job.schedule, isKo)}</span>
                  {job.state?.lastRunAtMs ? <span className="tabular-nums">{tr("최근:", "Last:")} {timeAgo(job.state.lastRunAtMs, isKo)}{job.state.lastDurationMs != null && ` (${formatDuration(job.state.lastDurationMs)})`}</span> : null}
                </div>
              </div>
              {!job.enabled ? <Badge tone="neutral">{tr("비활성", "Off")}</Badge> : null}
            </li>
          ))}
        </ul>
      )}
    </AgentDetailSection>
  );
}
