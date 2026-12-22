import { ChevronLeft, ChevronRight, Minus, Plus } from "lucide-react";
import { useState, type CSSProperties, type ReactNode } from "react";
import { Cap, CardSkeleton, RowButton, StatusDot } from "../common/KitPrimitives";
import { BottomSheet } from "../common/overlay/BottomSheet";
import type { SettingsCategory } from "./SettingsCopy";
import { draftProblem, formatSettingValue, withRo, type CatalogItem, type CategoryFilter } from "./SettingsModel";
import { ChoiceControl, ItemFacts, ItemValue, RelatedSettings, currentValue, editableItem, resetLabel } from "./SettingsPanels";
import { SettingsButton, SettingsSwitch, SettingsTextField } from "./SettingsPrimitives";
import { CATEGORY_ICONS, type CatalogGroup } from "./SettingsViewLayout";

type Tr = (ko: string, en: string) => string;

const PHONE_ROW_CLASS = "border-b border-[var(--line-soft)] px-0";

function PhoneRow({ item, onOpen, tr }: { item: CatalogItem; onOpen: (key: string) => void; tr: Tr }) {
  const flagged = item.draft !== null || item.overridden;
  return (
    <RowButton className={`${PHONE_ROW_CLASS} min-h-14`} data-testid={`setting-row-${item.key}`} onClick={() => onOpen(item.key)}>
      <span className="min-w-0 flex-1">
        <span className="block text-sm leading-5 break-keep text-[var(--fg)]">{item.label}</span>
        {flagged ? (
          <span className="mt-0.5 flex items-center gap-1.5 text-xs leading-[18px] text-[var(--fg-muted)]">
            <StatusDot tone={item.draft !== null ? "info" : "neutral"} className="size-1.5" />
            {item.draft !== null ? tr("저장 전", "Not saved yet") : tr("기본값과 다름", "Differs from default")}
          </span>
        ) : null}
      </span>
      <span className="flex max-w-[48%] min-w-0 justify-end text-right">
        {item.input === "status" ? <ItemValue item={item} tr={tr} /> : (
          <span className="block text-[13px] leading-5 text-[var(--fg-dim)] [overflow-wrap:anywhere]">{formatSettingValue(currentValue(item), item, tr)}</span>
        )}
      </span>
      <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
    </RowButton>
  );
}

interface SettingsPhoneCatalogProps {
  categories: Array<{ id: SettingsCategory; label: string }>;
  category: CategoryFilter;
  onCategory: (id: CategoryFilter) => void;
  heading: string;
  tools: ReactNode;
  groups: CatalogGroup[];
  narrowed: boolean;
  loading: boolean;
  notice: ReactNode;
  blocks: ReactNode;
  onOpen: (key: string) => void;
  tr: Tr;
}

export function SettingsPhoneCatalog({ categories, category, onCategory, heading, tools, groups, narrowed, loading, notice, blocks, onOpen, tr }: SettingsPhoneCatalogProps) {
  const home = category === "all" && !narrowed;
  return (
    <div className="flex min-w-0 flex-col gap-4" data-testid="settings-catalog">
      {notice}
      {home ? (
        <>
          <nav aria-label={tr("분류", "Categories")}>
            {categories.map((entry) => {
              const Icon = CATEGORY_ICONS[entry.id];
              return (
                <RowButton key={entry.id} className={`${PHONE_ROW_CLASS} min-h-[52px]`} data-testid={`settings-category-${entry.id}`} onClick={() => onCategory(entry.id)}>
                  <Icon size={18} strokeWidth={1.75} aria-hidden className="shrink-0 text-[var(--fg-muted)]" />
                  <span className="min-w-0 flex-1 text-[15px] leading-5 text-[var(--fg)]">{entry.label}</span>
                  <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
                </RowButton>
              );
            })}
          </nav>
          {tools}
        </>
      ) : (
        <>
          <div className="flex min-w-0 flex-wrap items-center gap-1">
            {category !== "all" && !narrowed ? (
              <button
                type="button"
                aria-label={tr("분류 목록으로", "Back to categories")}
                onClick={() => onCategory("all")}
                className="-ml-3 inline-flex size-11 shrink-0 items-center justify-center rounded-[var(--r-sm)] border-0 bg-transparent text-[var(--fg-dim)]"
              >
                <ChevronLeft size={20} aria-hidden />
              </button>
            ) : null}
            <h2 className="m-0 min-w-0 flex-1 text-base leading-6 font-semibold text-[var(--fg)]" data-testid="settings-phone-title">{heading}</h2>
            {tools}
          </div>
          {groups.length > 0 ? (
            <div className="min-w-0">
              {groups.map((group) => (
                <section key={group.id} aria-label={group.label} className="min-w-0">
                  {narrowed ? <h3 className="m-0 pt-3 pb-1 text-xs leading-5 font-semibold text-[var(--fg-muted)]">{group.label}</h3> : null}
                  {group.items.map((item) => <PhoneRow key={item.key} item={item} onOpen={onOpen} tr={tr} />)}
                </section>
              ))}
            </div>
          ) : loading ? null : (
            <Cap className="block py-4 text-[13px]">{tr("맞는 설정이 없어요.", "No matching settings.")}</Cap>
          )}
          {blocks}
        </>
      )}
      {loading ? <CardSkeleton label={tr("설정을 불러오는 중…", "Loading settings…")} /> : null}
    </div>
  );
}

