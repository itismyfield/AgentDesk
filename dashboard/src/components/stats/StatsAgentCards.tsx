import { useMemo, useState } from "react";
import { BarChart3, RotateCcw } from "lucide-react";
import { Link, useInRouterContext } from "react-router";
import { Button } from "../../kit/free/button-clean";
import { Cap, SectionCard } from "../common/KitPrimitives";
import { ShareRows, type ShareRowItem } from "../ShareRows";
import type { TFunction } from "../dashboard/model";
import { msg, type AgentSkillRow, type SkillUsageRow } from "./statsModel";
import { NUMERIC_STYLE, StatsEmpty } from "./StatsCardPrimitives";

const AGENT_ROW_LIMIT = 100;

const HEADING_CLASS = "m-0 px-3 pt-3 pb-1 text-xs leading-4 font-semibold text-[var(--fg-muted)] sm:px-4";

export function buildAgentSkillCalls(byAgentRows: AgentSkillRow[]): ShareRowItem[] {
  const byAgent = new Map<string, ShareRowItem>();
  for (const row of byAgentRows) {
    if (typeof row.calls !== "number" || !Number.isFinite(row.calls) || row.calls <= 0) continue;
    const key = row.agentId || row.agentName;
    if (!key) continue;
    const current = byAgent.get(key);
    if (current) current.value += row.calls;
    else byAgent.set(key, { id: key, label: row.agentName || row.agentId, value: row.calls });
  }
  return Array.from(byAgent.values()).sort((a, b) => b.value - a.value || a.label.localeCompare(b.label));
}

