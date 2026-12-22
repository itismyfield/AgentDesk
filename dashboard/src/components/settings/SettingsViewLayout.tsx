import { ChevronDown, CircleHelp, Gauge, LayoutList, Plug, RotateCcw, Scissors, SearchX, SlidersHorizontal, type LucideIcon } from "lucide-react";
import { useId, type ReactNode } from "react";
import { EmptyState } from "../../kit/free/empty-state-clean";
import { CardSkeleton, ROW_HOVER_CLASS, cn } from "../common/KitPrimitives";
import type { SettingsCategory } from "./SettingsCopy";
import { isResetValue, type CatalogItem, type CategoryFilter } from "./SettingsModel";
import { InlineControl, ItemFacts, ItemSummary, RelatedSettings, currentValue, editableItem, resetLabel } from "./SettingsPanels";
import { SettingsAction, SettingsSectionHead } from "./SettingsPrimitives";

type Tr = (ko: string, en: string) => string;

export interface CatalogGroup {
  id: SettingsCategory;
  label: string;
  items: CatalogItem[];
}

export const CATEGORY_ICONS: Record<CategoryFilter, LucideIcon> = {
  all: LayoutList,
  system: SlidersHorizontal,
  usage: Gauge,
  context: Scissors,
  connections: Plug,
  other: CircleHelp,
};

interface CatalogActions {
  onToggle: (key: string) => void;
  onRelated: (key: string) => void;
  onChange: (item: CatalogItem, value: string) => void;
  onReset: (item: CatalogItem) => void;
  locked: (item: CatalogItem) => boolean;
  problemFor: (key: string) => string | null;
  allItems: CatalogItem[];
  tr: Tr;
}

interface SettingsDesktopCatalogProps extends CatalogActions {
  categories: Array<{ id: CategoryFilter; label: string }>;
  category: CategoryFilter;
  onCategory: (id: CategoryFilter) => void;
  heading: string;
  tools: ReactNode;
  groups: CatalogGroup[];
  openKey: string | null;
  loading: boolean;
  notice: ReactNode;
  saveBar: ReactNode;
  blocks: ReactNode;
}

export const settingRowId = (key: string) => `setting-${key}`;

export function resettable(item: CatalogItem): boolean {
  return editableItem(item) && item.resetTo != null && !isResetValue(item, currentValue(item));
}

export function SettingsDesktopCatalog(props: SettingsDesktopCatalogProps) {
  const { categories, category, onCategory, heading, tools, groups, openKey, loading, notice, saveBar, blocks, tr } = props;
  return (
    <div className="flex min-w-0 items-start gap-8 min-[1200px]:gap-12" data-testid="settings-catalog">
      <nav aria-label={tr("분류", "Categories")} className="sticky top-5 flex w-[168px] shrink-0 flex-col gap-px">
        {categories.map((entry) => {
          const Icon = CATEGORY_ICONS[entry.id];
          return (
            <button
              key={entry.id}
              type="button"
              aria-current={entry.id === category ? "true" : undefined}
              data-testid={`settings-category-${entry.id}`}
              onClick={() => onCategory(entry.id)}
              className={cn(
                "flex min-h-8 w-full items-center gap-2.5 rounded-[var(--r-sm)] border-0 bg-transparent px-2.5 text-left text-[13.5px] leading-5 text-[var(--fg-dim)] pointer-coarse:min-h-11",
                ROW_HOVER_CLASS,
                "aria-[current=true]:bg-[var(--bg-3)] aria-[current=true]:font-medium aria-[current=true]:text-[var(--fg)]",
              )}
            >
              <Icon size={15} strokeWidth={1.75} aria-hidden className="shrink-0" />
              <span className="min-w-0 break-keep">{entry.label}</span>
            </button>
          );
        })}
      </nav>

      <div className="flex max-w-[720px] min-w-0 flex-1 flex-col gap-9">
        {notice}
        <section aria-label={tr("설정 목록", "Settings list")} className="min-w-0">
          <SettingsSectionHead level={2} title={heading} actions={tools} />
          {loading ? (
            <CardSkeleton label={tr("설정을 불러오는 중…", "Loading settings…")} rows={4} />
          ) : groups.length === 0 ? (
            <EmptyState
              icon={<SearchX aria-hidden />}
              title={tr("맞는 설정이 없어요", "No matching settings")}
              text={tr("다른 말로 찾아보세요.", "Try another search.")}
            />
          ) : (
            groups.map((group) => (
              <section key={group.id} aria-label={group.label} data-testid={`settings-group-${group.id}`} className="min-w-0">
                {groups.length > 1 || category === "all" ? (
                  <h3 className="m-0 pt-6 pb-1 text-xs leading-5 font-semibold text-[var(--fg-muted)]">{group.label}</h3>
                ) : null}
                {group.items.map((item) => (
                  <CatalogRow key={item.key} {...props} item={item} open={item.key === openKey} />
                ))}
              </section>
            ))
          )}
        </section>
        {blocks}
        {saveBar}
      </div>
    </div>
  );
}

function CatalogRow({ item, open, onToggle, onRelated, onChange, onReset, locked, problemFor, allItems, tr }: CatalogActions & { item: CatalogItem; open: boolean }) {
  const detailId = useId();
  const problem = problemFor(item.key);
  return (
    <div id={settingRowId(item.key)} data-testid={`setting-row-${item.key}`} className="scroll-my-6 border-b border-[var(--line-soft)]">
      <div className="flex min-h-[60px] min-w-0 items-center gap-6 py-3">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={open ? detailId : undefined}
          onClick={() => onToggle(item.key)}
          className="group min-w-0 flex-1 rounded-[var(--r-sm)] border-0 bg-transparent p-0 text-left"
        >
          <span className="flex items-center gap-1.5 text-[13.5px] leading-5 font-medium text-[var(--fg)]">
            <span className="min-w-0 break-keep">{item.label}</span>
            <ChevronDown
              size={14}
              aria-hidden
              className={cn("shrink-0 text-[var(--fg-faint)] transition-transform group-hover:text-[var(--fg)] motion-reduce:transition-none", open && "rotate-180")}
            />
          </span>
          <ItemSummary item={item} problem={problem} tr={tr} />
        </button>
        <div className="flex max-w-[55%] shrink-0 justify-end text-right">
          <InlineControl
            item={item}
            label={item.label}
            invalid={Boolean(problem)}
            disabled={locked(item)}
            onChange={(value) => onChange(item, value)}
            tr={tr}
          />
        </div>
      </div>
      {open ? (
        <div id={detailId} className="flex min-w-0 flex-col items-start gap-4 pb-5" data-testid="settings-inline-details">
          <ItemFacts item={item} tr={tr} />
          <RelatedSettings item={item} items={allItems} onSelect={onRelated} tr={tr} />
          {resettable(item) ? (
            <SettingsAction icon={<RotateCcw />} disabled={locked(item)} onClick={() => onReset(item)}>
              {resetLabel(item, tr)}
            </SettingsAction>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
