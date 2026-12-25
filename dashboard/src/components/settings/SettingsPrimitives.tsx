import { ChevronDown, Info } from "lucide-react";
import { useId, type CSSProperties, type ReactNode } from "react";
import { Button, type ButtonProps } from "../../kit/free/button-clean";
import { Switch, type SwitchProps } from "../../kit/free/switch-clean";
import { TextField, type TextFieldProps } from "../../kit/free/text-field-clean";
import { Cap, StatusDot, cn, toneText, type DotTone } from "../common/KitPrimitives";

const join = (...classes: Array<string | undefined | false>) => classes.filter(Boolean).join(" ");

const BUTTON_TOKEN_VARS = {
  "--aui-button-clean-solid": "var(--accent)",
  "--aui-button-clean-solid-hover": "color-mix(in oklab, var(--accent) 88%, white)",
  "--aui-button-clean-on-solid": "var(--accent-ink)",
  "--aui-button-clean-surface": "var(--bg-2)",
  "--aui-button-clean-title": "var(--fg)",
  "--aui-button-clean-ink": "var(--fg)",
  "--aui-button-clean-muted": "var(--fg-dim)",
  "--aui-button-clean-icon-color": "var(--fg-muted)",
  "--aui-button-clean-shadow": "inset 0 0 0 1px var(--line)",
  "--aui-button-clean-shadow-hover": "inset 0 0 0 1px color-mix(in oklab, var(--line) 72%, var(--fg))",
  "--aui-button-clean-focus": "var(--accent)",
} as CSSProperties;

const SWITCH_TOKEN_CLASS = [
  "[--ui-swc-ink:var(--fg)]!",
  "[--ui-swc-subtle:var(--fg-muted)]!",
  "[--ui-swc-off:var(--bg-3)]!",
  "[--ui-swc-off-hover:color-mix(in_oklab,var(--bg-3)_86%,var(--fg))]!",
  "[--ui-swc-on:var(--accent)]!",
  "[--ui-swc-on-hover:color-mix(in_oklab,var(--accent)_88%,white)]!",
  "[--ui-swc-focus:var(--accent)]!",
].join(" ");

export const SELECT_TOKEN_CLASS = [
  "[--ui-selc-surface:var(--bg-2)]!",
  "[--ui-selc-menu:var(--bg-2)]!",
  "[--ui-selc-ink:var(--fg)]!",
  "[--ui-selc-title:var(--fg)]!",
  "[--ui-selc-subtle:var(--fg-muted)]!",
  "[--ui-selc-faint:var(--fg-muted)]!",
  "[--ui-selc-icon:var(--fg-muted)]!",
  "[--ui-selc-glow:color-mix(in_oklch,var(--fg)_6%,transparent)]!",
  "[--ui-selc-shadow:inset_0_0_0_1px_var(--line)]!",
  "[--ui-selc-shadow-hover:inset_0_0_0_1px_color-mix(in_oklab,var(--line)_72%,var(--fg))]!",
  "[--ui-selc-shadow-open:inset_0_0_0_1px_var(--accent)]!",
  "[--ui-selc-focus:var(--accent)]!",
  "[--radius:var(--r-sm)]!",
].join(" ");

const TEXT_FIELD_TOKEN_CLASS = [
  "[--ui-tfc-surface:var(--bg-2)]!",
  "[--ui-tfc-ink:var(--fg)]!",
  "[--ui-tfc-title:var(--fg)]!",
  "[--ui-tfc-subtle:var(--fg-muted)]!",
  "[--ui-tfc-faint:var(--fg-muted)]!",
  "[--ui-tfc-icon:var(--fg-muted)]!",
  "[--ui-tfc-shadow:inset_0_0_0_1px_var(--line)]!",
  "[--ui-tfc-shadow-hover:inset_0_0_0_1px_color-mix(in_oklab,var(--line)_72%,var(--fg))]!",
  "[--ui-tfc-shadow-focus:inset_0_0_0_1px_var(--accent)]!",
  "[--ui-tfc-focus:var(--accent)]!",
  "[--radius:var(--r-sm)]!",
].join(" ");

