import { useQuery } from "@tanstack/react-query";
import { ArrowRight, RefreshCw } from "lucide-react";
import { getSettingsChannelName } from "../../api/settingsRuntime";
import { Select } from "../../kit/free/select-clean";
import { FreshnessIndicator } from "../common/FreshnessIndicator";
import { Cap, Desc, Num, RuleItem, StatusDot, cn, toneText, type DotTone } from "../common/KitPrimitives";
import { STALE_AFTER_MS } from "../OpsPageModel";
import { applyText, defaultText, formatSettingValue, rowNote, shortDescription, withRo, type CatalogItem } from "./SettingsModel";
import { DetailItem, DetailList, SELECT_TOKEN_CLASS, SettingsAction, SettingsNotice, SettingsSwitch, SettingsTextField } from "./SettingsPrimitives";

type Tr = (ko: string, en: string) => string;

const DISCORD_ID_PATTERN = /^\d{17,20}$/;

export const editableItem = (item: CatalogItem) => ["toggle", "number", "text", "choice"].includes(item.input);

export function ChoiceControl({
  item,
  value,
  label,
  size,
  className,
  disabled,
  onChange,
}: {
  item: CatalogItem;
  value: string;
  label: string;
  size: "sm" | "md" | "lg";
  className: string;
  disabled?: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <Select
      aria-label={label}
      size={size}
      className={`${SELECT_TOKEN_CLASS} ${className}`}
      value={value}
      disabled={disabled}
      onChange={onChange}
      options={item.options ?? []}
    />
  );
}

export function resetLabel(item: CatalogItem, tr: Tr, short = false): string {
  if (item.resetTo === "" && item.baseline === null) {
    return short ? tr("공통 값 따르기", "Use shared value") : tr("공통 값을 따르게 되돌리기", "Follow the shared value again");
  }
  const value = formatSettingValue(item.baseline ?? item.resetTo ?? "", item, tr);
  return short ? tr(`기본값 ${value}`, `Default ${value}`) : tr(`기본값 ${withRo(value)} 되돌리기`, `Reset to default (${value})`);
}

export const currentValue = (item: CatalogItem) => item.draft ?? item.saved;

const STATUS_DOT_TONE: Record<"ok" | "warn" | "unknown", DotTone> = {
  ok: "ok",
  warn: "warn",
  unknown: "neutral",
};

export function ItemValue({ item, tr }: { item: CatalogItem; tr: Tr }) {
  const status = item.input === "status" && item.status ? STATUS_DOT_TONE[item.status.tone] : null;
  return (
    <Num className="inline-flex min-w-0 items-center gap-2 text-left text-[13px] leading-5 break-keep text-[var(--fg-dim)]" style={{ color: status ? toneText(status) : undefined }}>
      {status ? <StatusDot tone={status} /> : null}
      {formatSettingValue(item.saved, item, tr)}
    </Num>
  );
}

export function ItemSummary({ item, problem, tr }: { item: CatalogItem; problem?: string | null; tr: Tr }) {
  const description = [shortDescription(item), item.applies.startsWith("config") ? tr("설정 파일에서만 바꿔요.", "Changed only in the config file.") : ""].filter(Boolean).join(" ");
  const note = rowNote(item, tr);
  return (
    <>
      {description ? <Cap className="mt-0.5 block leading-[18px] break-keep">{description}</Cap> : null}
      {problem || note ? (
        <span
          data-testid={`setting-note-${item.key}`}
          className={cn("mt-1 flex items-center gap-1.5 text-xs leading-[18px] break-keep", problem ? "text-[var(--err)]" : "text-[var(--fg-dim)]")}
        >
          <StatusDot tone={problem ? "err" : item.draft !== null ? "info" : "neutral"} className="size-1.5" />
          {problem ?? note}
        </span>
      ) : null}
    </>
  );
}

interface InlineControlProps {
  item: CatalogItem;
  label: string;
  invalid?: boolean;
  disabled?: boolean;
  onChange: (value: string) => void;
  tr: Tr;
}

