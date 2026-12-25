import { Drawer as VaulDrawer } from "vaul";
import { X } from "lucide-react";
import type { ReactNode } from "react";
import { useI18n } from "../../../i18n";
import { getOverlayAccessibleTitle } from "./accessibility";
import { useReturnFocus } from "./useReturnFocus";

export interface BottomSheetProps {
  open: boolean;
  onClose: () => void;
  /**
   * Visible heading. Prefer plain text; pass ariaLabel for complex titles
   * that cannot be reduced to readable text.
   */
  title?: ReactNode;
  children: ReactNode;
  closeOnBackdrop?: boolean;
  closeOnEsc?: boolean;
  ariaLabel?: string;
  closeLabel?: string;
  closeButtonClassName?: string;
}

export function BottomSheet({
  open,
  onClose,
  title,
  children,
  closeOnBackdrop = true,
  closeOnEsc = true,
  ariaLabel,
  closeLabel,
  closeButtonClassName,
}: BottomSheetProps) {
  const { t } = useI18n();
  const accessibleTitle = getOverlayAccessibleTitle(
    title,
    ariaLabel,
    "Bottom sheet",
  );
  const returnFocus = useReturnFocus(open);

  return (
    <VaulDrawer.Root
      open={open}
      onOpenChange={(nextOpen) => {
        if (!nextOpen) onClose();
      }}
      direction="bottom"
      modal
      // #2204 follow-up: keep `dismissible` always true so the header X
      // (wrapped in <VaulDrawer.Close>) and any other programmatic
      // VaulDrawer.Close still fire onOpenChange. Pre-fix we set
      // dismissible={closeOnBackdrop || closeOnEsc}, which collapses both
      // user gestures and the explicit close button when both flags were
      // false. ESC and outside-click guards live in onEscapeKeyDown /
      // onInteractOutside below.
      dismissible
    >
      <VaulDrawer.Portal>
        <VaulDrawer.Overlay className="fixed inset-0 z-[70] bg-black/30" />
        <VaulDrawer.Content
          aria-label={accessibleTitle}
          onEscapeKeyDown={(event) => {
            if (!closeOnEsc) event.preventDefault();
          }}
          onInteractOutside={(event) => {
            if (!closeOnBackdrop) event.preventDefault();
          }}
          onCloseAutoFocus={returnFocus}
          className="fixed inset-x-0 bottom-0 z-[80] mx-auto flex max-h-[min(90dvh,720px)] w-full max-w-2xl flex-col rounded-t-xl border-t bg-[var(--bg-2)] text-[var(--fg)] border-[var(--line-soft)] shadow-[var(--shadow-md)] outline-none"
          style={{
            paddingBottom: "env(safe-area-inset-bottom)",
          }}
        >
          <div className="flex items-center justify-center pt-3">
            <VaulDrawer.Handle
              className="h-1 w-10 rounded-full bg-[var(--line)]"
              aria-hidden="true"
            />
          </div>
          {title ? (
            <div
              className="flex items-center justify-between gap-3 border-b border-[var(--line-soft)] px-5 py-3"
            >
              <VaulDrawer.Title className="min-w-0 text-base font-semibold [overflow-wrap:anywhere]">
                {title}
              </VaulDrawer.Title>
              <VaulDrawer.Close asChild>
                <button
                  type="button"
                  className={`flex size-8 shrink-0 items-center justify-center rounded-[var(--r-sm)] border-0 bg-transparent text-[var(--fg-muted)] transition-colors hover:bg-[var(--bg-1)] hover:text-[var(--fg)] focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--accent)] pointer-coarse:size-11 ${closeButtonClassName ?? ""}`}
                  aria-label={closeLabel ?? t({ ko: "닫기", en: "Close", ja: "閉じる", zh: "关闭" })}
                >
                  <X size={14} />
                </button>
              </VaulDrawer.Close>
            </div>
          ) : (
            <VaulDrawer.Title className="sr-only">
              {accessibleTitle}
            </VaulDrawer.Title>
          )}
          <VaulDrawer.Description className="sr-only">
            Bottom sheet content
          </VaulDrawer.Description>
          <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
        </VaulDrawer.Content>
      </VaulDrawer.Portal>
    </VaulDrawer.Root>
  );
}
