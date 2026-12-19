import * as Dialog from "@radix-ui/react-dialog";
import { X } from "lucide-react";
import type { ReactNode } from "react";
import { useI18n } from "../../../i18n";
import { getOverlayAccessibleTitle } from "./accessibility";
import { useReturnFocus } from "./useReturnFocus";

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  /**
   * Visible heading. Prefer plain text; pass ariaLabel for complex titles
   * that cannot be reduced to readable text.
   */
  title?: ReactNode;
  description?: string;
  children: ReactNode;
  closeOnBackdrop?: boolean;
  closeOnEsc?: boolean;
  size?: "sm" | "md" | "lg" | "xl";
  hideHeader?: boolean;
  ariaLabel?: string;
  closeLabel?: string;
}

const SIZE_CLASS: Record<NonNullable<ModalProps["size"]>, string> = {
  sm: "max-w-sm",
  md: "max-w-md",
  lg: "max-w-2xl",
  xl: "max-w-4xl",
};

export function Modal({
  open,
  onClose,
  title,
  description,
  children,
  closeOnBackdrop = true,
  closeOnEsc = true,
  size = "md",
  hideHeader = false,
  ariaLabel,
  closeLabel,
}: ModalProps) {
  const { t } = useI18n();
  const accessibleTitle = getOverlayAccessibleTitle(title, ariaLabel, "Modal");
  const hasDescription = Boolean(description?.trim());
  const returnFocus = useReturnFocus(open);
  const resolvedCloseLabel =
    closeLabel ?? t({ ko: "닫기", en: "Close", ja: "閉じる", zh: "关闭" });

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(nextOpen) => {
        if (!nextOpen) onClose();
      }}
      modal
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-[90] bg-black/45" />
        <Dialog.Content
          aria-modal="true"
          aria-label={accessibleTitle}
          onEscapeKeyDown={(event) => {
            if (!closeOnEsc) event.preventDefault();
          }}
          onInteractOutside={(event) => {
            if (!closeOnBackdrop) event.preventDefault();
          }}
          onCloseAutoFocus={returnFocus}
          className={`fixed left-1/2 top-1/2 z-[100] flex max-h-[85dvh] w-[calc(100vw-2rem)] ${SIZE_CLASS[size]} -translate-x-1/2 -translate-y-1/2 flex-col rounded-lg border bg-[var(--th-card-bg,_var(--bg-2))] text-[var(--th-text,_var(--fg))] shadow-lg outline-none`}
          style={{ borderColor: "var(--th-border, rgba(148,163,184,0.18))" }}
        >
          {(hideHeader || !title) && (
            <Dialog.Title className="sr-only">{accessibleTitle}</Dialog.Title>
          )}
          {!hideHeader && (title || hasDescription) && (
            <div
              className="flex items-start justify-between gap-3 border-b px-5 py-4"
              style={{ borderColor: "var(--th-border, rgba(148,163,184,0.12))" }}
            >
              <div className="min-w-0 flex-1">
                {title && (
                  <Dialog.Title className="min-w-0 text-base font-semibold [overflow-wrap:anywhere]">
                    {title}
                  </Dialog.Title>
                )}
                {hasDescription && (
                  <Dialog.Description className="mt-1 text-xs text-[var(--th-text-muted,_#94a3b8)]">
                    {description}
                  </Dialog.Description>
                )}
              </div>
              <Dialog.Close asChild>
                <button
                  type="button"
                  className="flex h-11 w-11 items-center justify-center rounded-lg border text-[var(--th-text-muted,_#94a3b8)] hover:bg-[var(--th-overlay-light)] hover:text-[var(--th-text)] transition-colors"
                  style={{ borderColor: "var(--th-border, rgba(148,163,184,0.16))" }}
                  aria-label={resolvedCloseLabel}
                >
                  <X size={14} />
                </button>
              </Dialog.Close>
            </div>
          )}
          {(hideHeader || !hasDescription) && (
            <Dialog.Description className="sr-only">
              {hasDescription ? description : "Modal content"}
            </Dialog.Description>
          )}
          <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
