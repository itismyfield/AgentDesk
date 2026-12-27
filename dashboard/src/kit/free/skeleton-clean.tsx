"use client";
// Adapted from affectUI (https://github.com/flohoeller/affectui @ e610c3ba), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.

import type { ComponentPropsWithRef, CSSProperties } from "react";

type Length = number | string;

export type SkeletonProps = Omit<ComponentPropsWithRef<"span">, "children"> & {
  width?: Length;
  height?: Length;
  radius?: Length;
  line?: boolean | Length;
};

export function Skeleton({ width = "100%", height = 12, radius, line, className, style, ...rest }: SkeletonProps) {
  const bar = (
    <span
      {...(line ? {} : rest)}
      className={["aui-skeleton-clean", line ? null : className].filter(Boolean).join(" ")}
      style={{ width, height, borderRadius: radius, ...(line ? null : style) }}
      aria-hidden="true"
    />
  );
  return (
    <>
      <style href="ui-skeleton-clean" precedence="default">
        {css}
      </style>
      {line ? (
        <span
          {...rest}
          className={["aui-skeleton-clean__line", className].filter(Boolean).join(" ")}
          style={{ height: line === true ? "1lh" : line, ...style } as CSSProperties}
          aria-hidden="true"
        >
          {bar}
        </span>
      ) : (
        bar
      )}
    </>
  );
}

export type LoadingProps = Omit<ComponentPropsWithRef<"div">, "role"> & {
  label?: string;
};

export function Loading({ label = "Loading", className, children, ...rest }: LoadingProps) {
  return (
    <div {...rest} className={["aui-skeleton-clean-loading", className].filter(Boolean).join(" ")} role="status" aria-busy="true" aria-label={label}>
      <style href="ui-skeleton-clean" precedence="default">
        {css}
      </style>
      {children}
    </div>
  );
}

const css = /* css */ `
.aui-skeleton-clean {
  --ui-sklc-fill: rgba(0, 0, 0, 0.06);
  --ui-sklc-sheen: rgba(255, 255, 255, 0.7);
  --ui-sklc-speed: 1.6s;
  --ui-sklc-ease: var(--aui-ease, cubic-bezier(0.22, 1, 0.36, 1));

  position: relative;
  display: block;
  flex: none;
  box-sizing: border-box;
  max-width: 100%;
  overflow: hidden;
  border-radius: var(--aui-radius-sm, 6px);
  background: var(--ui-sklc-fill);
}
.aui-skeleton-clean::after {
  content: "";
  position: absolute;
  inset: 0;
  background: linear-gradient(90deg, transparent, var(--ui-sklc-sheen), transparent);
  translate: -100% 0;
  animation: aui-skeleton-clean-sweep var(--ui-sklc-speed) var(--ui-sklc-ease) infinite;
}
@keyframes aui-skeleton-clean-sweep { 60%, 100% { translate: 100% 0; } }

.aui-skeleton-clean__line { display: flex; align-items: center; min-width: 0; max-width: 100%; }

.aui-skeleton-clean-loading { --ui-sklc-delay: 150ms; animation: aui-skeleton-clean-in 300ms ease var(--ui-sklc-delay) both; }
@keyframes aui-skeleton-clean-in { from { opacity: 0; } }

@media (prefers-reduced-motion: reduce) {
  .aui-skeleton-clean::after { display: none; }
}

:where(.dark, [data-theme="dark"]) .aui-skeleton-clean {
  --ui-sklc-fill: rgba(255, 255, 255, 0.09);
  --ui-sklc-sheen: rgba(255, 255, 255, 0.06);
}

.aui-skeleton-clean { max-width: 100%; min-width: 0; }
@media (pointer: coarse) {
  .aui-skeleton-clean:where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]),
  .aui-skeleton-clean :where(button, a[href], input, select, textarea, [role="button"], [role="tab"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="checkbox"], [role="radio"], [role="switch"], [role="slider"], [role="link"], [role="treeitem"]) {
    min-width: 44px;
    min-height: 44px;
  }
}
`;
