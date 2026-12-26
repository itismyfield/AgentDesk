import { useId, useState, type ReactNode, type RefObject } from "react";
import { useI18n } from "../../i18n";
import { Cap, StatusDot, cn, toneText, type DotTone } from "../common/KitPrimitives";

export interface ChecklistItem {
  key: string;
  label: string;
  ok: boolean;
  detail: string;
}

export type { OnboardingCompletionChecklistItem as CompletionChecklistItem } from "../../api/generated/dashboardResponses";
import type { OnboardingCompletionChecklistItem as CompletionChecklistItem } from "../../api/generated/dashboardResponses";

export interface StepStatusItem {
  step: number;
  label: string;
  status: "complete" | "active" | "blocked" | "pending";
}

export function secretaryDescription(tr: (ko: string, en: string) => string) {
  return tr(
    "일반 에이전트와 달리 사람의 요청에 먼저 접수를 알리고, 넓게 조사하며, 결제·발송 전에는 물어봐요.",
    "Unlike a general agent, a secretary first acknowledges human requests, researches broadly, and asks before paying or sending.",
  );
}

export function StepIntro({ headingRef, title, children }: { headingRef: RefObject<HTMLHeadingElement | null>; title: string; children?: ReactNode }) {
  return (
    <div className="text-center">
      <h2 ref={headingRef} tabIndex={-1} className="m-0 text-[22px] leading-7 font-semibold tracking-[-0.02em] break-keep text-[var(--fg)] outline-none">{title}</h2>
      {children ? <p className="m-0 mt-2 text-[13.5px] leading-5 break-keep text-[var(--fg-dim)]">{children}</p> : null}
    </div>
  );
}

export function WizardSection({ title, tip, note, children }: { title: string; tip?: string; note?: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex min-w-0 flex-col gap-2.5">
      <div className="flex min-h-7 items-center gap-1.5">
        <h3 className="m-0 text-[13.5px] leading-5 font-semibold text-[var(--fg)]">{title}</h3>
        {note ? <Cap>{note}</Cap> : null}
        {tip ? <Tip text={tip} /> : null}
      </div>
      {children}
    </section>
  );
}

export function StatusRow({ tone, name, note, label, state, lines = [], children }: {
  tone: DotTone; name: ReactNode; note?: string; label: string; state?: string; lines?: string[]; children?: ReactNode;
}) {
  return (
    <li data-state={state} className="flex min-w-0 items-start gap-3 border-b border-[var(--line-soft)] py-3.5">
      <StatusDot tone={tone} className="mt-[7px]" />
      <div className="min-w-0 flex-1 leading-5">
        <span className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{name}</span>
        {note ? <Cap className="ml-2">{note}</Cap> : null}
        {lines.map((line) => <Cap key={line} className="mt-0.5 block leading-[18px] whitespace-pre-wrap [overflow-wrap:anywhere]">{line}</Cap>)}
        {children}
      </div>
      <span className="shrink-0 text-[13px] leading-5 text-[var(--fg-dim)]" style={{ color: tone === "neutral" ? undefined : toneText(tone) }}>{label}</span>
    </li>
  );
}

export const STATUS_LIST = "m-0 list-none border-t border-[var(--line-soft)] p-0";

export function Tip({ text }: { text: string }) {
  const id = useId();
  const [position, setPosition] = useState<{ left: number; top: number } | null>(null);
  return (
    <span className="inline-flex shrink-0">
      <button type="button" aria-label={text} aria-expanded={Boolean(position)} aria-describedby={position ? id : undefined}
        className="inline-flex size-7 items-center justify-center rounded-full border-0 bg-transparent text-xs font-medium text-[var(--fg-muted)] hover:text-[var(--fg)] max-[899px]:size-11 pointer-coarse:size-11"
        onBlur={() => setPosition(null)} onKeyDown={event => { if (event.key === "Escape") setPosition(null); }}
        onClick={event => {
          const rect = event.currentTarget.getBoundingClientRect();
          setPosition(position ? null : { left: Math.max(16, Math.min(rect.left, window.innerWidth - 304)), top: Math.max(16, Math.min(rect.bottom + 4, window.innerHeight - 200)) });
        }}>
        <span aria-hidden className="inline-flex size-4 items-center justify-center rounded-full border border-[var(--line)] text-[11px] leading-none">?</span>
      </button>
      {position ? <span id={id} role="tooltip" className="pointer-events-none fixed z-[90] max-h-40 w-[min(18rem,calc(100vw-2rem))] overflow-y-auto rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] px-3 py-2.5 text-xs leading-5 font-normal break-keep whitespace-pre-wrap text-[var(--fg)] shadow-[var(--shadow-md)]" style={position}>{text}</span> : null}
    </span>
  );
}

