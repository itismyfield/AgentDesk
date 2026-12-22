import type { ReactNode } from "react";
import { useShellWindowFocused } from "./shellFocus";

interface PageFrameProps {
  title: string;
  description?: ReactNode;
  /** Beside the title on desktop and above the content on phones, e.g. tabs or filters. */
  actions?: ReactNode;
  children: ReactNode;
  testId?: string;
}

/** Page frame: title, tools, then content on one shared left edge. Phones skip the title because the top bar already shows it. */
export function PageFrame({ title, description, actions, children, testId }: PageFrameProps) {
  const windowFocused = useShellWindowFocused();
  return (
    <div data-testid={testId} className="h-full min-w-0 overflow-y-auto bg-[var(--bg)] text-[var(--fg)]">
      <header inert={windowFocused || undefined} className="flex min-w-0 flex-wrap items-end gap-x-4 gap-y-3 px-4 pt-3 sm:px-6 sm:pt-6">
        <div className="hidden min-w-0 flex-[1_1_20rem] sm:block">
          <h1 className="m-0 text-[19px] leading-7 font-semibold tracking-[-0.015em] text-[var(--fg)]">{title}</h1>
          {description ? (
            <p className="m-0 mt-0.5 text-[13px] leading-[18px] text-[var(--fg-muted)] [word-break:keep-all]">{description}</p>
          ) : null}
        </div>
        {actions ? <div className="w-full min-w-0 sm:w-auto">{actions}</div> : null}
      </header>
      <div className="min-w-0 px-4 pt-3 pb-8 sm:px-6 sm:pt-5">{children}</div>
    </div>
  );
}
