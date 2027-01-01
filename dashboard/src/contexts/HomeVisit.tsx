import { createContext, useContext, useMemo, type ReactNode } from "react";
import { useLocation } from "react-router";
import type { claimHomeStart } from "../api/decisions";

interface HomeVisit { key: number; generation?: number; pending?: ReturnType<typeof claimHomeStart>; claimed?: boolean; viewer?: string }
const HomeVisitContext = createContext<HomeVisit | null>(null);
let next = 0;
export const useHomeVisit = () => useContext(HomeVisitContext);

export function HomeVisitBoundary({ children }: { children: ReactNode }) {
  const location = useLocation();
  const home = location.pathname === "/home" || location.pathname === "/";
  const visit = useMemo(() => home ? { key: ++next } : null, [home]);
  return <HomeVisitContext.Provider value={visit}>{children}</HomeVisitContext.Provider>;
}
