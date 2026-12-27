import type { RoutineRecord, RoutineRunRecord, RoutineStatus } from "../../api";
import { ApiRequestError } from "../../api/httpClient";
import type { TFunction } from "./model";

export type RoutineFilter = "all" | RoutineStatus;

export const ROUTINE_FILTERS: RoutineFilter[] = ["all", "enabled", "paused", "detached"];

export function parseTime(value: string | null | undefined): number | null {
  if (!value) return null;
  const time = Date.parse(value);
  return Number.isFinite(time) ? time : null;
}

function compareMaybeTime(left: number | null, right: number | null): number {
  if (left == null && right == null) return 0;
  if (left == null) return 1;
  if (right == null) return -1;
  return left - right;
}

export function sortRoutinesChronologically(
  routines: RoutineRecord[],
): RoutineRecord[] {
  return [...routines].sort((left, right) => {
    const dueCompare = compareMaybeTime(
      parseTime(left.next_due_at),
      parseTime(right.next_due_at),
    );
    if (dueCompare !== 0) return dueCompare;

    const lastRunCompare = compareMaybeTime(
      parseTime(right.last_run_at),
      parseTime(left.last_run_at),
    );
    if (lastRunCompare !== 0) return lastRunCompare;

    return left.name.localeCompare(right.name);
  });
}

function pad2(value: number): string {
  return value.toString().padStart(2, "0");
}

function parseNumberList(value: string, min: number, max: number): number[] | null {
  const numbers = value.split(",").map((part) => Number(part));
  if (
    numbers.length === 0 ||
    numbers.some((number) => !Number.isInteger(number) || number < min || number > max)
  ) {
    return null;
  }
  return numbers;
}

function parseNumberRange(value: string, min: number, max: number): [number, number] | null {
  const match = value.match(/^(\d+)-(\d+)$/);
  if (!match) return null;
  const start = Number(match[1]);
  const end = Number(match[2]);
  if (
    !Number.isInteger(start) ||
    !Number.isInteger(end) ||
    start < min ||
    end > max ||
    start > end
  ) {
    return null;
  }
  return [start, end];
}

function weekdayLabel(
  dayOfWeek: string,
  language: "ko" | "en" | "ja" | "zh",
): string | null {
  const weekday = dayOfWeek === "7" ? 0 : Number(dayOfWeek);
  if (!Number.isInteger(weekday) || weekday < 0 || weekday > 6) return null;
  const labels = {
    ko: ["일요일", "월요일", "화요일", "수요일", "목요일", "금요일", "토요일"],
    en: ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"],
    ja: ["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"],
    zh: ["周日", "周一", "周二", "周三", "周四", "周五", "周六"],
  };
  return labels[language][weekday];
}

