import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { CompanySettings, DashboardStats } from "../types";
import { I18nProvider, LANGUAGE_STORAGE_KEY, type UiLanguage } from "../i18n";
import { writeLocalStorageValue } from "../lib/useLocalStorage";
import * as api from "../api/client";

// ── Context value ──

interface SettingsContextValue {
  settings: CompanySettings;
  setSettings: React.Dispatch<React.SetStateAction<CompanySettings>>;
  stats: DashboardStats | null;
  initialStatsPending?: boolean;
  refreshStats: () => void;
  /** True while stats refresh is in flight */
  refreshingStats: boolean;
  isKo: boolean;
  locale: UiLanguage;
  tr: (ko: string, en: string) => string;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

// ── Provider ──

interface SettingsProviderProps {
  initialSettings: CompanySettings;
  initialStats: DashboardStats | null;
  initialStatsPending?: boolean;
  children: ReactNode;
}

export function SettingsProvider({ initialSettings, initialStats, initialStatsPending = false, children }: SettingsProviderProps) {
  const [settings, setSettings] = useState<CompanySettings>(initialSettings);
  const [stats, setStats] = useState<DashboardStats | null>(initialStats);

  const [refreshingStats, setRefreshingStats] = useState(false);
  const statsRead = useRef(0);

  useEffect(() => {
    if (initialStats !== null && statsRead.current === 0) {
      setStats((prev) => prev ?? initialStats);
    }
  }, [initialStats]);
  const refreshStats = useCallback(() => {
    const read = ++statsRead.current;
    setRefreshingStats(true);
    api.getStats()
      .then((next) => { if (read === statsRead.current) setStats(next); })
      .catch(() => {})
      .finally(() => { if (read === statsRead.current) setRefreshingStats(false); });
  }, []);

  useEffect(() => {
    writeLocalStorageValue(LANGUAGE_STORAGE_KEY, settings.language);
    if (typeof window !== "undefined") window.dispatchEvent(new Event("climpire-language-change"));
  }, [settings.language]);

  const isKo = settings.language === "ko";
  const locale = settings.language;
  const tr = useCallback((ko: string, en: string) => (settings.language === "ko" ? ko : en), [settings.language]);

  const contextValue = useMemo<SettingsContextValue>(
    () => ({ settings, setSettings, stats, initialStatsPending, refreshStats, refreshingStats, isKo, locale, tr }),
    [settings, setSettings, stats, initialStatsPending, refreshStats, refreshingStats, isKo, locale, tr],
  );

  return (
    <SettingsContext.Provider value={contextValue}>
      <I18nProvider language={settings.language}>{children}</I18nProvider>
    </SettingsContext.Provider>
  );
}

// ── Hook ──

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext);
  if (!ctx) throw new Error("useSettings must be used within SettingsProvider");
  return ctx;
}
