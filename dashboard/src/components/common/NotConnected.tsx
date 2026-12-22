import type { LucideIcon } from "lucide-react";
import type { ReactNode } from "react";

/** A feature whose server side does not exist yet. It says so plainly instead of drawing sample data. */
export function NotConnected({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children: ReactNode }) {
  return (
    <div data-testid="not-connected" className="mx-auto flex max-w-sm flex-col items-center gap-2 px-4 py-16 text-center">
      <Icon size={22} strokeWidth={1.5} aria-hidden className="text-[var(--fg-faint)]" />
      <h2 className="m-0 text-[14.5px] leading-5 font-semibold text-[var(--fg)]">{title}</h2>
      <p className="m-0 text-[13px] leading-5 text-[var(--fg-muted)] [word-break:keep-all]">{children}</p>
    </div>
  );
}
