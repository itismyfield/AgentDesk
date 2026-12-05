import { z } from "zod";

// The generator's data_model is outside data: each block checks its own slice once and draws nothing when it is missing or malformed.
function parse<T>(schema: z.ZodType<T>, value: unknown, name: string): T | null {
  if (value == null) return null;
  const result = schema.safeParse(value);
  if (!result.success) {
    console.error(`Release note ${name} data is malformed:`, result.error.issues);
    return null;
  }
  return result.data;
}

const count = (n: number) => n.toLocaleString("ko-KR");

const statsSchema = z.array(
  z.object({ key: z.string(), label: z.string(), value: z.number(), unit: z.string().default(""), note: z.string().nullish() }),
);

export function StatTilesBlock({ stats }: { stats: unknown }) {
  const items = parse(statsSchema, stats, "stats");
  if (!items?.length) return null;
  return (
    <div className="@container min-w-0">
      <dl data-testid="release-note-stats" className="m-0 grid grid-cols-2 gap-2 @min-[700px]:grid-cols-4">
        {items.map((item) => (
          <div key={item.key} className="min-w-0 rounded-xl border border-[var(--line-soft)] bg-[var(--bg-1)] p-3">
            <dt className="text-[13px] leading-[18px] text-[var(--fg-muted)]">{item.label}</dt>
            <dd className="m-0 mt-1 flex items-baseline gap-1">
              <span className="text-[26px] leading-8 font-semibold tabular-nums text-[var(--fg)]">{count(item.value)}</span>
              <span className="text-[15px] text-[var(--fg-muted)]">{item.unit}</span>
            </dd>
            {item.note ? (
              <dd className="m-0 mt-1 text-[13px] leading-[18px] text-[var(--fg-muted)] [overflow-wrap:anywhere]">{item.note}</dd>
            ) : null}
          </div>
        ))}
      </dl>
    </div>
  );
}

const areasSchema = z.array(z.object({ key: z.string(), label: z.string(), count: z.number(), prCount: z.number() }));

export function AreaBarsBlock({ areas }: { areas: unknown }) {
  const items = parse(areasSchema, areas, "areas");
  if (!items?.length) return null;
  const max = Math.max(...items.map((item) => item.count), 1);
  return (
    <ol data-testid="release-note-areas" className="m-0 flex list-none flex-col gap-3 p-0">
      {items.map((item) => (
        <li key={item.key} className="min-w-0">
          <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 text-[15px] leading-6">
            <span className="min-w-0 text-[var(--fg)]">{item.label}</span>
            <span className="text-[13px] text-[var(--fg-muted)] tabular-nums">
              {count(item.count)}건 · PR {count(item.prCount)}개
            </span>
          </div>
          <div aria-hidden="true" className="mt-1 h-2 rounded-full bg-[var(--bg-2)]">
            <div className="h-full rounded-full bg-[var(--accent)]" style={{ width: `${(item.count / max) * 100}%` }} />
          </div>
        </li>
      ))}
    </ol>
  );
}

const timelineSchema = z.object({
  end: z.string(),
  days: z.array(z.object({ date: z.string(), label: z.string(), deploys: z.number(), merges: z.number() })),
  deploys: z.array(z.object({ at: z.string(), sha: z.string(), prs: z.array(z.number()) })),
  merges: z.array(z.string()),
});

const DAY_MINUTES = 24 * 60;
const HOUR_MARKS = [0, 6, 12, 18, 24];
const ROW = "grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-1 @min-[560px]:grid-cols-[96px_minmax(0,1fr)_112px]";

/** KST calendar day and minute of day for an ISO instant, whatever offset it was written with. */
function kst(iso: string) {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return null;
  const shifted = new Date(ms + 9 * 3_600_000).toISOString();
  return { date: shifted.slice(0, 10), minute: Number(shifted.slice(11, 13)) * 60 + Number(shifted.slice(14, 16)), hhmm: shifted.slice(11, 16) };
}

