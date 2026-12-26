import { createContext, useContext, useLayoutEffect } from "react";

export type ShellFocus = "window" | "topBar";

export const ShellFocusContext = createContext<(focus: ShellFocus | null) => void>(() => {});

export const ShellWindowFocusContext = createContext(false);

export function useShellWindowFocused(): boolean {
  return useContext(ShellWindowFocusContext);
}

export function useShellFocus(focused: boolean, focus: ShellFocus = "window") {
  const setFocus = useContext(ShellFocusContext);
  useLayoutEffect(() => {
    if (!focused) return;
    setFocus(focus);
    return () => setFocus(null);
  }, [focused, focus, setFocus]);
}
