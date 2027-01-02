import { AlertDialog } from "../../kit/free/dialog-clean";
import type { DraftLeaveGuard } from "../../lib/useDraftLeaveGuard";

export function DiscardEditsDialog({ guard, tr, title }: { guard: DraftLeaveGuard; tr: (ko: string, en: string) => string; title?: string }) {
  return (
    <AlertDialog
      open={guard.confirmOpen}
      onOpenChange={(open) => { if (!open) guard.cancelLeave(); }}
      danger
      title={title ?? tr("저장하지 않은 내용이 있어요.", "Discard unsaved changes?")}
      description={tr("나가면 지금까지 적은 내용이 사라져요.", "Leaving discards what you entered.")}
      confirmLabel={tr("버리고 나가기", "Discard")}
      cancelLabel={tr("계속 편집", "Keep editing")}
      onConfirm={guard.acceptLeave}
    />
  );
}