export function DeployTimelineBlock({ timeline }: { timeline: unknown }) {
  const data = parse(timelineSchema, timeline, "timeline");
  if (!data?.days.length) return null;
  const end = kst(data.end);
  const deploys = data.deploys.flatMap((deploy) => {
    const at = kst(deploy.at);
    return at ? [{ ...deploy, at }] : [];
  });
  const merges = data.merges.flatMap((iso) => kst(iso) ?? []);
  const maxPrs = Math.max(...deploys.map((deploy) => deploy.prs.length), 1);

  return (
    <figure data-testid="release-note-timeline" className="@container m-0 min-w-0">
      <figcaption className="mb-2 flex flex-wrap gap-x-4 gap-y-1 text-[13px] leading-[18px] text-[var(--fg-muted)]">
        <span className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-block h-3 w-1.5 rounded-t-sm bg-[var(--accent)]" />
          배포 · 높이는 처음 실린 PR 수
        </span>
        <span className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-block h-2 w-px bg-[var(--fg-muted)]" />
          머지
        </span>
      </figcaption>
      <div aria-hidden="true" className={ROW}>
        <div className="relative col-span-2 h-4 text-[11px] leading-4 text-[var(--fg-muted)] tabular-nums @min-[560px]:col-start-2 @min-[560px]:col-span-1">
          {HOUR_MARKS.map((hour) => (
            <span
              key={hour}
              className={`absolute whitespace-nowrap ${hour === 0 ? "" : hour === 24 ? "-translate-x-full" : "-translate-x-1/2"}`}
              style={{ left: `${(hour / 24) * 100}%` }}
            >
              {hour}시
            </span>
          ))}
        </div>
      </div>
      <ol className="m-0 flex list-none flex-col gap-2 p-0">
        {data.days.map((day) => {
          const dayDeploys = deploys.filter((deploy) => deploy.at.date === day.date);
          const dayMerges = merges.filter((merge) => merge.date === day.date);
          const cutoff = end?.date === day.date ? end.minute : null;
          return (
            <li
              key={day.date}
              aria-label={`${day.label}: 배포 ${day.deploys}회, 머지 ${day.merges}회`}
              className={ROW}
            >
              <span className="text-[13px] leading-[18px] text-[var(--fg)] tabular-nums">{day.label}</span>
              <span className="text-right text-[13px] leading-[18px] text-[var(--fg-muted)] tabular-nums @min-[560px]:order-last">
                배포 {day.deploys} · 머지 {day.merges}
              </span>
              <div aria-hidden="true" className="relative col-span-2 h-10 overflow-hidden rounded-md bg-[var(--bg-1)] @min-[560px]:col-span-1">
                {HOUR_MARKS.slice(1, -1).map((hour) => (
                  <span key={`h${hour}`} className="absolute inset-y-0 w-px bg-[var(--line-soft)]" style={{ left: `${(hour / 24) * 100}%` }} />
                ))}
                {cutoff !== null ? (
                  <div className="absolute inset-y-0 right-0 bg-[var(--bg-2)]" style={{ left: `${(cutoff / DAY_MINUTES) * 100}%` }} />
                ) : null}
                {dayMerges.map((merge, index) => (
                  <span
                    key={`m${index}`}
                    className="absolute bottom-0 h-2 w-px bg-[var(--fg-muted)]"
                    style={{ left: `${(merge.minute / DAY_MINUTES) * 100}%` }}
                  />
                ))}
                {dayDeploys.map((deploy) => (
                  <span
                    key={deploy.sha}
                    title={`${deploy.at.hhmm} · ${deploy.sha} · PR ${deploy.prs.length}개`}
                    className="absolute bottom-0 w-1.5 -translate-x-1/2 rounded-t-sm bg-[var(--accent)] ring-2 ring-[var(--bg-1)]"
                    style={{ left: `${(deploy.at.minute / DAY_MINUTES) * 100}%`, height: `${8 + (deploy.prs.length / maxPrs) * 24}px` }}
                  />
                ))}
              </div>
            </li>
          );
        })}
      </ol>
    </figure>
  );
}
