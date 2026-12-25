import { Desc, KitCard } from "../common/KitPrimitives";
import { formatSettingValue, type CatalogItem } from "./SettingsModel";
import { SettingsButton } from "./SettingsPrimitives";

interface SettingsSaveBarProps {
  changes: CatalogItem[];
  blockedReason: string | null;
  saving: boolean;
  onDiscard: () => void;
  onSave: () => void;
  tr: (ko: string, en: string) => string;
}

export function SettingsSaveBar({ changes, blockedReason, saving, onDiscard, onSave, tr }: SettingsSaveBarProps) {
  if (changes.length === 0 && !saving) return null;
  const first = changes[0];
  const more = changes.length > 1 ? tr(` 외 ${changes.length - 1}건`, ` and ${changes.length - 1} more`) : "";
  const summary = first
    ? `${first.label} ${formatSettingValue(first.saved, first, tr)} → ${formatSettingValue(first.draft ?? "", first, tr)}${more}`
    : "";
  return (
    <div role="region" aria-label={tr("저장하지 않은 변경", "Unsaved changes")} data-testid="settings-save-bar" className="sticky bottom-3 z-20">
      <KitCard style={{ boxShadow: "var(--shadow-md)" }}>
        <div className="flex flex-wrap items-center gap-3 px-4 py-2.5">
          <Desc aria-live="polite" className={blockedReason ? "min-w-0 flex-[1_1_16rem] break-keep [overflow-wrap:anywhere] text-[var(--err)]" : "min-w-0 flex-[1_1_16rem] break-keep [overflow-wrap:anywhere] text-[var(--fg)]"}>
            {blockedReason ?? summary}
          </Desc>
          <div className="ml-auto flex shrink-0 gap-2">
            <SettingsButton variant="ghost" size="sm" onClick={onDiscard} disabled={saving}>
              {tr("취소", "Cancel")}
            </SettingsButton>
            <SettingsButton variant="primary" size="sm" loading={saving} onClick={onSave} disabled={saving || Boolean(blockedReason)}>
              {saving ? tr("저장 중…", "Saving…") : tr("저장", "Save")}
            </SettingsButton>
          </div>
        </div>
      </KitCard>
    </div>
  );
}
