import { useCallback, useEffect, useRef, useState } from "react";

export interface DraftLeaveGuard {
  confirmOpen: boolean;
  confirmLeave: (proceed: () => void) => void;
  acceptLeave: () => void;
  cancelLeave: () => void;
}

let unsaved: DraftLeaveGuard["confirmLeave"] | null = null;

export const leaveDraft: DraftLeaveGuard["confirmLeave"] = (proceed) => unsaved ? unsaved(proceed) : proceed();

export function useDraftLeaveGuard(dirty: boolean): DraftLeaveGuard {
  const [confirmOpen, setConfirmOpen] = useState(false);
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const pendingProceedRef = useRef<(() => void) | null>(null);

  const cancelLeave = useCallback(() => {
    pendingProceedRef.current = null;
    setConfirmOpen(false);
  }, []);

  const confirmLeave = useCallback((proceed: () => void) => {
    if (!dirtyRef.current) {
      proceed();
      return;
    }
    if (pendingProceedRef.current) {
      cancelLeave();
      return;
    }
    pendingProceedRef.current = proceed;
    setConfirmOpen(true);
  }, [cancelLeave]);

  useEffect(() => {
    if (!dirty || typeof window === "undefined") return;
    const handleBeforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = "";
    };
    const handleLink = (event: MouseEvent) => {
      if (!dirtyRef.current || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      const link = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>("a[href]") : null;
      const here = window.location;
      if (!link || link.target === "_blank" || link.origin !== here.origin || link.pathname + link.search === here.pathname + here.search) return;
      event.preventDefault();
      event.stopPropagation();
      confirmLeave(() => link.click());
    };
    unsaved = confirmLeave;
    window.addEventListener("beforeunload", handleBeforeUnload);
    document.addEventListener("click", handleLink, true);
    return () => {
      unsaved = null;
      window.removeEventListener("beforeunload", handleBeforeUnload);
      document.removeEventListener("click", handleLink, true);
    };
  }, [dirty, confirmLeave]);

  const acceptLeave = useCallback(() => {
    const proceed = pendingProceedRef.current;
    pendingProceedRef.current = null;
    setConfirmOpen(false);
    dirtyRef.current = false;
    proceed?.();
  }, []);

  return {
    confirmOpen,
    confirmLeave,
    acceptLeave,
    cancelLeave,
  };
}

export function useChildDraftGuard(): DraftLeaveGuard & { report: (dirty: boolean) => void } {
  const [dirty, report] = useState(false);
  return { ...useDraftLeaveGuard(dirty), report };
}

export function useReportDraft(dirty: boolean, report: (dirty: boolean) => void) {
  useEffect(() => {
    report(dirty);
    return () => report(false);
  }, [dirty, report]);
}