export function describeRoutineSchedule(
  schedule: string | null,
  language: "ko" | "en" | "ja" | "zh",
): string {
  const trimmed = schedule?.trim();
  if (!trimmed) return language === "ko" ? "정기 예약 없음" : "Manual run";
  const every = trimmed.match(/^@?every\s+(\d+)\s*(s(?:ecs?|econds?)?|m(?:ins?|inutes?)?|h(?:rs?|ours?)?|d(?:ays?)?)$/i);
  if (every && Number(every[1]) > 0) {
    const unit = every[2][0].toLowerCase();
    const label = ({ s: "초", m: "분", h: "시간", d: "일" } as Record<string, string>)[unit];
    return language === "ko" ? `${Number(every[1])}${label}마다` : `Every ${every[1]}${unit}`;
  }

  const parts = trimmed.split(/\s+/);
  if (parts.length === 5) {
    const [minute, hour, dayOfMonth, month, dayOfWeek] = parts;
    const hourNum = Number(hour);
    const minuteNum = Number(minute);
    if (hour === "*" && dayOfMonth === "*" && month === "*" && dayOfWeek === "*") {
      const step = Number(minute.match(/^\*\/(\d+)$/)?.[1]);
      if (step > 0 && 60 % step === 0) return language === "ko" ? `${step}분마다` : `Every ${step}m`;
      if (minute === "*") return language === "ko" ? "매분" : "Every minute";
      if (Number.isInteger(minuteNum) && minuteNum >= 0 && minuteNum < 60) {
        return language === "ko" ? (minuteNum ? `매시 ${minuteNum}분` : "매시 정각") : `Hourly at :${pad2(minuteNum)}`;
      }
    }
    const hourStep = hour.match(/^\*\/(\d+)$/);
    const minuteList = parseNumberList(minute, 0, 59);
    const hourRange = parseNumberRange(hour, 0, 23);
    if (
      hourStep &&
      Number.isInteger(minuteNum) &&
      minuteNum >= 0 &&
      minuteNum <= 59 &&
      dayOfMonth === "*" &&
      month === "*" &&
      dayOfWeek === "*"
    ) {
      const value = Number(hourStep[1]);
      if (Number.isInteger(value) && value > 0 && value <= 23 && 24 % value === 0) {
        if (minuteNum === 0) {
          return language === "ko"
            ? `${value}시간마다 정각`
            : language === "ja"
              ? `${value}時間ごとの正時`
              : language === "zh"
                ? `每 ${value} 小时整点`
                : `Every ${value}h on the hour`;
        }
        const minuteLabel = pad2(minuteNum);
        return language === "ko"
          ? `${value}시간마다 ${minuteLabel}분`
          : language === "ja"
            ? `${value}時間ごと ${minuteLabel}分`
            : language === "zh"
              ? `每 ${value} 小时 ${minuteLabel} 分`
              : `Every ${value}h at :${minuteLabel}`;
      }
    }
    if (
      minuteList &&
      minuteList.length > 1 &&
      hourRange &&
      dayOfMonth === "*" &&
      month === "*" &&
      dayOfWeek === "*"
    ) {
      const [startHour, endHour] = hourRange;
      const sortedMinutes = [...minuteList].sort((left, right) => left - right);
      const interval =
        sortedMinutes.length === 2
          ? sortedMinutes[1] - sortedMinutes[0]
          : null;
      const startClock = `${pad2(startHour)}:${pad2(sortedMinutes[0])}`;
      const endClock = `${pad2(endHour)}:${pad2(sortedMinutes[sortedMinutes.length - 1])}`;
      const rangeLabel =
        language === "ko"
          ? `매일 ${startClock}~${endClock}`
          : language === "ja"
            ? `毎日 ${startClock}〜${endClock}`
            : language === "zh"
              ? `每天 ${startClock}~${endClock}`
              : `Daily ${startClock}-${endClock}`;
      if (interval && (startHour === endHour || interval === 30)) {
        return language === "ko"
          ? `${rangeLabel}, ${interval}분마다`
          : language === "ja"
            ? `${rangeLabel}、${interval}分ごと`
            : language === "zh"
              ? `${rangeLabel}，每 ${interval} 分钟`
              : `${rangeLabel}, every ${interval}m`;
      }
      if (language !== "ko") return rangeLabel;
    }
    if (
      Number.isInteger(hourNum) &&
      Number.isInteger(minuteNum) &&
      hourNum >= 0 &&
      hourNum <= 23 &&
      minuteNum >= 0 &&
      minuteNum <= 59 &&
      dayOfMonth === "*" &&
      month === "*"
    ) {
      const clock = `${pad2(hourNum)}:${pad2(minuteNum)}`;
      if (dayOfWeek === "*") {
        return language === "ko" ? `매일 ${clock}` : `Daily ${clock}`;
      }
      if (dayOfWeek === "1-5") {
        return language === "ko" ? `평일 ${clock}` : `Weekdays ${clock}`;
      }
      const weekday = weekdayLabel(dayOfWeek, language);
      if (weekday) {
        return language === "ko"
          ? `매주 ${weekday} ${clock}`
          : language === "ja"
            ? `毎週${weekday} ${clock}`
            : language === "zh"
              ? `每${weekday} ${clock}`
              : `Every ${weekday} ${clock}`;
      }
    }
  }

  return language === "ko" ? "예약 실행" : trimmed;
}

export function seoulSchedule(routine: RoutineRecord) {
  return !routine.schedule_timezone || routine.schedule_timezone === "Asia/Seoul";
}

export function routineSchedule(routine: RoutineRecord, language: "ko" | "en" | "ja" | "zh") {
  if (language === "ko") {
    if (!routine.schedule && routine.next_due_at) return "지정 시각";
    if (routine.schedule && !seoulSchedule(routine)) return "예약 실행";
  }
  return describeRoutineSchedule(routine.schedule, language);
}

