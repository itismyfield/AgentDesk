"use client";
// Adapted from affectUI (https://github.com/flohoeller/affectui @ e610c3ba), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.

import type { ComponentPropsWithRef, ReactNode } from "react";

export type SeparatorProps = Omit<ComponentPropsWithRef<"div">, "children"> & {
  orientation?: "horizontal" | "vertical";
  decorative?: boolean;
  label?: ReactNode;
};

export function Separator({ orientation = "horizontal", decorative = true, label, className, ...rest }: SeparatorProps) {
  const vertical = orientation === "vertical";
  const hasLabel = !vertical && label != null && label !== false && label !== "";
  const name = hasLabel && (typeof label === "string" || typeof label === "number") ? String(label) : undefined;
  const a11y = decorative
    ? hasLabel
      ? {}
      : { role: "none" as const }
    : {
        role: "separator" as const,
        "aria-orientation": vertical ? ("vertical" as const) : undefined,
        "aria-label": name,
      };

  return (
    <>
      <style href="ui-separator-clean" precedence="default">
        {css}
      </style>
      <div
        className={["aui-separator-clean", className].filter(Boolean).join(" ")}
        data-orientation={vertical ? "vertical" : "horizontal"}
        data-label={hasLabel ? "" : undefined}
        {...a11y}
        {...rest}
      >
        {hasLabel && (
          <>
            <span className="aui-separator-clean__line" aria-hidden="true" />
            <span className="aui-separator-clean__label">{label}</span>
            <span className="aui-separator-clean__line" aria-hidden="true" />
          </>
        )}
      </div>
    </>
  );
}

const css = /* css */ `
.aui-separator-clean {
  --ui-sepc-line: var(--aui-border, rgba(0, 0, 0, 0.06));
  --ui-sepc-text: var(--aui-muted, rgba(0, 0, 0, 0.45));
  --ui-sepc-weight: 0.5px;
  flex: none;
  box-sizing: border-box;
}

.aui-separator-clean[data-orientation="horizontal"]:not([data-label]) {
  width: 100%;
  height: 0;
  border-top: var(--ui-sepc-weight) solid var(--ui-sepc-line);
}

.aui-separator-clean[data-orientation="vertical"] {
  display: inline-block;
  align-self: center;
  width: 0;
  vertical-align: middle;
  height: 16px;
  border-inline-start: var(--ui-sepc-weight) solid var(--ui-sepc-line);
}

.aui-separator-clean[data-label] {
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  min-width: 0;
  font-family: var(--aui-font, "Inter", "InterVariable", ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif);
  font-size: 12px;
  line-height: 16px;
  color: var(--ui-sepc-text);
  -webkit-font-smoothing: antialiased;
}
.aui-separator-clean__line {
  flex: 1 1 0;
  min-width: 12px;
  height: 0;
  border-top: var(--ui-sepc-weight) solid var(--ui-sepc-line);
}
.aui-separator-clean__label {
  flex: 0 1 auto;
  min-width: 0;
  max-width: 80%;
  text-align: center;
  overflow-wrap: anywhere;
}

@media (forced-colors: active) {
  .aui-separator-clean { --ui-sepc-line: CanvasText; }
}

:where(.dark, [data-theme="dark"]) .aui-separator-clean {
  --ui-sepc-line: var(--aui-border, rgba(255, 255, 255, 0.08));
  --ui-sepc-text: var(--aui-muted, rgba(255, 255, 255, 0.45));
}

.aui-separator-clean { max-width: 100%; min-width: 0; }
@media (pointer: coarse) {
  .aui-separator-clean:where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]),
  .aui-separator-clean :where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]) {
    min-width: 44px;
    min-height: 44px;
  }
}
`;
