import type { ReactNode } from "react";
import { ToastProvider } from "./ToastProvider";

interface OverlayProviderProps {
  children: ReactNode;
}

export function OverlayProvider({ children }: OverlayProviderProps) {
  return <ToastProvider>{children}</ToastProvider>;
}