export function InlineControl({ item, label, invalid, disabled, onChange, tr }: InlineControlProps) {
  const value = currentValue(item);
  if (item.input === "toggle") {
    return <SettingsSwitch aria-label={label} checked={value === "true"} disabled={disabled} onChange={(event) => onChange(String(event.target.checked))} />;
  }
  if (item.input === "choice") {
    return <ChoiceControl item={item} value={value} label={label} size="md" className="w-44" disabled={disabled} onChange={onChange} />;
  }
  if (item.input === "number" || item.input === "text") {
    const numeric = item.input === "number";
    return (
      <SettingsTextField
        size="md"
        aria-label={label}
        aria-invalid={invalid || undefined}
        type={numeric ? "number" : "text"}
        inputMode={numeric ? "numeric" : undefined}
        min={item.min}
        max={item.max}
        value={value}
        placeholder={item.baseline || tr("없음", "None")}
        disabled={disabled}
        className={numeric ? "w-[88px]" : "w-44"}
        inputClassName={numeric ? "text-right font-display tabular-nums" : "font-mono"}
        onChange={(event) => onChange(event.target.value)}
      />
    );
  }
  return <ItemValue item={item} tr={tr} />;
}

function ChannelName({ id, tr }: { id: string; tr: Tr }) {
  const valid = DISCORD_ID_PATTERN.test(id);
  const channel = useQuery({
    queryKey: ["settings", "discord-channel", id],
    queryFn: () => getSettingsChannelName(id),
    enabled: valid,
    staleTime: 5 * 60_000,
    retry: false,
  });
  if (!id) return <>{tr("정하지 않음", "Not set")}</>;
  if (!valid) return <span className="text-[var(--warn)]">{tr("17~20자리 숫자가 아니에요", "Not a 17–20 digit ID")}</span>;
  if (channel.isPending) return <>{tr("확인 중…", "Checking…")}</>;
  if (channel.isError || !channel.data) return <span className="text-[var(--warn)]">{tr("채널을 찾지 못했어요", "Channel not found")}</span>;
  return <>#{channel.data}</>;
}

interface ItemFactsProps {
  item: CatalogItem;
  pending?: string | null;
  problem?: string | null;
  fullDescription?: boolean;
  tr: Tr;
}

