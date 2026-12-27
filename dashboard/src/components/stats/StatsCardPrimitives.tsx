import type { CSSProperties, ReactNode } from "react";
import { EmptyState } from "../../kit/free/empty-state-clean";

export const NUMERIC_STYLE: CSSProperties = {
  fontVariantNumeric: "tabular-nums",
};

export function StatsEmpty({
  icon,
  title,
  text,
  testId,
}: {
  icon: ReactNode;
  title: ReactNode;
  text?: ReactNode;
  testId?: string;
}) {
  return (
    <div className="px-4 py-8" data-testid={testId}>
      <EmptyState bare icon={icon} title={title} text={text} />
    </div>
  );
}
