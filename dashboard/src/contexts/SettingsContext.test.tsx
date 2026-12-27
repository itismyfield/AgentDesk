// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LANGUAGE_STORAGE_KEY, useI18n } from "../i18n";
import { readLocalStorageValue } from "../lib/useLocalStorage";
import type { CompanySettings } from "../types";
import { SettingsProvider, useSettings } from "./SettingsContext";

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, String(value)); },
  };
}

describe("SettingsProvider", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    const storage = memoryStorage();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("localStorage", storage);
    Object.defineProperty(window, "localStorage", { configurable: true, writable: true, value: storage });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it("syncs settings.language into I18nProvider and localStorage", async () => {
    let observedLang = "";
    let observedText = "";
    const Probe = () => {
      const { setSettings } = useSettings();
      const { language, t } = useI18n();
      observedLang = language;
      observedText = t({ ko: "한국어", en: "English", ja: "日本語" });
      return (
        <button type="button" onClick={() => setSettings((prev) => ({ ...prev, language: "ja" }))}>
          switch
        </button>
      );
    };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => {
      root.render(
        <SettingsProvider initialSettings={{ language: "en" } as CompanySettings}>
          <Probe />
        </SettingsProvider>,
      );
    });
    expect(observedLang).toBe("en");
    expect(observedText).toBe("English");
    expect(readLocalStorageValue<string | null>(LANGUAGE_STORAGE_KEY, null)).toBe("en");

    await act(async () => { container.querySelector("button")!.click(); });
    expect(observedLang).toBe("ja");
    expect(observedText).toBe("日本語");
    expect(readLocalStorageValue<string | null>(LANGUAGE_STORAGE_KEY, null)).toBe("ja");
  });
});