export function SettingsButton({ size = "md", className, style, ...props }: ButtonProps) {
  const sizeClass =
    size === "sm"
      ? "[--aui-button-clean-h:30px]! [--aui-button-clean-px:10px]! [--aui-button-clean-radius:var(--r-sm)]! max-[899px]:[--aui-button-clean-h:44px]! pointer-coarse:[--aui-button-clean-h:44px]!"
      : "[--aui-button-clean-h:36px]! [--aui-button-clean-px:14px]! [--aui-button-clean-radius:var(--r-sm)]! max-[899px]:[--aui-button-clean-h:44px]! pointer-coarse:[--aui-button-clean-h:44px]!";
  return (
    <Button
      size={size}
      className={join(sizeClass, className)}
      style={{ ...BUTTON_TOKEN_VARS, ...style }}
      {...props}
    />
  );
}

export function SettingsAction({ variant = "secondary", size = "sm", ...props }: ButtonProps) {
  return <SettingsButton variant={variant} size={size} {...props} />;
}

export function SettingsSwitch({
  sheet = false,
  className,
  ...props
}: SwitchProps & { sheet?: boolean }) {
  return (
    <Switch
      {...props}
      className={join(
        SWITCH_TOKEN_CLASS,
        sheet ? "[--h:28px]! [--w:48px]!" : "[--h:20px]! [--w:36px]!",
        "[&_.aui-switch-clean__track]:box-border [&_.aui-switch-clean__track]:border! [&_.aui-switch-clean__track]:border-[var(--line)]!",
        "[&_input:not(:checked)+.aui-switch-clean__track_.aui-switch-clean__thumb]:bg-[var(--fg-muted)]! [&_input:not(:checked)+.aui-switch-clean__track_.aui-switch-clean__thumb]:shadow-none!",
        "[&_input:checked+.aui-switch-clean__track]:border-[var(--accent)]!",
        "[&_input:checked+.aui-switch-clean__track_.aui-switch-clean__thumb]:bg-[var(--accent-ink)]! [&_input:checked+.aui-switch-clean__track_.aui-switch-clean__thumb]:shadow-none!",
        className,
      )}
    />
  );
}

const FIELD_FOCUS_CLASS =
  "[&_div:has(>input:focus-visible)]:outline-2 [&_div:has(>input:focus-visible)]:outline-offset-2 [&_div:has(>input:focus-visible)]:outline-solid [&_div:has(>input:focus-visible)]:outline-[color:var(--th-focus-ring,var(--accent))]";

export function SettingsTextField({ className, inputClassName, ...props }: TextFieldProps) {
  return (
    <TextField
      {...props}
      className={join(FIELD_FOCUS_CLASS, TEXT_FIELD_TOKEN_CLASS, "max-[899px]:[--h:44px]! pointer-coarse:[--h:44px]!", className)}
      inputClassName={join("focus-visible:outline-none!", inputClassName)}
    />
  );
}

export function SettingsSectionHead({
  title,
  description,
  level = 3,
  actions,
}: {
  title: string;
  description?: ReactNode;
  level?: 2 | 3;
  actions?: ReactNode;
}) {
  const Heading = level === 2 ? "h2" : "h3";
  return (
    <header className="flex min-h-9 flex-wrap items-center justify-between gap-x-4 gap-y-1 border-b border-[var(--line)] pb-2">
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2.5">
        <Heading className={cn("m-0 leading-6 font-semibold break-keep text-[var(--fg)]", level === 2 ? "text-base" : "text-[13.5px]")}>{title}</Heading>
        {description ? <Cap>{description}</Cap> : null}
      </div>
      {actions ? <div className="flex shrink-0 flex-wrap items-center gap-2">{actions}</div> : null}
    </header>
  );
}

export function SettingsFilterPill({ on, count, onToggle, children }: { on: boolean; count: number; onToggle: () => void; children: string }) {
  return (
    <button
      type="button"
      aria-pressed={on}
      disabled={count === 0 && !on}
      onClick={onToggle}
      className="inline-flex h-7 items-center gap-1.5 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-transparent px-2.5 text-xs text-[var(--fg-dim)] hover:border-[var(--line)] disabled:text-[var(--fg-muted)] disabled:hover:border-[var(--line-soft)] aria-pressed:border-[var(--accent)] aria-pressed:text-[var(--fg)] max-[899px]:h-11 max-[899px]:px-3 max-[899px]:text-[13px] pointer-coarse:h-11"
    >
      {children}
      <span className="font-display tabular-nums">{count}</span>
    </button>
  );
}

