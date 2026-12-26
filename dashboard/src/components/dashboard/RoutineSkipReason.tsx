import type { RoutineRecord, RoutineRunRecord } from "../../api";
import type { TFunction } from "./model";
import { Tip } from "../common/Tip";
import { runSummaryLabel, skipReason } from "./routineModel";

export function RoutineSkipReason({ run, routine, t }: {
  run: Pick<RoutineRunRecord, "id" | "action" | "result_json" | "status"> | null;
  routine?: RoutineRecord;
  t: TFunction;
}) {
  const label = runSummaryLabel(run, t);
  return run?.status === "skipped" ? <Tip key={run.id} label={label} text={skipReason(run, routine, t)} /> : label;
}