export function ChecklistPanel({ title, items, verbose = false }: { title: string; items: ChecklistItem[] | CompletionChecklistItem[]; verbose?: boolean }) {
  const { t } = useI18n();
  return (
    <section aria-label={title} className="min-w-0 border-t border-[var(--line-soft)] pt-4">
      <h3 className="m-0 mb-2 text-xs leading-5 font-semibold text-[var(--fg-muted)]">{title}</h3>
      <ul className="m-0 flex list-none flex-col gap-2 p-0">
        {items.map((item) => (
          <li key={item.key} className="flex min-w-0 items-start gap-2.5 text-[13px] leading-5">
            <StatusDot tone={item.ok ? "ok" : "warn"} className="mt-[7px]" />
            <span className="min-w-0 break-keep">
              <span className="text-[var(--fg)]">{item.label}</span>
              <span className={item.ok ? "sr-only" : "text-[var(--warn-fg)]"}>{item.ok ? t({ ko: " · 완료", en: " · Done", ja: " · 完了", zh: " · 已完成" }) : t({ ko: " · 확인 필요", en: " · Needs attention", ja: " · 要確認", zh: " · 需要确认" })}</span>
              {verbose || !item.ok ? <Cap className="block leading-[18px] [overflow-wrap:anywhere]">{item.detail}</Cap> : null}
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

const STEP_BAR_CLASS: Record<StepStatusItem["status"], string> = {
  complete: "bg-[var(--accent)]",
  active: "bg-[var(--accent)]",
  blocked: "bg-[var(--warn)]",
  pending: "bg-[var(--line)]",
};

export function StepStatusRail({
  items,
  isKo,
  setItemRef,
}: {
  items: StepStatusItem[];
  isKo: boolean;
  setItemRef: (step: number, node: HTMLDivElement | null) => void;
}) {
  const statusLabel: Record<StepStatusItem["status"], string> = {
    complete: isKo ? "끝남" : "Complete",
    active: isKo ? "진행 중" : "Active",
    blocked: isKo ? "보완 필요" : "Needs attention",
    pending: isKo ? "시작 전" : "Pending",
  };
  const current = items.find((item) => item.status === "active");
  const blocked = items.filter((item) => item.status === "blocked");

  return (
    <div className="flex flex-col items-center gap-2">
      <div className="flex justify-center gap-1.5" role="list" aria-label={isKo ? "설정 단계" : "Onboarding steps"}>
        {items.map(item => (
          <div key={item.step} ref={node => setItemRef(item.step, node)} role="listitem" aria-current={item.status === "active" ? "step" : undefined} title={item.label}
            className={cn("h-[3px] w-7 rounded-full", STEP_BAR_CLASS[item.status])}>
            <span className="sr-only">{item.step}. {item.label}: {statusLabel[item.status]}</span>
          </div>
        ))}
      </div>
      {current ? <Cap aria-hidden>{current.step} / {items.length} · {current.label}</Cap> : null}
      {blocked.length > 0 ? (
        <span className="flex items-center gap-1.5 text-xs leading-4 text-[var(--warn)]">
          <StatusDot tone="warn" className="size-1.5" />{statusLabel.blocked}: {blocked.map((item) => item.label).join(", ")}
        </span>
      ) : null}
    </div>
  );
}