interface SettingsEditSheetProps {
  item: CatalogItem;
  allItems: CatalogItem[];
  saving: boolean;
  onClose: () => void;
  onSave: (item: CatalogItem, value: string) => void;
  onSelect: (key: string) => void;
  tr: Tr;
}

const SHEET_BUTTON_STYLE = {
  minHeight: 48,
  minWidth: 48,
} as CSSProperties;

const SHEET_BUTTON_HEIGHT_CLASS = "[--aui-button-clean-h:48px]!";
const SHEET_FIELD_HEIGHT_CLASS = "[--h:48px]!";

export function SettingsEditSheet({ item, allItems, saving, onClose, onSave, onSelect, tr }: SettingsEditSheetProps) {
  const [value, setValue] = useState(currentValue(item));
  const problem = draftProblem(item, value, tr);
  const editable = editableItem(item);
  const step = (delta: number) => {
    const next = (Number(value) || 0) + delta;
    setValue(String(Math.min(item.max ?? Infinity, Math.max(item.min ?? -Infinity, next))));
  };
  const shown = formatSettingValue(value, item, tr);
  const [held, setHeld] = useState(0);
  const close = () => (saving ? setHeld((count) => count + 1) : onClose());

  return (
    <BottomSheet
      key={held}
      open
      onClose={close}
      closeOnBackdrop={!saving}
      closeOnEsc={!saving}
      closeButtonClassName={saving ? "pointer-events-none opacity-40" : undefined}
      title={item.label}
    >
      <div className="flex min-w-0 flex-col gap-4" data-testid="settings-edit-sheet" aria-busy={saving || undefined}>
        {item.input === "number" ? (
          <div className="flex items-center gap-2">
            <SettingsButton
              variant="secondary"
              className={`size-12 shrink-0 ${SHEET_BUTTON_HEIGHT_CLASS}`}
              style={SHEET_BUTTON_STYLE}
              aria-label={tr("1 줄이기", "Decrease by 1")}
              icon={<Minus />}
              disabled={saving}
              onClick={() => step(-1)}
            />
            <SettingsTextField
              aria-label={item.label}
              type="number"
              inputMode="numeric"
              size="lg"
              value={value}
              placeholder={item.baseline || tr("없음", "None")}
              min={item.min}
              max={item.max}
              disabled={saving}
              className={`min-w-0 flex-1 ${SHEET_FIELD_HEIGHT_CLASS}`}
              inputClassName="text-center font-display text-xl tabular-nums"
              onChange={(event) => setValue(event.target.value)}
            />
            <SettingsButton
              variant="secondary"
              className={`size-12 shrink-0 ${SHEET_BUTTON_HEIGHT_CLASS}`}
              style={SHEET_BUTTON_STYLE}
              aria-label={tr("1 늘리기", "Increase by 1")}
              icon={<Plus />}
              disabled={saving}
              onClick={() => step(1)}
            />
          </div>
        ) : item.input === "toggle" ? (
          <SettingsSwitch
            sheet
            placement="end"
            className="min-h-12 w-full"
            label={shown}
            checked={value === "true"}
            disabled={saving}
            onChange={(event) => setValue(String(event.target.checked))}
          />
        ) : item.input === "choice" ? (
          <ChoiceControl
            item={item}
            value={value}
            label={item.label}
            size="lg"
            className={`w-full ${SHEET_FIELD_HEIGHT_CLASS}`}
            disabled={saving}
            onChange={setValue}
          />
        ) : item.input === "text" ? (
          <SettingsTextField
            aria-label={item.label}
            size="lg"
            value={value}
            disabled={saving}
            className={SHEET_FIELD_HEIGHT_CLASS}
            inputClassName="font-mono"
            onChange={(event) => setValue(event.target.value)}
          />
        ) : (
          <ItemValue item={item} tr={tr} />
        )}
        <ItemFacts item={item} pending={editable ? value : null} problem={problem} fullDescription tr={tr} />
        <RelatedSettings item={item} items={allItems} onSelect={onSelect} disabled={saving} tr={tr} />
        {editable ? (
          <div className="flex gap-2">
            {item.resetTo != null ? (
              <SettingsButton
                variant="secondary"
                className={`flex-1 ${SHEET_BUTTON_HEIGHT_CLASS}`}
                style={SHEET_BUTTON_STYLE}
                disabled={saving}
                onClick={() => setValue(item.resetTo ?? "")}
              >
                {resetLabel(item, tr, true)}
              </SettingsButton>
            ) : null}
            <SettingsButton
              variant="primary"
              className={`flex-[2] ${SHEET_BUTTON_HEIGHT_CLASS}`}
              style={SHEET_BUTTON_STYLE}
              loading={saving}
              disabled={saving || Boolean(problem) || value === item.saved}
              onClick={() => onSave(item, value)}
            >
              {item.input === "text" || item.input === "choice" ? tr("저장", "Save") : tr(`${withRo(shown)} 저장`, `Save ${shown}`)}
            </SettingsButton>
          </div>
        ) : null}
      </div>
    </BottomSheet>
  );
}