export function statusTone(routine: RoutineRecord): "info" | "success" | "warn" | "neutral" | "danger" {
  if (isRoutineRunning(routine)) return "info";
  if (routine.status === "enabled") return "success";
  if (routine.status === "paused" || routine.status === "detached") return "neutral";
  return "danger";
}

export function canChangeRoutine(routine: RoutineRecord): boolean {
  return (routine.status === "enabled" || routine.status === "paused") &&
    !["completed", "expired", "screen"].includes(routine.pause_reason ?? "");
}

export function statusLabel(routine: RoutineRecord, t: TFunction): string {
  if (isRoutineRunning(routine)) {
    return t({ ko: "실행 중", en: "Running", ja: "実行中", zh: "运行中" });
  }
  if (routine.status === "enabled") {
    return t({ ko: "켜짐", en: "Active", ja: "有効", zh: "活跃" });
  }
  if (routine.status === "paused") {
    if (routine.pause_reason === "completed") return t({ ko: "완료", en: "Completed", ja: "完了", zh: "已完成" });
    if (routine.pause_reason === "expired") return t({ ko: "만료", en: "Expired", ja: "期限切れ", zh: "已过期" });
    if (routine.pause_reason === "screen") return t({ ko: "화면 대기", en: "Waiting for screen", ja: "画面待ち", zh: "等待屏幕" });
    if (routine.pause_reason === "decision") return t({ ko: "결정 대기", en: "Awaiting decision", ja: "決定待ち", zh: "等待决定" });
    return t({ ko: "일시정지", en: "Paused", ja: "一時停止", zh: "已暂停" });
  }
  if (routine.status === "detached") {
    return t({ ko: "연결 해제", en: "Detached", ja: "切り離し", zh: "已分离" });
  }
  return t({ko:"상태 확인 중", en:routine.status, ja:routine.status, zh:routine.status});
}

export function runStatusTone(status: string | null | undefined): "info" | "success" | "warn" | "neutral" | "danger" {
  if (status === "succeeded" || status === "completed") return "success";
  if (status === "running") return "info";
  if (status === "failed" || status === "error" || status === "interrupted") return "danger";
  return "neutral";
}

export function runInputQueued(run: Partial<Pick<RoutineRunRecord, "status" | "action" | "result_json">> | null | undefined): boolean {
  const result = run?.result_json;
  return run?.status === "succeeded" && run.action === "agent" &&
    typeof result === "object" && result != null && "reason" in result &&
    result.reason === "input_enqueued";
}

export function runSummaryLabel(run: Parameters<typeof runInputQueued>[0], t: TFunction): string {
  return runInputQueued(run)
    ? t({ ko: "보냄", en: "Input queued", ja: "入力をキューに追加済み", zh: "输入已入队" })
    : runStatusLabel(run?.status, t);
}

export function runStatusLabel(status: string | null | undefined, t: TFunction): string {
  if (!status) return t({ko:"아직 실행 전", en:"No runs yet", ja:"未実行", zh:"尚未运行"});
  switch (status) {
    case "completed":
    case "succeeded":
      return t({ ko: "완료", en: "Succeeded", ja: "前回成功", zh: "最近成功" });
    case "error":
    case "failed":
      return t({ ko: "실패", en: "Failed", ja: "前回失敗", zh: "最近失败" });
    case "skipped":
      return t({ ko: "건너뜀", en: "Skipped", ja: "前回スキップ", zh: "最近跳过" });
    case "running":
      return t({ ko: "실행 중", en: "Running", ja: "前回実行中", zh: "最近运行中" });
    case "paused":
      return t({ ko: "일시정지", en: "Paused", ja: "前回一時停止", zh: "最近暂停" });
    case "interrupted":
      return t({ ko: "중단", en: "Interrupted", ja: "前回中断", zh: "最近中断" });
    default:
      return t({
        ko: "상태 확인 중",
        en: `Last ${status}`,
        ja: `前回${status}`,
        zh: `最近 ${status}`,
      });
  }
}

export function formatDateTime(value: string | null, localeTag: string): string {
  const time = parseTime(value);
  if (time == null) return "-";
  return new Date(time).toLocaleString(localeTag, {
    hour12: false,
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    timeZone: "Asia/Seoul",
  });
}

