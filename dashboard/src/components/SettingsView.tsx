import { useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, Check, RefreshCw, Search } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { useSearchParams } from "react-router";
import { PageFrame } from "../app/PageFrame";
import { MOBILE_LAYOUT_MEDIA_QUERY } from "../app/breakpoints";
import { CardBoundary } from "./common/CardBoundary";
import { Cap } from "./common/KitPrimitives";
import { Modal } from "./common/overlay/Modal";
import { connectionItems, connectionStatusRows } from "./settings/SettingsConnectionsModel";
import { SETTINGS_CATEGORIES } from "./settings/SettingsCopy";
import { SettingsMachinePanel } from "./settings/SettingsMachinePanel";
import { PHONES_KEY, SettingsPhones } from "./settings/SettingsPhones";
import {
SETTINGS_CATEGORY_QUERY_KEY,
appItems,
catalogCounts,
configItems,
configValue,
draftProblem,
filterCatalog,
resetsOnRestart,
resolveCategory,
runtimeItems,
runtimeValue,
sortCatalog,
type CatalogItem,
type CategoryFilter,
type PendingDangerousSave,
type SettingsNotificationType,
} from "./settings/SettingsModel";
import { SettingsEditSheet, SettingsPhoneCatalog } from "./settings/SettingsNavigation";
import { SettingsOnboardingOverlay } from "./settings/SettingsOnboardingOverlay";
import { SettingsAction, SettingsButton, SettingsFilterPill, SettingsNotice, SettingsTextField } from "./settings/SettingsPrimitives";
import { SettingsProvidersPanel } from "./settings/SettingsProvidersPanel";
import { SettingsSaveBar } from "./settings/SettingsSaveBar";
import { SettingsDesktopCatalog, settingRowId, type CatalogGroup } from "./settings/SettingsViewLayout";
import { getDangerousConfigKeys, getDangerousConfigLabel } from "./settings/settingsDangerousConfig";
import { useConfigEntriesDraft, useRuntimeConfigDraft } from "./settings/useSettingsDrafts";
import { useConnectionStatus, useOperatorConnectors, usePromptRetention, useProviderAccounts } from "./settings/useSettingsRemoteData";

interface SettingsViewProps {
  autoOpenMachine?: boolean;
  onAutoOpenConsumed?: () => void;
  isKo: boolean;
  language: string;
  theme: string;
  onSaveSettings: (patch: Record<string, unknown>) => Promise<void>;
  onNotify?: (message: string, type?: SettingsNotificationType) => string | void;
}

const NO_FILTERS = { differs: false, restart: false };

function useMediaQuery(query: string): boolean {
  return useSyncExternalStore(
    (onChange) => {
      const media = window.matchMedia(query);
      media.addEventListener("change", onChange);
      return () => media.removeEventListener("change", onChange);
    },
    () => window.matchMedia(query).matches,
    () => false,
  );
}

function useSlashFocus(target: React.RefObject<HTMLInputElement | null>) {
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const element = event.target as HTMLElement | null;
      if (event.key !== "/" || event.metaKey || event.ctrlKey || event.altKey) return;
      if (element?.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(element?.tagName ?? "")) return;
      event.preventDefault();
      target.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [target]);
}

