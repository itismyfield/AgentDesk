import { useId, type ReactNode } from "react";
import { ChevronRight, RotateCcw } from "lucide-react";
import { Button } from "../../kit/free/button-clean";
import { Loading, Skeleton } from "../../kit/free/skeleton-clean";
import { cn, StatusDot } from "../common/KitPrimitives";
import { extractRawChannelSnowflake, formatDiscordSummary, type DiscordTargetSummary } from "./discord-routing";

export const DETAIL_LIST_CLASS = "m-0 flex min-w-0 list-none flex-col p-0";
export const DETAIL_ROW_CLASS = "flex min-w-0 items-start gap-2.5 border-t border-(--line-soft) py-2 first:border-t-0 first:pt-0 last:pb-0";

export function DiscordSummaryLabel({ summary, shortenIdWith }: {
  summary: DiscordTargetSummary;
  shortenIdWith?: string;
}) {
  const rawId = shortenIdWith ? extractRawChannelSnowflake(summary.title) : null;
  const label = formatDiscordSummary(rawId ? { ...summary, title: `${shortenIdWith} · ...${rawId.slice(-6)}` } : summary);
  const href = summary.deepLink ?? summary.webUrl;
  const font = rawId ? "font-mono text-xs" : "text-[13px] font-medium";
  if (!href) {
    return (
      <span className={`block min-w-0 flex-1 truncate ${font} text-(--fg)`} title={rawId ?? label}>
        {label}
      </span>
    );
  }

  return (
    <a
      href={href}
      className={`block min-w-0 flex-1 truncate rounded-sm ${font} leading-11 text-(--fg) hover:underline sm:leading-5 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]`}
      title={rawId ?? href}
    >
      {label}
    </a>
  );
}

export function DiscordDeepLinkChip({
  deepLink,
  label,
}: {
  deepLink: string | null;
  label: string;
}) {
  if (!deepLink) return null;
  return (
    <a
      href={deepLink}
      className="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-(--r-sm) px-2 text-xs text-(--fg-muted) hover:bg-(--bg-3) hover:text-(--fg) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))] sm:min-h-7 sm:min-w-0"
      title={deepLink}
    >
      {label}
    </a>
  );
}

export interface DetailFold {
  foldable: boolean;
  open: boolean;
  keepMounted?: boolean;
  onToggle: () => void;
}

export function AgentDetailSection({
  title,
  summary,
  aside,
  fold,
  testId,
  className,
  children,
}: {
  title: ReactNode;
  summary?: ReactNode;
  aside?: ReactNode;
  fold?: DetailFold;
  testId?: string;
  className?: string;
  children: ReactNode;
}) {
  const bodyId = useId();
  if (fold?.foldable) {
    const mounted = fold.open || fold.keepMounted;
    return (
      <section className={cn("flex min-w-0 flex-col border-t border-(--line-soft)", className)} data-testid={testId}>
        <h3 className="m-0">
          <button
            type="button"
            aria-expanded={fold.open}
            aria-controls={mounted ? bodyId : undefined}
            onClick={fold.onToggle}
            className="flex min-h-12 w-full min-w-0 items-center gap-2 rounded-(--r-sm) text-left text-[13px] font-semibold text-(--fg) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]"
          >
            <span className="min-w-0 flex-1 truncate">{title}</span>
            {summary != null ? <span className="min-w-0 truncate text-xs font-normal text-(--fg-muted)">{summary}</span> : null}
            <ChevronRight aria-hidden size={14} className={`shrink-0 text-(--fg-muted) transition-transform motion-reduce:transition-none ${fold.open ? "rotate-90" : ""}`} />
          </button>
        </h3>
        {mounted ? <div id={bodyId} hidden={!fold.open} className="flex min-w-0 flex-col gap-2.5 pb-4">{children}</div> : null}
      </section>
    );
  }
  return (
    <section className="flex min-w-0 flex-col gap-2.5 border-t border-(--line-soft) py-4" data-testid={testId}>
      <div className="flex min-w-0 items-center justify-between gap-2">
        <h3 className="m-0 text-[13px] leading-5 font-semibold text-(--fg)">{title}</h3>
        {aside ?? (summary != null ? <span className="min-w-0 truncate text-xs text-(--fg-muted)">{summary}</span> : null)}
      </div>
      {children}
    </section>
  );
}

export function SectionLoading({ label }: { label: string }) {
  return (
    <Loading label={label} className="flex flex-col gap-2">
      <Skeleton width="72%" height={10} />
      <Skeleton width="48%" height={10} />
    </Loading>
  );
}

export function SectionEmpty({ children }: { children: ReactNode }) {
  return <p className="m-0 text-[13px] leading-5 text-(--fg-muted)">{children}</p>;
}

export function SectionErrorRetry({ message, retryLabel, onRetry }: { message: string; retryLabel: string; onRetry?: () => void }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 text-[13px] leading-5 text-(--fg-dim)">
      <span className="flex min-w-0 items-center gap-2"><StatusDot tone="warn" />{message}</span>
      {onRetry ? (
        <Button variant="secondary" size="sm" icon={<RotateCcw size={13} aria-hidden />} onClick={onRetry}>
          {retryLabel}
        </Button>
      ) : null}
    </div>
  );
}