export function formatRelative(value: string | number | null, localeTag: string, now = Date.now()): string | null {
  const time = typeof value === "number" ? value : parseTime(value);
  if (time == null) return null;
  const diffMs = time - now;
  const absMs = Math.abs(diffMs);
  const formatter = new Intl.RelativeTimeFormat(localeTag, { numeric: "auto" });
  if (absMs < 60_000) return formatter.format(Math.round(diffMs / 1_000), "second");
  if (absMs < 3_600_000) return formatter.format(Math.round(diffMs / 60_000), "minute");
  if (absMs < 86_400_000) return formatter.format(Math.round(diffMs / 3_600_000), "hour");
  return formatter.format(Math.round(diffMs / 86_400_000), "day");
}

export function filterLabel(filter: RoutineFilter, t: TFunction): string {
  switch (filter) {
    case "enabled":
      return t({ ko: "켜짐", en: "Active", ja: "有効", zh: "活跃" });
    case "paused":
      return t({ ko: "일시정지", en: "Paused", ja: "一時停止", zh: "已暂停" });
    case "detached":
      return t({ ko: "연결 해제", en: "Detached", ja: "切り離し", zh: "分离" });
    case "all":
    default:
      return t({ ko: "전체", en: "All", ja: "すべて", zh: "全部" });
  }
}

export function storedRoutineName(routine: RoutineRecord) {
  const stem = routine.script_ref?.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "");
  return routine.name.trim() === stem ? "" : routine.name.trim();
}

export function routineDisplay(routine: RoutineRecord | undefined, t: TFunction) {
  const korean = t({ ko: "ko", en: "en", ja: "ja", zh: "zh" }) === "ko";
  const usable = (text?: string | null) => text && (!korean || /[가-힣]/.test(text)) ? text.trim() : "";
  const name = routine && usable(korean ? storedRoutineName(routine) : routine.name);
  const saved = usable(routine?.description);
  const script = usable(routine?.script_description);
  const title = name || script || saved || t({ ko: "이름을 정하지 않은 루틴", en: "Unnamed routine", ja: "名前のないルーチン", zh: "未命名例程" });
  const description = saved || script || t({ ko: "설명을 입력해 주세요", en: "Add a description", ja: "説明を入力してください", zh: "请输入说明" });
  return { title, description: title === description ? "" : description };
}

export function skipReason(run: Pick<RoutineRunRecord, "id" | "result_json">, routine: RoutineRecord | undefined, t: TFunction) {
  const reasons = new Map([
    ["already_triggered_today", t({ko:"오늘은 이미 실행했어요", en:"Already ran today", ja:"本日は実行済みです", zh:"今天已运行"})],
    ["before_daily_slot", t({ko:"오늘 실행할 시각이 아직 되지 않았어요", en:"Not due yet today", ja:"今日の実行時刻の前です", zh:"还未到今天的运行时间"})],
    ["delivery_unconfirmed", t({ko:"앞선 요청이 전달됐는지 확인되지 않았어요", en:"Previous delivery unconfirmed", ja:"前の配信は未確認です", zh:"上次发送尚未确认"})],
    ["same_detection", t({ ko: "새로 감지된 내용이 없어요", en: "Nothing new detected", ja: "新しい情報はありません", zh: "未检测到新内容" })],
  ]);
  function translate(code: string) {
    if (/^not_detected(?:\s*:\s*exited\s+1)?$/.test(code)) {
      return t({ ko: "실행 조건에 맞는 항목을 찾지 못했어요", en: "No matching items found", ja: "実行条件に合う項目がありません", zh: "未找到符合运行条件的项目" });
    }
    if (/^not_detected\s*:/.test(code)) {
      return t({ ko: "실행 조건을 확인하지 못했어요", en: "Could not check the trigger", ja: "実行条件を確認できませんでした", zh: "无法检查运行条件" });
    }
    return reasons.get(code);
  }
  const result = run.result_json;
  const code = isRecord(result) && typeof result.reason === "string" ? result.reason.trim() : "";
  const latest = routine?.last_run?.id === run.id && routine.last_run.status === "skipped";
  const reason = code || (latest ? routine.last_result?.trim() : "");
  return translate(reason ?? "") ?? (/[가-힣]/.test(code) ? code : t({ko:"기록된 사유를 확인할 수 없어요", en:"Reason unavailable", ja:"理由は不明です", zh:"原因不明"}));
}

