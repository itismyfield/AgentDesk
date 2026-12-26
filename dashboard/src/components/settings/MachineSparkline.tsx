import type { MachineResources } from "../../api/machineResources";
import type { SettingsTr } from "./SettingsPanelTypes";

export const HISTORY_WINDOW_MS = 15 * 60 * 1_000;
const HISTORY_POINT_LIMIT = 240;
const CHART_HEIGHT = 32;
const PRIMARY_COLOR = "var(--fg-muted)";
const SECONDARY_COLOR = "var(--fg-faint)";

export type TrendKind = "cpu" | "memory" | "gpu" | "disk" | "network";
export type TrendReading = { at: number; value: number | null; expiresAt?: number };

export function recentResources(history: MachineResources[], current: MachineResources | null | undefined, now: number) {
  const unique = new Map<number, MachineResources>();
  for (const sample of [...history, ...(current ? [current] : [])]) {
    if (sample.observed_at_ms >= now - HISTORY_WINDOW_MS && sample.observed_at_ms <= now + 5_000)
      unique.set(sample.observed_at_ms, sample);
  }
  return [...unique.values()].sort((a, b) => a.observed_at_ms - b.observed_at_ms).slice(-HISTORY_POINT_LIMIT);
}

export function readings(samples: MachineResources[], select: (sample: MachineResources) => number | null | undefined): TrendReading[] {
  return samples.map(sample => {
    const value = select(sample);
    return { at: sample.observed_at_ms, expiresAt: sample.expires_at_ms,
      value: value != null && Number.isFinite(value) && value >= 0 ? value : null };
  });
}

function lines(readings: TrendReading[], ceiling: number, start: number, end: number) {
  const paths: { line: string; area: string }[] = [];
  let points: { x: string; y: string }[] = [];
  let previous: TrendReading | undefined;
  const flush = () => {
    if (points.length > 1) {
      const line = points.map(({ x, y }, index) => `${index ? "L" : "M"}${x},${y}`).join(" ");
      paths.push({ line, area: `${line} L${points.at(-1)!.x},${CHART_HEIGHT} L${points[0].x},${CHART_HEIGHT} Z` });
    }
    points = [];
  };
  for (const reading of readings) {
    if (previous?.expiresAt != null && reading.at > previous.expiresAt) flush();
    previous = reading;
    if (reading.value == null) { flush(); continue; }
    const x = (Math.max(0, Math.min(1, (reading.at - start) / Math.max(1, end - start))) * 100).toFixed(2);
    const y = (CHART_HEIGHT - Math.min(ceiling, reading.value) / ceiling * (CHART_HEIGHT - 2)).toFixed(2);
    points.push({ x, y });
  }
  flush();
  return paths;
}

export function MachineSparkline({ values, secondary, kind, label, stale, tr, now = Date.now() }: {
  values: TrendReading[]; secondary?: TrendReading[]; kind: TrendKind;
  label: string; stale: boolean; tr: SettingsTr; now?: number;
}) {
  const observed = [...values, ...(secondary ?? [])].flatMap(reading => reading.value == null ? [] : [reading.value]);
  const ceiling = kind === "network" ? Math.max(1, ...observed) * 1.1 : 100;
  const start = now - HISTORY_WINDOW_MS;
  const primaryLines = lines(values, ceiling, start, now);
  const secondaryLines = secondary ? lines(secondary, ceiling, start, now) : [];
  return (
    <div className="h-8 min-w-0" data-testid={`machine-trend-${kind}`}>
      {primaryLines.length || secondaryLines.length ? (
        <svg viewBox={`0 0 100 ${CHART_HEIGHT}`} preserveAspectRatio="none" className="h-full w-full" role="img" aria-label={`${label} ${stale ? tr("지난 측정값", "stale readings") : tr("최근 15분 추이", "last 15 minutes trend")}`}>
          <path d={`M0,${CHART_HEIGHT} L100,${CHART_HEIGHT}`} stroke="var(--line)" strokeWidth="0.7" />
          {primaryLines.map((path, index) => <path key={`primary-area-${index}`} d={path.area} fill={PRIMARY_COLOR} fillOpacity="0.12" stroke="none" data-layer="area" data-series="primary" />)}
          {secondaryLines.map((path, index) => <path key={`secondary-area-${index}`} d={path.area} fill={SECONDARY_COLOR} fillOpacity="0.08" stroke="none" data-layer="area" data-series="secondary" />)}
          {primaryLines.map((path, index) => <path key={`primary-${index}`} d={path.line} fill="none" stroke={PRIMARY_COLOR} strokeWidth="1.4" strokeDasharray={stale ? "4 3" : undefined} vectorEffect="non-scaling-stroke" data-layer="line" data-series="primary" />)}
          {secondaryLines.map((path, index) => <path key={`secondary-${index}`} d={path.line} fill="none" stroke={SECONDARY_COLOR} strokeWidth="1.2" strokeDasharray={stale ? "1 3" : "3 2"} vectorEffect="non-scaling-stroke" data-layer="line" data-series="secondary" />)}
        </svg>
      ) : (
        <span className="flex h-full items-center text-[11px] leading-4 text-[var(--fg-muted)]">{tr("모으는 중", "Collecting samples")}</span>
      )}
    </div>
  );
}