export function ItemFacts({ item, pending = item.draft, problem, fullDescription = false, tr }: ItemFactsProps) {
  const apply = applyText(item, tr);
  const { status } = item;
  const changed = pending !== null && pending !== item.saved;
  const text = fullDescription ? item.description : item.description.slice(shortDescription(item).length).trim();
  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid={`settings-facts-${item.key}`}>
      {text ? <Desc className="block leading-5 break-keep">{text}</Desc> : null}
      <DetailList>
        {item.source === "status" ? (
          status?.facts.map(([label, value, note]) => (
            <DetailItem key={label} label={label}>
              {value}
              {note ? <Cap className="ml-2">{note}</Cap> : null}
            </DetailItem>
          ))
        ) : (
          <>
            {changed || item.saved === "" ? <DetailItem label={tr("저장된 값", "Saved")}>{formatSettingValue(item.saved, item, tr)}</DetailItem> : null}
            {changed ? <DetailItem label={tr("고칠 값", "New value")}>{formatSettingValue(pending, item, tr)}</DetailItem> : null}
            <DetailItem label={tr("기본값", "Default")}>{defaultText(item, tr)}</DetailItem>
          </>
        )}
        {apply ? <DetailItem label={tr("적용", "Applies")}>{apply}</DetailItem> : null}
        {item.key.endsWith("_channel_id") ? (
          <DetailItem label={tr("채널", "Channel")}><ChannelName id={(pending ?? item.saved).trim()} tr={tr} /></DetailItem>
        ) : null}
        <DetailItem label={tr("설정 키", "Key")}><code className="font-mono text-xs">{item.key}</code></DetailItem>
      </DetailList>
      {problem ? <p role="alert" className="m-0 text-xs leading-5 text-[var(--err)]">{problem}</p> : null}
      {status?.failed ? (
        <SettingsNotice role="alert" tone="err">
          {tr("최근 확인이 실패해서 마지막으로 받은 값을 보여 줘요.", "The latest check failed. Showing the last values received.")}
        </SettingsNotice>
      ) : null}
      {status?.notes?.length ? (
        <ul className="m-0 flex list-none flex-col gap-2 p-0" data-testid="settings-status-notes">
          {status.notes.map((note, index, notes) => (
            <li key={`${note.tooltip}-${note.title}`} className="min-w-0">
              <RuleItem tone={note.tone === "danger" ? "err" : "warn"}>
                <span className="text-[var(--fg)]" title={note.tooltip}>{note.title}</span>
                {note.count !== undefined ? <Num className="ml-2 text-[var(--fg-muted)]">{note.count.toLocaleString()}</Num> : null}
                {note.detail !== notes[index - 1]?.detail ? <Cap className="mt-0.5 block">{note.detail}</Cap> : null}
              </RuleItem>
            </li>
          ))}
        </ul>
      ) : null}
      {status?.steps ? (
        <div className="min-w-0">
          <Cap className="block font-medium">{tr("설정 방법", "How to set up")}</Cap>
          <ul lang={status.steps.translated ? undefined : "en"} className="m-0 mt-1 flex list-disc flex-col gap-1 pl-4 text-[13px] leading-5 text-[var(--fg)]">
            {status.steps.lines.map((line) => (
              <li key={line} className={cn("[overflow-wrap:anywhere]", status.steps?.translated ? "break-keep" : "font-mono text-xs leading-5")}>{line}</li>
            ))}
          </ul>
        </div>
      ) : null}
      {status?.updatedAt || status?.refresh ? (
        <div className="flex min-w-0 flex-wrap items-center gap-3">
          {status.refresh ? (
            <SettingsAction icon={<RefreshCw />} disabled={status.refresh.busy} onClick={status.refresh.run}>
              {tr("다시 확인", "Check again")}
            </SettingsAction>
          ) : null}
          {status.updatedAt ? (
            <FreshnessIndicator
              timestamp={status.updatedAt}
              label={tr("확인", "Checked")}
              staleAfterSeconds={STALE_AFTER_MS / 1000}
              criticalAfterSeconds={(STALE_AFTER_MS * 3) / 1000}
            />
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export function RelatedSettings({
  item,
  items,
  onSelect,
  disabled,
  tr,
}: {
  item: CatalogItem;
  items: CatalogItem[];
  onSelect: (key: string) => void;
  disabled?: boolean;
  tr: Tr;
}) {
  const links = item.related
    .map((link) => ({ link, target: items.find((candidate) => candidate.key === link.key) }))
    .filter((entry): entry is { link: CatalogItem["related"][number]; target: CatalogItem } => Boolean(entry.target));
  if (links.length === 0) return null;
  return (
    <div className="min-w-0">
      <Cap className="block font-medium">{tr("함께 보는 설정", "Related settings")}</Cap>
      <ul className="m-0 mt-0.5 flex list-none flex-col p-0">
        {links.map(({ link, target }) => (
          <li key={link.key}>
            <button
              type="button"
              disabled={disabled}
              onClick={() => onSelect(target.key)}
              className="flex min-h-8 w-full min-w-0 items-center gap-2 rounded-[var(--r-sm)] border-0 bg-transparent py-1 text-left text-[13px] leading-5 text-[var(--fg)] hover:underline disabled:cursor-not-allowed disabled:opacity-50 max-[899px]:min-h-11 pointer-coarse:min-h-11"
            >
              <ArrowRight size={13} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
              <span className="min-w-0 break-keep">
                {target.label}
                {link.noteKo ? <Cap className="ml-2">{tr(link.noteKo, link.noteEn ?? link.noteKo)}</Cap> : null}
              </span>
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}
