import type { MyTask } from "../../api/personal";
import { StatusDot } from "../common/KitPrimitives";
import type { Tr } from "../common/personalData";

export function taskRefusalText(reason: string | null, tr: Tr): string {
  switch (reason) {
    case "task_revision_conflict": return tr("그사이 이 할 일이 바뀌었어요. 다시 누르면 지금 내용을 기준으로 처리해요.", "This task changed meanwhile. Press again to apply your change to the current version.");
    case "task_pending": return tr("앞서 바꾼 내용을 아직 기기에 반영하고 있어요. 끝난 뒤 다시 눌러 주세요.", "An earlier change is still being applied to the device. Try again after it finishes.");
    case "device_identity_unconfirmed": return tr("미리알림에 있는 항목인지 확인하지 못해 바꿀 수 없어요. 미리알림 앱에서 확인해 주세요.", "It could not be matched to an item in Reminders. Check it in the Reminders app.");
    case "task_not_found": return tr("이미 지워진 할 일이에요.", "This task is already deleted.");
    case "list_not_found": return tr("미리알림에 없는 목록이에요. 다른 목록을 골라 주세요.", "That list is no longer in Reminders. Choose another list.");
    case "reminders_disabled": return tr("미리알림 연동이 꺼져 있어 저장하지 못했어요.", "Reminders is off, so it was not saved.");
    case "owner_required": return tr("미리알림을 연동한 소유자만 바꿀 수 있어요.", "Only the owner of the Reminders account can change this.");
    default: return tr("저장하지 못했어요. 잠시 뒤 다시 눌러 주세요.", "Could not save. Please try again shortly.");
  }
}

function syncText({ sync_state, sync_error }: MyTask, tr: Tr): string {
  if (sync_state === "pending") return tr("기기에 반영하는 중이에요", "Being applied to the device");
  switch (sync_error) {
    case "changed_on_device": return tr("기기에서 먼저 바뀌어 기기 내용을 남겼어요", "Changed on the device first, so the device version was kept");
    case "unconfirmed_device_change": return tr("기기에 반영됐는지 확인하지 못했어요. 미리알림 앱에서 확인해 주세요", "Could not confirm the change on the device. Check it in the Reminders app");
    default: return tr("기기에 반영하지 못했어요", "Could not be applied to the device");
  }
}

export function SyncNote({ task, tr }: { task: MyTask; tr: Tr }) {
  if (task.sync_state === "synced") return null;
  const failed = task.sync_state === "failed";
  return (
    <span data-sync-state={task.sync_state} className={`flex min-w-0 items-start gap-1.5 text-xs leading-4 ${failed ? "text-[var(--err-fg)]" : "text-[var(--fg-muted)]"}`}>
      <StatusDot tone={failed ? "err" : "info"} className="mt-1" />
      <span className="min-w-0 [word-break:keep-all]">{syncText(task, tr)}</span>
    </span>
  );
}