export function SkillUsageCard({
  t,
  loading,
  rows,
  byAgentRows,
  windowCalls,
  requested = true,
  error = null,
  onRequest,
  onRetry,
}: {
  t: TFunction;
  loading: boolean;
  rows: SkillUsageRow[];
  byAgentRows: AgentSkillRow[];
  windowCalls: number;
  requested?: boolean;
  error?: string | null;
  onRequest?: () => void;
  onRetry?: () => void;
}) {
  const [openSkill, setOpenSkill] = useState<string | null>(null);
  const [openAgent, setOpenAgent] = useState<string | null>(null);
  const inRouter = useInRouterContext();
  const agentItems = useMemo(() => buildAgentSkillCalls(byAgentRows), [byAgentRows]);
  const hasRows = rows.length > 0 || byAgentRows.length > 0;
  const calls = (value: number) => t(msg(`${value.toLocaleString()}회`, `${value.toLocaleString()} calls`, `${value.toLocaleString()}回`, `${value.toLocaleString()}次`));
  const rowLabel = (label: string, value: string, share: string) => t(msg(`${label}, ${value}, ${share}`, `${label}, ${value}, ${share}`));
  const moreLabel = (rest: number) => t(msg(`${rest}개 더 보기`, `Show ${rest} more`, `あと${rest}件`, `再显示 ${rest} 项`));
  const catalogLinkClass = "inline-flex min-h-11 items-center rounded-[var(--r-sm)] text-xs font-medium text-[var(--accent-fg)] hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent)] sm:pointer-fine:min-h-7";
  const catalogLabel = t(msg("전체 스킬 보기", "Full skill catalog", "全スキルカタログ", "全部技能目录"));

  return (
    <SectionCard
      title={t(msg("스킬 사용", "Skill Usage", "スキル使用量", "技能使用"))}
      testId="stats-skill-usage"
      aside={
        <span className="ml-auto flex flex-wrap items-center gap-x-3 gap-y-1">
          {requested && (hasRows || !loading) && !error ? <span className="text-xs text-[var(--fg-muted)] tabular-nums">{calls(windowCalls)}</span> : null}
          {inRouter ? (
            <Link to="/agents?tab=skills" className={catalogLinkClass} data-testid="stats-skill-catalog-link">{catalogLabel}</Link>
          ) : (
            <a href="/agents?tab=skills" className={catalogLinkClass} data-testid="stats-skill-catalog-link">{catalogLabel}</a>
          )}
        </span>
      }
    >
      <div className="@container border-t border-[var(--line-soft)]">
        {!requested && !hasRows ? (
          <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-3 sm:px-4">
            <p className="m-0 text-[13px] leading-5 text-[var(--fg-muted)]">{t(msg("스킬 집계는 필요할 때 불러와요.", "Skill usage loads on demand.", "スキル集計は必要な時に読み込みます。", "技能统计按需加载。"))}</p>
            {onRequest ? (
              <Button variant="secondary" size="sm" className="min-h-11! min-[900px]:min-h-0!" data-testid="stats-skill-load-button" onClick={onRequest}>
                {t(msg("스킬 사용량 불러오기", "Load skill usage", "スキル使用量を読み込む", "加载技能用量"))}
              </Button>
            ) : null}
          </div>
        ) : error && !hasRows ? (
          <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-3 sm:px-4" role="alert" data-testid="stats-skill-error">
            <p className="m-0 text-[13px] leading-5 text-[var(--err)]">{error}</p>
            {onRetry ? (
              <Button variant="secondary" size="sm" className="min-h-11! min-[900px]:min-h-0!" icon={<RotateCcw size={14} />} data-testid="stats-skill-retry-button" onClick={onRetry}>
                {t(msg("다시 시도", "Retry", "再試行", "重试"))}
              </Button>
            ) : null}
          </div>
        ) : !hasRows ? (
          <StatsEmpty
            icon={<BarChart3 size={18} />}
            title={loading
              ? t(msg("스킬 사용량을 불러오는 중입니다.", "Loading skill usage."))
              : t(msg("표시할 스킬 사용 데이터가 없습니다.", "No skill usage data available."))}
          />
        ) : (
          <div className="grid grid-cols-1 divide-y divide-[var(--line-soft)] @min-[720px]:grid-cols-2 @min-[720px]:divide-x @min-[720px]:divide-y-0">
            <section className="min-w-0" data-testid="stats-skill-top" aria-label={t(msg("많이 쓴 스킬", "Top Skills", "上位スキル", "高频技能"))}>
              <h3 className={HEADING_CLASS}>{t(msg("많이 쓴 스킬", "Top Skills", "上位スキル", "高频技能"))}</h3>
              <ShareRows
                items={rows.map((row) => ({ id: row.id, label: row.name, value: row.windowCalls }))}
                total={windowCalls}
                ariaLabel={t(msg("많이 쓴 스킬", "Top Skills", "上位スキル", "高频技能"))}
                format={calls} rowLabel={rowLabel} moreLabel={moreLabel}
                selectedId={openSkill}
                onSelect={(id) => setOpenSkill((current) => (current === id ? null : id))}
                renderDetail={(id) => (
                  <p className="m-0 text-xs leading-5 text-[var(--fg-muted)]">{rows.find((row) => row.id === id)?.description || t(msg("설명 없음", "No description", "説明なし", "无说明"))}</p>
                )}
              />
            </section>
            {agentItems.length > 0 ? (
              <section className="min-w-0" data-testid="stats-skill-agents" aria-label={t(msg("에이전트별 호출", "Calls by agent", "エージェント別呼び出し", "各代理调用"))}>
                <h3 className={HEADING_CLASS}>{t(msg("에이전트별 호출", "Calls by agent", "エージェント別呼び出し", "各代理调用"))}</h3>
                <ShareRows
                  items={agentItems}
                  ariaLabel={t(msg("에이전트별 호출", "Calls by agent", "エージェント別呼び出し", "各代理调用"))}
                  format={calls} rowLabel={rowLabel} moreLabel={moreLabel}
                  selectedId={openAgent}
                  onSelect={(id) => setOpenAgent((current) => (current === id ? null : id))}
                  renderDetail={(id) => (
                    <ul className="m-0 list-none p-0">
                      {byAgentRows.filter((row) => (row.agentId || row.agentName) === id && row.calls > 0).map((row) => (
                        <li key={row.id} className="flex min-w-0 items-baseline justify-between gap-3 py-0.5 text-xs leading-5" title={row.description || undefined}>
                          <span className="min-w-0 truncate text-[var(--fg-dim)]">{row.skillName}</span>
                          <span className="shrink-0 text-[var(--fg-muted)]" style={NUMERIC_STYLE}>{calls(row.calls)}</span>
                        </li>
                      ))}
                    </ul>
                  )}
                />
                {byAgentRows.length >= AGENT_ROW_LIMIT ? (
                  <Cap className="block px-3 pb-3 sm:px-4">{t(msg(`많이 부른 조합 ${AGENT_ROW_LIMIT}개만 더한 값이에요.`, `Sums the ${AGENT_ROW_LIMIT} most-called pairs only.`))}</Cap>
                ) : null}
              </section>
            ) : null}
          </div>
        )}
      </div>
    </SectionCard>
  );
}
