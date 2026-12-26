import { createContext, useContext } from "react";

export interface DrawerDockTarget {
  host: HTMLElement | null;
}

export const DrawerDockContext = createContext<DrawerDockTarget | null>(null);

export function useDrawerDock(): DrawerDockTarget | null {
  return useContext(DrawerDockContext);
}
