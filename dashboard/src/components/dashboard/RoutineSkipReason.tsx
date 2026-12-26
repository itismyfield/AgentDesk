import type { RoutineRecord, RoutineRunRecord } from "../../api";
import type { TFunction } from "./model";
import { skipReason } from "./routineModel";

export function RoutineSkipReason({ run, routine, t }: {
  run: Pick<RoutineRunRecord, "id" | "result_json" | "status"> | null;
  routine?: RoutineRecord;
  t: TFunction;
}) {
  if (run?.status !== "skipped") return null;
  return (
    <details key={run.id} className="min-w-0 text-xs leading-5 text-[var(--fg-muted)] [overflow-wrap:anywhere]">
      <summary className="w-fit cursor-pointer py-1 text-[var(--accent-fg)] pointer-coarse:py-3">
        {t({ ko: "건너뛴 까닭", en: "Why it skipped", ja: "スキップの理由", zh: "跳过原因" })}
      </summary>
      {skipReason(run, routine, t)}
    </details>
  );
}
