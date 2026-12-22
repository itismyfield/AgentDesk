import { AlertDialog } from "../../kit/free/dialog-clean";
import type { DraftLeaveGuard } from "../../lib/useDraftLeaveGuard";
import type { Translator } from "./types";

export function DiscardEditsDialog({ guard, tr }: { guard: DraftLeaveGuard; tr: Translator }) {
  return (
    <AlertDialog
      open={guard.confirmOpen}
      onOpenChange={(open) => { if (!open) guard.cancelLeave(); }}
      danger
      title={tr("저장하지 않은 내용이 있어요.", "Discard unsaved changes?")}
      description={tr("닫으면 지금까지 적은 내용이 사라져요.", "Closing discards what you entered.")}
      confirmLabel={tr("버리고 닫기", "Discard")}
      cancelLabel={tr("계속 편집", "Keep editing")}
      onConfirm={guard.acceptLeave}
    />
  );
}
