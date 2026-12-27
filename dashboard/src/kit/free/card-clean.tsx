// Kit provenance: itismyfield/agentdesk-ui-kit@b6d2ab1
"use client";
// Adapted from affectUI (https://github.com/flohoeller/affectui @ e610c3ba), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.
// Changes: aui- class prefix; coarse-pointer targets at least 44px; max-width containment for phone, tablet and desktop.

import type { ComponentPropsWithRef, ElementType, ReactNode } from "react";

type CardElement = "div" | "section" | "article" | "li";

export type CardProps = ComponentPropsWithRef<"div"> & {
  as?: CardElement;
  interactive?: boolean;
  selected?: boolean;
};

export function Card({ as = "div", interactive, selected, className, children, ...rest }: CardProps) {
  const Tag = (["div", "section", "article", "li"].includes(as) ? as : "div") as ElementType;
  return (
    <>
      <style href="ui-card-clean" precedence="default">
        {css}
      </style>
      <Tag
        className={["aui-card-clean", className].filter(Boolean).join(" ")}
        data-interactive={interactive ? "" : undefined}
        data-selected={selected ? "" : undefined}
        {...rest}
      >
        {children}
      </Tag>
    </>
  );
}

export type CardHeaderProps = Omit<ComponentPropsWithRef<"div">, "title"> & {
  title?: ReactNode;
  description?: ReactNode;
  icon?: ReactNode;
  action?: ReactNode;
  titleAs?: "h2" | "h3" | "h4" | "p";
};

export function CardHeader({ title, description, icon, action, titleAs = "h3", className, children, ...rest }: CardHeaderProps) {
  const Title = (["h2", "h3", "h4", "p"].includes(titleAs) ? titleAs : "h3") as ElementType;
  const has = (n: ReactNode) => n != null && n !== false && n !== "";
  return (
    <div className={["aui-card-clean__head", className].filter(Boolean).join(" ")} {...rest}>
      {has(icon) && <span className="aui-card-clean__icon">{icon}</span>}
      <div className="aui-card-clean__titles">
        {has(title) && <Title className="aui-card-clean__title">{title}</Title>}
        {has(description) && <p className="aui-card-clean__desc">{description}</p>}
        {children}
      </div>
      {has(action) && <div className="aui-card-clean__action">{action}</div>}
    </div>
  );
}

export type CardContentProps = ComponentPropsWithRef<"div">;

export function CardContent({ className, ...rest }: CardContentProps) {
  return <div className={["aui-card-clean__body", className].filter(Boolean).join(" ")} {...rest} />;
}

export type CardFooterProps = ComponentPropsWithRef<"div">;

export function CardFooter({ className, ...rest }: CardFooterProps) {
  return <div className={["aui-card-clean__foot", className].filter(Boolean).join(" ")} {...rest} />;
}