export function routineEditRefusal(cause: unknown, t: TFunction): string | null {
  if (!(cause instanceof ApiRequestError) || ![400, 409, 422].includes(cause.status)) return null;
  const detail = isRecord(cause.body) && typeof cause.body.error === "string" ? cause.body.error : "";
  if (detail.includes("cannot deliver a prompt")) {
    const text = "This routine sends a prompt, so it cannot run as script only.";
    return t({ ko: "담당에게 지시문을 보내는 루틴이라 '스크립트만 실행'으로 바꿀 수 없어요.", en: text, ja: text, zh: text });
  }
  if (detail.includes("routines_wake_lifecycle_check")) {
    const text = "Watch and one-time routines must send to an agent. Choose thread or channel.";
    return t({ ko: "조건을 지켜보거나 한 번만 실행하는 루틴은 담당에게 보내야 해요. 스레드나 채널을 골라 주세요.", en: text, ja: text, zh: text });
  }
  return detail ? t({ ko: `서버가 받지 않았어요. 이유: ${detail}`, en: `Refused: ${detail}`, ja: `Refused: ${detail}`, zh: `Refused: ${detail}` }) : null;
}

export function runFailureReason(error: string, t: TFunction): string {
  const reasons: Record<string, [string, string]> = {
    routine_tick_exception: ["스크립트를 실행하다 오류가 나서 멈췄어요.", "The script stopped with an error."],
    agent_action_forbidden: ["'스크립트만 실행' 방식이라 담당에게 보낼 수 없어요.", "Script-only routines cannot send to an agent."],
    "interrupted by expired routine lease": ["실행 중에 연결이 끊겨 끝내지 못했어요.", "The run was interrupted before it finished."],
  };
  const [ko, en] = reasons[error.trim()] ?? [error.trim(), error.trim()];
  return t({ ko, en, ja: en, zh: en });
}

export function previewValue(value: unknown, fallback = "-"): string {
  if (value === null || value === undefined || value === "") return fallback;
  const raw = typeof value === "string" ? value : JSON.stringify(value, null, 2);
  if (!raw) return fallback;
  return raw.length > 520 ? `${raw.slice(0, 520)}...` : raw;
}

type RoutineRunResultFact = {
  key: string;
  value: string;
  mono?: boolean;
};

type RoutineRunResultNote = {
  key: string;
  value: string;
};