const NOTICE_CLASS = {
  muted: "text-[var(--fg-muted)]",
  warn: "text-[var(--fg)]",
  err: "rounded-[var(--r-sm)] bg-[var(--err-soft)] px-3 py-2.5 text-[var(--err-fg)]",
};
const NOTICE_ICON_CLASS = { muted: "text-[var(--fg-muted)]", warn: "text-[var(--warn)]", err: "text-[var(--err)]" };

export function SettingsNotice({
  children,
  tone = "muted",
  role,
  icon,
  className,
}: {
  children: ReactNode;
  tone?: "muted" | "warn" | "err";
  role?: "alert" | "status";
  icon?: ReactNode;
  className?: string;
}) {
  return (
    <div role={role} className={cn("flex items-start gap-2 text-[13px] leading-5 break-keep", NOTICE_CLASS[tone], className)}>
      <span aria-hidden className={cn("inline-flex h-5 shrink-0 items-center", NOTICE_ICON_CLASS[tone])}>
        {icon ?? <Info size={15} />}
      </span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

export function SettingsDisclosure({
  tone,
  name,
  meta,
  value,
  open,
  onToggle,
  testId,
  as: Tag = "div",
  children,
}: {
  tone: DotTone;
  name: string;
  meta?: ReactNode;
  value?: ReactNode;
  open: boolean;
  onToggle: () => void;
  testId?: string;
  as?: "div" | "article";
  children: ReactNode;
}) {
  const bodyId = useId();
  return (
    <Tag data-testid={testId} aria-label={name} className="@container min-w-0 border-b border-[var(--line-soft)]">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={open ? bodyId : undefined}
        onClick={onToggle}
        className="flex min-h-[60px] w-full min-w-0 items-center gap-3 rounded-[var(--r-sm)] border-0 bg-transparent py-2.5 text-left"
      >
        <StatusDot tone={tone} />
        <span className="min-w-0 flex-1">
          <span className="block text-[13.5px] leading-5 font-medium text-[var(--fg)] [overflow-wrap:anywhere]">{name}</span>
          {meta ? <Cap className="mt-0.5 block break-keep">{meta}</Cap> : null}
        </span>
        {value ? (
          <span className="shrink-0 text-right text-[13px] leading-5 text-[var(--fg-dim)] tabular-nums" style={{ color: toneText(tone) }}>{value}</span>
        ) : null}
        <ChevronDown size={15} aria-hidden className={cn("shrink-0 text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", open && "rotate-180")} />
      </button>
      {open ? <div id={bodyId} className="flex min-w-0 flex-col gap-6 pt-1 pb-6 sm:pl-[19px]">{children}</div> : null}
    </Tag>
  );
}

export function DetailSection({ title, aside, children }: { title: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section aria-label={title} className="min-w-0">
      <div className="mb-1 flex min-h-6 flex-wrap items-center justify-between gap-x-3 gap-y-1">
        <h4 className="m-0 text-xs leading-5 font-semibold text-[var(--fg-dim)]">{title}</h4>
        {aside}
      </div>
      {children}
    </section>
  );
}

export function DetailList({ children }: { children: ReactNode }) {
  return <dl className="m-0 grid min-w-0 grid-cols-[minmax(6.5rem,auto)_minmax(0,1fr)] gap-x-5 gap-y-1.5 text-[13px] leading-5">{children}</dl>;
}

export function DetailItem({ label, tone, children }: { label: string; tone?: DotTone; children: ReactNode }) {
  return (
    <>
      <dt className="text-[var(--fg-muted)]">{label}</dt>
      <dd className="m-0 min-w-0 text-[var(--fg)] tabular-nums [overflow-wrap:anywhere]" style={{ color: tone && toneText(tone) }}>{children}</dd>
    </>
  );
}