export default function SettingsView({ isKo, language, theme, onSaveSettings, onNotify, autoOpenMachine = false, onAutoOpenConsumed }: SettingsViewProps) {
  const queryClient = useQueryClient();
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const notify = useCallback(
    (ko: string, en: string, type: SettingsNotificationType = "info") => {
      onNotify?.(tr(ko, en), type);
    },
    [onNotify, tr],
  );

  const [query, setQuery] = useState("");
  const [filters, setFilters] = useState(NO_FILTERS);
  const [searchParams, setSearchParams] = useSearchParams();
  const category = resolveCategory(searchParams);
  useEffect(() => {
    if (autoOpenMachine) {
      setQuery("");
      setFilters(NO_FILTERS);
    }
  }, [autoOpenMachine]);
  const setCategory = useCallback((next: CategoryFilter) => {
    setSearchParams((current) => {
      const params = new URLSearchParams(current);
      params.delete("settingsPanel");
      params.delete("start");
      if (next === "all") params.delete(SETTINGS_CATEGORY_QUERY_KEY);
      else params.set(SETTINGS_CATEGORY_QUERY_KEY, next);
      return params;
    });
    setQuery("");
    setFilters(NO_FILTERS);
  }, [setSearchParams]);
  const phone = useMediaQuery(MOBILE_LAYOUT_MEDIA_QUERY);
  const searchRef = useRef<HTMLInputElement>(null);
  useSlashFocus(searchRef);

  const [openKey, setOpenKey] = useState<string | null>(null);
  const [sheetKey, setSheetKey] = useState<string | null>(null);
  const [showOnboarding, setShowOnboarding] = useState(false);
  const [saving, setSaving] = useState(false);
  const [pendingDangerous, setPendingDangerous] = useState<PendingDangerousSave | null>(null);
  const [appDrafts, setAppDrafts] = useState<Record<string, string>>({});
  const [appSaving, setAppSaving] = useState(false);

  const config = useConfigEntriesDraft();
  const runtime = useRuntimeConfigDraft();
  const connection = useConnectionStatus({ live: category === "connections" });
  const connectors = useOperatorConnectors();
  const retention = usePromptRetention();
  const accounts = useProviderAccounts({ enabled: category === "usage", notify, tr });

  const statusRows = useMemo(
    () => connectionStatusRows(connection.onboarding, connection.health, tr),
    [connection.health, connection.onboarding, tr],
  );
  const items = useMemo(() => sortCatalog([
    ...appItems({ language, theme }, appDrafts, isKo),
    ...configItems(config.entries, config.edits, isKo),
    ...(runtime.loaded && !runtime.error
      ? runtimeItems({ saved: runtime.saved, draft: runtime.values, defaults: runtime.defaults, changedKeys: runtime.changedKeys }, resetsOnRestart(config.entries), isKo)
      : []),
    ...connectionItems({ statusRows, health: connection.health, retention, connectors }, tr, isKo),
  ]), [config.edits, config.entries, connection.health, connectors, appDrafts, isKo, language, retention, runtime.changedKeys, runtime.defaults, runtime.error, runtime.loaded, runtime.saved, runtime.values, statusRows, theme, tr]);

  const counts = useMemo(() => catalogCounts(items), [items]);
  const searching = query.trim() !== "";
  const narrowed = searching || filters.differs || filters.restart;
  const shownCategory: CategoryFilter = narrowed ? "all" : category;
  const filtered = useMemo(() => filterCatalog(items, { category: shownCategory, query, ...filters }), [filters, items, query, shownCategory]);

  const changes = useMemo(() => items.filter((item) => item.draft !== null), [items]);
  const problems = useMemo(
    () => new Map(changes.map((item) => [item.key, draftProblem(item, item.draft ?? "", tr)])),
    [changes, tr],
  );
  const problemFor = useCallback((key: string) => problems.get(key) ?? null, [problems]);
  const firstProblem = changes.find((item) => problems.get(item.key));
  const blockedReason = firstProblem ? `${firstProblem.label}: ${problems.get(firstProblem.key)}` : null;
  const sheetItem = sheetKey ? items.find((item) => item.key === sheetKey) ?? null : null;
  const loading = !config.loaded || !runtime.loaded;

  const { edit: editConfig } = config;
  const { change: changeRuntime, resetToDefault } = runtime;
  const editApp = useCallback((item: CatalogItem, value: string) => setAppDrafts((current) => {
    const { [item.key]: _dropped, ...rest } = current;
    return value === item.saved ? rest : { ...rest, [item.key]: value };
  }), []);
  const locked = useCallback((item: CatalogItem) => appSaving && item.source === "app", [appSaving]);
  const handleChange = useCallback((item: CatalogItem, value: string) => {
    if (locked(item)) return;
    if (item.source === "config") editConfig(item.key, value);
    else if (item.source === "runtime") changeRuntime(item.key, runtimeValue(item, value));
    else if (item.source === "app") editApp(item, value);
  }, [changeRuntime, editApp, editConfig, locked]);
  const handleReset = useCallback((item: CatalogItem) => {
    if (item.resetTo == null || locked(item)) return;
    if (item.source === "runtime") resetToDefault(item.key);
    else if (item.source === "app") editApp(item, item.resetTo);
    else editConfig(item.key, item.resetTo);
  }, [editApp, editConfig, locked, resetToDefault]);
  const saveApp = async (patch: Record<string, string>) => {
    setAppSaving(true);
    try { await onSaveSettings(patch); } finally { setAppSaving(false); }
  };

  const openRelated = useCallback((key: string) => {
    const target = items.find((item) => item.key === key);
    if (!target) return;
    if (phone) {
      setSheetKey(key);
      return;
    }
    if (narrowed) {
      setQuery("");
      setFilters(NO_FILTERS);
    }
    if (category !== "all" && target.category !== category) setCategory(target.category);
    setOpenKey(key);
    window.requestAnimationFrame(() => document.getElementById(settingRowId(key))?.scrollIntoView({ block: "nearest" }));
  }, [category, items, narrowed, phone, setCategory]);

  const guarded = (keys: string[], run: () => void) => {
    if (keys.length > 0) setPendingDangerous({ keys, run });
    else run();
  };

  const saveAll = async () => {
    setSaving(true);
    let failed = false;
    if (Object.keys(appDrafts).length > 0) {
      try {
        await saveApp({ ...appDrafts });
        setAppDrafts({});
      } catch { failed = true; }
    }
    if (runtime.dirty) {
      try { await runtime.save(); } catch { failed = true; }
    }
    if (config.dirty) {
      const wire = Object.fromEntries(changes.filter((item) => item.source === "config").map((item) => [item.key, configValue(item, item.draft ?? "")]));
      try { await config.save(wire); } catch { failed = true; }
    }
    setSaving(false);
    if (failed) {
      notify("일부 설정을 저장하지 못했어요. 바뀐 값은 남아 있으니 다시 저장해 주세요.", "Some settings were not saved. Your changes are kept; try saving again.", "error");
    } else {
      notify("설정을 저장했어요.", "Saved settings.", "success");
    }
  };

  const saveOne = async (item: CatalogItem, value: string) => {
    setSaving(true);
    try {
      if (item.source === "config") await config.save({ [item.key]: configValue(item, value) });
      else if (item.source === "app") {
        await saveApp({ [item.key]: value });
        editApp(item, item.saved);
      } else await runtime.saveKey(item.key, runtimeValue(item, value), value !== item.baseline);
      setSheetKey(null);
      notify("설정을 저장했어요.", "Saved settings.", "success");
    } catch {
      notify("설정을 저장하지 못했어요. 다시 시도해 주세요.", "Could not save the setting. Try again.", "error");
    } finally {
      setSaving(false);
    }
  };

  const groups = useMemo<CatalogGroup[]>(() => SETTINGS_CATEGORIES
    .map((entry) => ({ id: entry.id, label: tr(entry.ko, entry.en), items: filtered.filter((item) => item.category === entry.id) }))
    .filter((group) => group.items.length > 0), [filtered, tr]);
  const categoryEntries = SETTINGS_CATEGORIES
    .filter((entry) => entry.id !== "other" || counts.byCategory.other || category === "other")
    .map((entry) => ({ id: entry.id, label: tr(entry.ko, entry.en) }));
  const heading = narrowed
    ? tr(`찾은 설정 ${filtered.length}개`, `${filtered.length} found`)
    : categoryEntries.find((entry) => entry.id === category)?.label ?? tr("전체", "All");

  const notice = config.error || runtime.error || connectors.isError || retention.isError ? (
    <SettingsNotice role="alert" tone="err" icon={<AlertTriangle size={15} />}>
      {tr("일부 설정을 불러오지 못했어요. 새로고침하면 다시 확인해요.", "Some settings could not be loaded. Refresh the page to try again.")}
    </SettingsNotice>
  ) : null;

  const refreshing = connection.health.isFetching;
  const tools = shownCategory === "all" && (!searching || filters.differs || filters.restart) ? (
    <div className="flex flex-wrap items-center gap-2">
      <SettingsFilterPill on={filters.differs} count={counts.differs} onToggle={() => setFilters((current) => ({ ...current, differs: !current.differs }))}>
        {tr("기본값과 다름", "Differs from default")}
      </SettingsFilterPill>
      <SettingsFilterPill on={filters.restart} count={counts.restart} onToggle={() => setFilters((current) => ({ ...current, restart: !current.restart }))}>
        {tr("재시작 필요", "Needs restart")}
      </SettingsFilterPill>
    </div>
  ) : shownCategory === "connections" ? (
    <SettingsAction
      variant="ghost"
      icon={<RefreshCw className={refreshing ? "animate-spin motion-reduce:animate-none" : undefined} />}
      disabled={refreshing}
      onClick={() => {
        void queryClient.invalidateQueries({ queryKey: PHONES_KEY });
        void connection.health.refetch();
        void connection.onboarding.refetch();
        void connectors.refetch();
        void retention.refetch();
      }}
    >
      {tr("상태 다시 확인", "Check status again")}
    </SettingsAction>
  ) : null;

  const blocks: Partial<Record<CategoryFilter, ReactNode>> = {
    usage: (
      <CardBoundary name={tr("AI 계정", "AI accounts")} isKo={isKo}>
        <SettingsProvidersPanel
          accounts={accounts}
          warningPct={Number(runtime.values.rateLimitWarningPct ?? runtime.defaults.rateLimitWarningPct ?? 80)}
          dangerPct={Number(runtime.values.rateLimitDangerPct ?? runtime.defaults.rateLimitDangerPct ?? 95)}
          tr={tr}
        />
      </CardBoundary>
    ),
    system: (
      <CardBoundary name={tr("컴퓨터", "Machines")} isKo={isKo}>
        <SettingsMachinePanel isKo={isKo} autoOpenGuide={autoOpenMachine} onAutoOpenConsumed={onAutoOpenConsumed} />
      </CardBoundary>
    ),
    connections: (
      <div className="flex min-w-0 flex-col gap-4">
        <div className="flex min-w-0 items-center gap-6">
          <div className="min-w-0 flex-1">
            <div className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{tr("처음 설정", "First-time setup")}</div>
            <Cap className="mt-0.5 block break-keep">{tr("봇, AI 서비스, 에이전트, 채널을 차례로 다시 정해요.", "Go through bots, providers, agents, and channels again.")}</Cap>
          </div>
          <SettingsAction onClick={() => setShowOnboarding(true)}>{tr("다시 하기", "Run again")}</SettingsAction>
        </div>
        <SettingsPhones isKo={isKo} tr={tr} />
      </div>
    ),
  };
  const openBlock = blocks[shownCategory] ?? null;

  const saveBar = (
    <SettingsSaveBar
      changes={changes}
      blockedReason={blockedReason}
      saving={saving && !sheetItem}
      onDiscard={() => {
        runtime.discard();
        config.discard();
        setAppDrafts({});
      }}
      onSave={() => {
        if (!blockedReason) guarded(getDangerousConfigKeys(config.edits), () => void saveAll());
      }}
      tr={tr}
    />
  );

  const search = (
    <div className="w-full sm:w-72">
      <SettingsTextField
        ref={searchRef}
        type="search"
        size="md"
        aria-label={tr("설정 찾기", "Search settings")}
        placeholder={tr("이름, 키, 설명", "Name, key, description")}
        prefix={<Search aria-hidden />}
        suffix={phone ? undefined : <kbd className="font-mono text-[11px] leading-4 text-[var(--fg-muted)]">/</kbd>}
        value={query}
        onChange={(event) => setQuery(event.target.value)}
        data-testid="settings-search-input"
      />
    </div>
  );

  return (
    <PageFrame testId="settings-page" title={tr("설정", "Settings")} actions={search}>
      {phone ? (
        <>
          <SettingsPhoneCatalog
            categories={categoryEntries}
            category={shownCategory}
            onCategory={setCategory}
            heading={heading}
            tools={tools}
            groups={groups}
            narrowed={narrowed}
            loading={loading}
            notice={notice}
            blocks={openBlock}
            onOpen={setSheetKey}
            tr={tr}
          />
          {changes.length > 0 ? <div className="mt-4">{saveBar}</div> : null}
        </>
      ) : (
        <SettingsDesktopCatalog
          categories={[{ id: "all", label: tr("전체", "All") }, ...categoryEntries]}
          category={shownCategory}
          onCategory={setCategory}
          heading={heading}
          tools={tools}
          groups={groups}
          openKey={openKey}
          loading={loading && !items.some((item) => item.source === "config" || item.source === "runtime")}
          notice={notice}
          saveBar={saveBar}
          blocks={openBlock}
          onToggle={(key) => setOpenKey((current) => (current === key ? null : key))}
          onRelated={openRelated}
          onChange={handleChange}
          onReset={handleReset}
          locked={locked}
          problemFor={problemFor}
          allItems={items}
          tr={tr}
        />
      )}

      {sheetItem ? (
        <SettingsEditSheet
          key={sheetItem.key}
          item={sheetItem}
          allItems={items}
          saving={saving}
          onClose={() => setSheetKey(null)}
          onSave={(item, value) => guarded(item.dangerous ? [item.key] : [], () => void saveOne(item, value))}
          onSelect={openRelated}
          tr={tr}
        />
      ) : null}

      <Modal
        open={Boolean(pendingDangerous)}
        onClose={() => setPendingDangerous(null)}
        title={tr("대화 초기화 기준을 바꿀까요?", "Change when conversations reset?")}
        size="sm"
      >
        <div className="space-y-4">
          <SettingsNotice tone="warn" icon={<AlertTriangle size={15} />}>
            {tr("저장하면 바로 적용될 수 있어요.", "Saving can apply this right away.")}
          </SettingsNotice>
          <ul className="m-0 list-disc pl-5 text-[13px] leading-5 break-keep">
            {pendingDangerous?.keys.map((key) => <li key={key}>{getDangerousConfigLabel(key, isKo)}</li>)}
          </ul>
          <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
            <SettingsButton variant="secondary" onClick={() => setPendingDangerous(null)}>
              {tr("취소", "Cancel")}
            </SettingsButton>
            <SettingsButton
              variant="primary"
              icon={<Check />}
              loading={saving}
              disabled={saving}
              onClick={() => {
                const run = pendingDangerous?.run;
                setPendingDangerous(null);
                run?.();
              }}
            >
              {tr("저장", "Save")}
            </SettingsButton>
          </div>
        </div>
      </Modal>

      <SettingsOnboardingOverlay
        firstSetup={connection.onboarding.data?.completed === false}
        isKo={isKo}
        onClose={() => setShowOnboarding(false)}
        open={showOnboarding}
        tr={tr}
      />
    </PageFrame>
  );
}
