import { useState, type ReactNode } from "react";
import { Button } from "../kit/free/button-clean";
import { MeterBar, Num, cn, ROW_HOVER_CLASS, SELECTED_ROW_STYLE } from "./common/KitPrimitives";

export interface ShareRowItem {
  id: string;
  label: string;
  value: number;
  extra?: string;
}

export function shareText(share: number): string {
  if (share <= 0) return "0%";
  if (share < 1) return "<1%";
  return `${Math.round(share)}%`;
}

export function ShareRows({
  items, ariaLabel, format, rowLabel, selectedId = null, onSelect, renderDetail, limit = 8, total: givenTotal, moreLabel, dense = false, className, testId,
}: {
  items: ShareRowItem[];
  ariaLabel: string;
  format: (value: number) => string;
  rowLabel: (label: string, value: string, share: string) => string;
  selectedId?: string | null;
  onSelect?: (id: string) => void;
  renderDetail?: (id: string) => ReactNode;
  limit?: number;
  total?: number;
  moreLabel: (rest: number) => string;
  dense?: boolean;
  className?: string;
  testId?: string;
}) {
  const [all, setAll] = useState(false);
  const total = givenTotal ?? items.reduce((sum, item) => sum + Math.max(0, item.value), 0);
  const peak = items.reduce((max, item) => Math.max(max, item.value), 0);
  const shown = all || items.length <= limit + 1 ? items : items.slice(0, limit);
  const rest = items.length - shown.length;
  return (
    <div className={cn("@container/share min-w-0", className)}>
      <ul aria-label={ariaLabel} data-testid={testId} className="m-0 min-w-0 list-none p-0">
        {shown.map((item) => {
          const share = shareText(total > 0 ? (Math.max(0, item.value) / total) * 100 : 0);
          const selected = item.id === selectedId;
          const rowClass = cn("flex min-h-10 w-full min-w-0 items-center gap-3 border-0 bg-transparent py-2 text-left text-[13px] leading-5 pointer-coarse:min-h-11", dense ? "px-0" : "px-3 sm:px-4");
          const body = (
            <>
              <span className="min-w-0 flex-1 truncate text-[var(--fg)]" title={item.label}>{item.label}</span>
              <MeterBar ratio={peak > 0 ? item.value / peak : 0} className={cn("w-[22%] max-w-40 min-w-12 shrink-0", item.extra && "hidden @min-[30rem]/share:block")} />
              <Num className="w-14 shrink-0 text-right text-[var(--fg)]">{format(item.value)}</Num>
              <Num className="w-9 shrink-0 text-right text-xs text-[var(--fg-muted)]">{share}</Num>
              {item.extra ? <Num className="w-14 shrink-0 text-right text-[var(--fg-dim)]">{item.extra}</Num> : null}
            </>
          );
          return (
            <li key={item.id} className="border-t border-[var(--line-soft)] first:border-t-0">
              {onSelect ? (
                <button
                  type="button"
                  data-share-row={item.id}
                  aria-label={rowLabel(item.label, format(item.value), share)}
                  aria-expanded={renderDetail ? selected : undefined}
                  aria-current={!renderDetail && selected ? "true" : undefined}
                  onClick={() => onSelect(item.id)}
                  className={cn(rowClass, "cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--th-focus-ring,var(--accent))]", ROW_HOVER_CLASS)}
                  style={selected && !renderDetail ? SELECTED_ROW_STYLE : undefined}
                >
                  {body}
                </button>
              ) : (
                <div data-share-row={item.id} className={rowClass}>{body}</div>
              )}
              {selected && renderDetail ? <div className={cn("pb-3", dense ? "" : "px-3 sm:px-4")}>{renderDetail(item.id)}</div> : null}
            </li>
          );
        })}
      </ul>
      {rest > 0 ? (
        <div className={cn("border-t border-[var(--line-soft)] py-1", dense ? "" : "px-1 sm:px-2")}>
          <Button variant="ghost" size="sm" onClick={() => setAll(true)}>{moreLabel(rest)}</Button>
        </div>
      ) : null}
    </div>
  );
}
