import type { RoutineRecord, RoutineRunRecord } from "../../api";
import type { TFunction } from "./model";

const MODES: Record<string, [string, string]> = { auto: ["오토", "Auto"], fixed: ["고정", "Fixed"], channel: ["채널 설정", "Channel setting"] };
export const AI_NAMES: Record<string, string> = { claude: "Claude", codex: "Codex", antigravity: "Antigravity" };
const BASES: Record<string, [string, string]> = {
  most: ["남은 사용량이 가장 많음", "most usage left"],
  usual: ["남은 사용량이 비슷해 평소 AI 사용", "usage is similar, so the usual AI ran"],
  only: ["쓸 수 있는 AI가 하나", "only one AI was available"],
  hardest: ["가장 어려운 일에 먼저 쓰는 AI", "the AI used first for the hardest work"],
  unknown: ["남은 사용량을 몰라 평소 AI 사용", "usage unknown, so the usual AI ran"],
};
const FALLBACKS: Record<string, [string, string]> = {
  no_candidates: ["쓸 수 있는 AI가 없어 평소 AI로 실행", "no AI was available, so the usual AI ran"],
  deadline: ["고르는 데 오래 걸려 평소 AI로 실행", "choosing took too long, so the usual AI ran"],
};

export function routineAiSetting(routine: RoutineRecord, t: TFunction): string {
  const { provider, model } = routine;
  if (!provider) return t({ ko: "채널 설정대로", en: "Same as the channel", ja: "Same as the channel", zh: "Same as the channel" });
  if (provider === "auto") return t({ ko: "오토 · 실행할 때마다 고르기", en: "Auto · choose each run", ja: "Auto · choose each run", zh: "Auto · choose each run" });
  return [t({ ko: "고정", en: "Fixed", ja: "Fixed", zh: "Fixed" }), AI_NAMES[provider] ?? provider, model].filter(Boolean).join(" · ");
}

export function RoutineRunAi({ run, t }: { run: RoutineRunRecord; t: TFunction }) {
  const spec = run.run_spec;
  const ai = spec && typeof spec === "object" && !Array.isArray(spec) ? spec.ai : null;
  if (!ai || typeof ai !== "object" || Array.isArray(ai) || typeof ai.provider !== "string") return null;
  const say = ([ko, en]: [string, string]) => t({ ko, en, ja: en, zh: en });
  const reason = typeof ai.reason === "string" ? ai.reason : "";
  const [selected, level, basis] = reason.split(":");
  const why = selected === "selected"
    ? [level && say([`난이도 ${level}`, `difficulty ${level}`]), BASES[basis] && say(BASES[basis])]
    : [FALLBACKS[reason] && say(FALLBACKS[reason])];
  const mode = MODES[String(ai.mode)];
  return (
    <p data-testid="routine-run-ai" className="m-0 mt-1 text-xs leading-5 text-[var(--fg-muted)] [overflow-wrap:anywhere]">
      {[mode && say(mode), AI_NAMES[ai.provider] ?? ai.provider, ai.model, ...why].filter(Boolean).join(" · ")}
    </p>
  );
}
