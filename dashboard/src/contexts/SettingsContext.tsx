import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import type { CompanySettings } from "../types";
import { I18nProvider, LANGUAGE_STORAGE_KEY, type UiLanguage } from "../i18n";
import { writeLocalStorageValue } from "../lib/useLocalStorage";

interface SettingsContextValue {
  settings: CompanySettings;
  setSettings: React.Dispatch<React.SetStateAction<CompanySettings>>;
  isKo: boolean;
  locale: UiLanguage;
  tr: (ko: string, en: string) => string;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

interface SettingsProviderProps {
  initialSettings: CompanySettings;
  children: ReactNode;
}

export function SettingsProvider({ initialSettings, children }: SettingsProviderProps) {
  const [settings, setSettings] = useState<CompanySettings>(initialSettings);

  useEffect(() => {
    writeLocalStorageValue(LANGUAGE_STORAGE_KEY, settings.language);
    if (typeof window !== "undefined") window.dispatchEvent(new Event("climpire-language-change"));
  }, [settings.language]);

  const isKo = settings.language === "ko";
  const locale = settings.language;
  const tr = useCallback((ko: string, en: string) => (settings.language === "ko" ? ko : en), [settings.language]);

  const contextValue = useMemo<SettingsContextValue>(
    () => ({ settings, setSettings, isKo, locale, tr }),
    [settings, setSettings, isKo, locale, tr],
  );

  return (
    <SettingsContext.Provider value={contextValue}>
      <I18nProvider language={settings.language}>{children}</I18nProvider>
    </SettingsContext.Provider>
  );
}

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext);
  if (!ctx) throw new Error("useSettings must be used within SettingsProvider");
  return ctx;
}