const css = /* css */ `
@layer kit {
.aui-card-clean {
  --ui-crdc-surface: var(--aui-surface, #ffffff);
  --ui-crdc-strong: var(--aui-ink, #000000);
  --ui-crdc-ink: var(--aui-ink, rgba(0, 0, 0, 0.88));
  --ui-crdc-muted: var(--aui-muted, rgba(0, 0, 0, 0.61));
  --ui-crdc-shadow: var(--aui-shadow-card, 0 0 0 0.5px var(--aui-border, rgba(0, 0, 0, 0.06)), 0 1px 1px -1px rgba(0, 0, 0, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.05));
  --ui-crdc-shadow-hover: 0 0 0 0.5px var(--aui-border-strong, rgba(0, 0, 0, 0.1)), 0 2px 6px -1px rgba(0, 0, 0, 0.08), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --ui-crdc-selected: color-mix(in srgb, var(--ui-crdc-ink) 3.5%, var(--ui-crdc-surface));
  --ui-crdc-shadow-selected: 0 0 0 0.5px var(--aui-border-strong, rgba(0, 0, 0, 0.14)), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --ui-crdc-focus: var(--aui-focus, rgba(0, 96, 226, 0.7));
  --ui-crdc-radius: var(--aui-radius-lg, 10px);
  --ui-crdc-pad: 16px;

  position: relative;
  display: flex;
  flex-direction: column;
  gap: 12px;
  box-sizing: border-box;
  min-width: 0;
  margin: 0;
  padding: var(--ui-crdc-pad);
  border-radius: var(--ui-crdc-radius);
  background: var(--ui-crdc-surface);
  box-shadow: var(--ui-crdc-shadow);
  color: var(--ui-crdc-ink);
  font-family: var(--aui-font, "Inter", "InterVariable", ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif);
  font-size: 13px;
  line-height: 20px;
  text-align: start;
  list-style: none;
  -webkit-font-smoothing: antialiased;
  transition: box-shadow 160ms ease, background-color 160ms ease;
}
.aui-card-clean *, .aui-card-clean *::before, .aui-card-clean *::after { box-sizing: border-box; }

.aui-card-clean__head { display: flex; align-items: flex-start; gap: 12px; min-width: 0; }
.aui-card-clean__icon { display: flex; flex: none; align-items: center; justify-content: center; min-width: 20px; min-height: 20px; color: var(--ui-crdc-muted); }
.aui-card-clean__icon > svg { display: block; width: 16px; height: 16px; }
.aui-card-clean__titles { display: grid; flex: 1; gap: 2px; min-width: 0; }
.aui-card-clean__title { margin: 0; font-size: 13px; line-height: 20px; font-weight: 500; letter-spacing: 0; color: var(--ui-crdc-strong); overflow-wrap: anywhere; }
.aui-card-clean__desc { margin: 0; font-size: 13px; line-height: 20px; color: var(--ui-crdc-muted); overflow-wrap: anywhere; }
.aui-card-clean__action { display: flex; flex: none; align-items: center; gap: 4px; height: 20px; }

.aui-card-clean__body { min-width: 0; overflow-wrap: anywhere; }
.aui-card-clean__foot { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; min-width: 0; min-height: 28px; font-size: 12px; line-height: 16px; color: var(--ui-crdc-muted); }

.aui-card-clean[data-interactive] { cursor: pointer; }
.aui-card-clean[data-interactive]:hover { box-shadow: var(--ui-crdc-shadow-hover); }
.aui-card-clean[data-interactive] .aui-card-clean__title :is(a, button) {
  margin: 0;
  padding: 0;
  border: 0;
  background: none;
  font: inherit;
  color: inherit;
  text-align: inherit;
  text-decoration: none;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
}
.aui-card-clean[data-interactive] .aui-card-clean__title :is(a, button)::after {
  content: "";
  position: absolute;
  inset: 0;
  z-index: 0;
  border-radius: var(--ui-crdc-radius);
}
.aui-card-clean[data-interactive] :is(a, button, input, select, textarea, label, summary, [tabindex]):not(.aui-card-clean__title *) {
  position: relative;
  z-index: 1;
}
.aui-card-clean[data-interactive] .aui-card-clean__title :is(a, button):focus-visible { outline: none; }
.aui-card-clean[data-interactive] .aui-card-clean__title :is(a, button):focus-visible::after {
  outline: 2px solid var(--ui-crdc-focus);
  outline-offset: 2px;
}

.aui-card-clean[data-selected] { background: var(--ui-crdc-selected); box-shadow: var(--ui-crdc-shadow-selected); }
.aui-card-clean[data-selected][data-interactive]:hover { box-shadow: var(--ui-crdc-shadow-selected); }

@media (hover: none) {
  .aui-card-clean[data-interactive]:hover:not([data-selected]) { box-shadow: var(--ui-crdc-shadow); }
}
@media (prefers-reduced-motion: reduce) {
  .aui-card-clean { transition: none; }
}
@media (forced-colors: active) {
  .aui-card-clean { border: 1px solid CanvasText; }
  .aui-card-clean[data-selected] { border: 2px solid Highlight; }
}

:where(.dark, [data-theme="dark"]) .aui-card-clean {
  --ui-crdc-surface: var(--aui-surface, #1b1b1e);
  --ui-crdc-strong: var(--aui-ink, #ffffff);
  --ui-crdc-ink: var(--aui-ink, rgba(255, 255, 255, 0.9));
  --ui-crdc-muted: var(--aui-muted, rgba(255, 255, 255, 0.62));
  --ui-crdc-shadow: var(--aui-shadow-card, 0 0 0 0.5px var(--aui-border, rgba(255, 255, 255, 0.1)), 0 1px 2px rgba(0, 0, 0, 0.4));
  --ui-crdc-shadow-hover: 0 0 0 0.5px var(--aui-border-strong, rgba(255, 255, 255, 0.16)), 0 2px 6px rgba(0, 0, 0, 0.4);
  --ui-crdc-selected: color-mix(in srgb, var(--ui-crdc-ink) 6%, var(--ui-crdc-surface));
  --ui-crdc-shadow-selected: 0 0 0 0.5px var(--aui-border-strong, rgba(255, 255, 255, 0.2)), 0 1px 2px rgba(0, 0, 0, 0.4);
  --ui-crdc-focus: var(--aui-focus, rgba(77, 141, 255, 0.8));
}

.aui-card-clean { max-width: 100%; min-width: 0; }
@media (pointer: coarse) {
  .aui-card-clean:where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]),
  .aui-card-clean :where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]) {
    min-width: 44px;
    min-height: 44px;
  }
}
}
`;