export interface RoutineRunResultSummary {
  summary: string | null;
  assistantPreview: string | null;
  facts: RoutineRunResultFact[];
  notes: RoutineRunResultNote[];
  rawPreview: string | null;
  structured: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function compactResultText(value: string, maxChars = 240): string {
  const trimmed = value.trim().replace(/\r/g, "");
  if (!trimmed) return "";
  const text = trimmed.replace(/\n{3,}/g, "\n\n");
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars)}...`;
}

function resultString(value: unknown, maxChars = 160): string | null {
  if (value === null || value === undefined || value === "") return null;
  if (typeof value === "string") return compactResultText(value, maxChars);
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  const raw = JSON.stringify(value);
  return raw ? compactResultText(raw, maxChars) : null;
}

function firstResultString(
  record: Record<string, unknown>,
  keys: string[],
  maxChars?: number,
): string | null {
  for (const key of keys) {
    const text = resultString(record[key], maxChars);
    if (text) return text;
  }
  return null;
}

function formatDurationMs(value: unknown): string | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < 1_000) return `${Math.round(value)}ms`;
  return `${(value / 1_000).toFixed(value < 10_000 ? 1 : 0)}s`;
}

export function summarizeRoutineRunResult(
  result: unknown,
): RoutineRunResultSummary {
  if (!isRecord(result)) {
    const text = resultString(result, 360);
    return {
      summary: text,
      assistantPreview: null,
      facts: [],
      notes: [],
      rawPreview: null,
      structured: Boolean(text),
    };
  }

  const facts: RoutineRunResultFact[] = [];
  const notes: RoutineRunResultNote[] = [];
  const addFact = (key: string, value: string | null, mono = false) => {
    if (value) facts.push({ key, value, mono });
  };
  const addNote = (key: string, value: string | null) => {
    if (value) notes.push({ key, value });
  };

  const summary = firstResultString(
    result,
    ["outcome_summary", "summary", "reason", "error"],
    280,
  );
  const assistantPreview = firstResultString(
    result,
    ["assistant_message_preview"],
    420,
  );

  addFact("status", firstResultString(result, ["status"], 80));
  addFact("agent", firstResultString(result, ["agent_id"], 80));
  addFact("failed_agent", firstResultString(result, ["failed_agent_id"], 80));
  addFact("attempt", firstResultString(result, ["attempt_kind"], 80));
  addFact("retry_count", firstResultString(result, ["retry_count"], 40));
  addFact("next_retry", firstResultString(result, ["next_retry_at"], 80));
  addFact("provider", firstResultString(result, ["provider"], 80));
  addFact("turn", firstResultString(result, ["turn_id"], 80), true);
  addFact("duration", formatDurationMs(result.duration_ms));
  addFact("evidence", firstResultString(result, ["completion_evidence"], 80));
  addFact("terminal", firstResultString(result, ["turn_terminal_status"], 80));
  addFact("mode", firstResultString(result, ["mode"], 80));
  addFact("agent_status", firstResultString(result, ["agentStatus", "agent_status"], 80));
  addFact("idle", firstResultString(result, ["isIdle", "is_idle"], 40));
  addFact("heartbeat", firstResultString(result, ["heartbeatCount", "heartbeat_count"], 40));
  addFact("checked", firstResultString(result, ["checkedAt", "checked_at"], 80));
  addFact("reviews", firstResultString(result, ["review_count"], 40));
  addFact("approved", firstResultString(result, ["approved_count"], 40));
  addFact("skipped", firstResultString(result, ["skipped"], 40));
  addFact("skipped_approved", firstResultString(result, ["skipped_approved"], 40));
  addFact("skipped_quality", firstResultString(result, ["skipped_quality_gate"], 40));
  addFact("observations", firstResultString(result, ["observation_count"], 40));
  addFact("active_candidates", firstResultString(result, ["active_candidate_count"], 40));
  addFact("recommendations_today", firstResultString(result, ["recommendations_today"], 40));
  addFact("reopt", firstResultString(result, ["reopt_count"], 40));
  addFact("target", firstResultString(result, ["targetKey", "target_key"], 80));
  addFact("summary_count", firstResultString(result, ["summaryCount", "summary_count"], 40));

  addNote("decision", firstResultString(result, ["decision_summary"], 260));
  addNote("evidence", firstResultString(result, ["top_evidence_summary"], 260));
  addNote("suppression", firstResultString(result, ["suppression_summary"], 260));
  addNote("scoring", firstResultString(result, ["scoring_summary"], 260));

  const structured = Boolean(summary || assistantPreview || facts.length || notes.length);
  return {
    summary,
    assistantPreview,
    facts,
    notes,
    rawPreview: previewValue(result, ""),
    structured,
  };
}

export function runResultFactLabel(key: string, t: TFunction): string {
  switch (key) {
    case "status":
      return t({ ko: "상태", en: "Status", ja: "状態", zh: "状态" });
    case "agent":
      return t({ ko: "agent", en: "Agent", ja: "agent", zh: "agent" });
    case "failed_agent":
      return t({ ko: "실패 agent", en: "Failed agent", ja: "失敗agent", zh: "失败 agent" });
    case "attempt":
      return t({ ko: "시도", en: "Attempt", ja: "試行", zh: "尝试" });
    case "retry_count":
      return t({ ko: "재시도", en: "Retries", ja: "リトライ", zh: "重试" });
    case "next_retry":
      return t({ ko: "다음 재시도", en: "Next retry", ja: "次回リトライ", zh: "下次重试" });
    case "provider":
      return t({ ko: "provider", en: "Provider", ja: "provider", zh: "provider" });
    case "turn":
      return t({ ko: "turn", en: "Turn", ja: "turn", zh: "turn" });
    case "duration":
      return t({ ko: "소요", en: "Duration", ja: "所要時間", zh: "耗时" });
    case "evidence":
      return t({ ko: "완료 근거", en: "Evidence", ja: "完了根拠", zh: "完成依据" });
    case "terminal":
      return t({ ko: "종료 상태", en: "Terminal", ja: "終了状態", zh: "终止状态" });
    case "mode":
      return t({ ko: "모드", en: "Mode", ja: "モード", zh: "模式" });
    case "agent_status":
      return t({ ko: "agent 상태", en: "Agent status", ja: "agent状態", zh: "agent 状态" });
    case "idle":
      return t({ ko: "idle", en: "Idle", ja: "idle", zh: "idle" });
    case "heartbeat":
      return t({ ko: "heartbeat", en: "Heartbeat", ja: "heartbeat", zh: "heartbeat" });
    case "checked":
      return t({ ko: "확인 시각", en: "Checked", ja: "確認時刻", zh: "检查时间" });
    case "reviews":
      return t({ ko: "검토", en: "Reviews", ja: "レビュー", zh: "审查" });
    case "approved":
      return t({ ko: "승인", en: "Approved", ja: "承認", zh: "批准" });
    case "skipped":
      return t({ ko: "스킵", en: "Skipped", ja: "スキップ", zh: "跳过" });
    case "skipped_approved":
      return t({ ko: "이미 승인", en: "Already approved", ja: "承認済み", zh: "已批准" });
    case "skipped_quality":
      return t({ ko: "품질 게이트", en: "Quality gate", ja: "品質ゲート", zh: "质量门" });
    case "observations":
      return t({ ko: "관찰", en: "Observations", ja: "観察", zh: "观测" });
    case "active_candidates":
      return t({ ko: "활성 후보", en: "Active candidates", ja: "有効候補", zh: "活跃候选" });
    case "recommendations_today":
      return t({ ko: "오늘 추천", en: "Recommendations today", ja: "今日の推薦", zh: "今日推荐" });
    case "reopt":
      return t({ ko: "재최적화", en: "Reopt", ja: "再最適化", zh: "重新优化" });
    case "target":
      return t({ ko: "대상", en: "Target", ja: "対象", zh: "目标" });
    case "summary_count":
      return t({ ko: "요약 횟수", en: "Summary count", ja: "要約回数", zh: "摘要次数" });
    default:
      return key;
  }
}

export function runResultNoteLabel(key: string, t: TFunction): string {
  switch (key) {
    case "decision":
      return t({ ko: "판단", en: "Decision", ja: "判断", zh: "判断" });
    case "evidence":
      return t({ ko: "근거", en: "Evidence", ja: "根拠", zh: "依据" });
    case "suppression":
      return t({ ko: "억제", en: "Suppression", ja: "抑制", zh: "抑制" });
    case "scoring":
      return t({ ko: "스코어링", en: "Scoring", ja: "スコアリング", zh: "评分" });
    default:
      return key;
  }
}

export type RoutineTone = "info" | "success" | "warn" | "neutral" | "danger";

export function isRoutineRunning(routine: RoutineRecord): boolean {
  if (routine.status === "paused" && (routine.pause_reason === "screen" || routine.pause_reason === "decision")) return false;
  return Boolean(routine.in_flight_run_id) || routine.last_run?.status === "running";
}

const DAY = 86_400_000;

export const KST_OFFSET_MS = 9 * 3_600_000;
const kstDay = (time: number) => Math.floor((time + KST_OFFSET_MS) / DAY);
const kstClock = (time: number) => new Date(time + KST_OFFSET_MS).toISOString().slice(11, 16);

export function formatScheduleAbsolute(time: number, now: number, localeTag: string, t: TFunction): string {
  const date = new Date(time);
  const days = kstDay(time) - kstDay(now);
  const day =
    days === 0
      ? t({ ko: "오늘", en: "Today", ja: "今日", zh: "今天" })
      : days === 1
        ? t({ ko: "내일", en: "Tomorrow", ja: "明日", zh: "明天" })
        : days === -1
          ? t({ ko: "어제", en: "Yesterday", ja: "昨日", zh: "昨天" })
          : Math.abs(days) < 7
            ? new Intl.DateTimeFormat(localeTag, { weekday: "short", timeZone: "Asia/Seoul" }).format(date)
            : new Intl.DateTimeFormat(localeTag, { month: "short", day: "numeric", timeZone: "Asia/Seoul" }).format(date);
  return `${day} ${kstClock(time)}`;
}

export const formatClock = kstClock;

