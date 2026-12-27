import { useId, useState } from "react";
import { Bot, Cpu, SearchX } from "lucide-react";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { CardSkeleton, SectionCard } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { ShareRows, shareText } from "../ShareRows";
import type { TFunction } from "../dashboard/model";
import {
  formatCurrency,
  formatPercent,
  formatTokens,
  msg,
  skillsForAgent,
  type AgentSkillRow,
  type BreakdownCategory,
  type BreakdownItem,
  type DailySeriesDescriptor,
  type TokenComposition,
} from "./statsModel";
import { NUMERIC_STYLE, StatsEmpty } from "./StatsCardPrimitives";

const SECTION_CLASS = "flex min-w-0 flex-col gap-1.5 border-t border-[var(--line-soft)] pt-4";
const HEADING_CLASS = "m-0 text-xs leading-4 font-semibold text-[var(--fg-muted)]";

const COMPOSITION_KEYS: Array<{ key: keyof TokenComposition; series: DailySeriesDescriptor["key"] }> = [
  { key: "cacheRead", series: "cache_read_tokens" },
  { key: "cacheWrite", series: "cache_creation_tokens" },
  { key: "input", series: "input_tokens" },
  { key: "output", series: "output_tokens" },
];

function costText(t: TFunction, cost: number | null): string {
  return cost === null ? t(msg("단가 없음", "No listed price")) : formatCurrency(cost);
}

function CompositionBlock({ t, composition, series }: { t: TFunction; composition: TokenComposition; series: DailySeriesDescriptor[] }) {
  const total = COMPOSITION_KEYS.reduce((sum, part) => sum + Math.max(0, composition[part.key]), 0);
  const parts = COMPOSITION_KEYS.map((part) => {
    const descriptor = series.find((entry) => entry.key === part.series);
    const value = Math.max(0, composition[part.key]);
    return { ...part, label: descriptor?.label ?? part.key, color: descriptor?.color ?? "var(--fg-muted)", value, ratio: total > 0 ? value / total : 0 };
  });
  return (
    <section className={SECTION_CLASS} aria-label={t(msg("토큰 구성", "Token mix"))}>
      <h4 className={HEADING_CLASS}>{t(msg("토큰 구성", "Token mix"))}</h4>
      <div aria-hidden="true" className="mb-1 flex h-1.5 overflow-hidden rounded-full bg-[var(--bg-3)]">
        {parts.map((part) => (part.ratio > 0 ? <span key={part.key} style={{ width: `${part.ratio * 100}%`, background: part.color }} /> : null))}
      </div>
      <ul className="m-0 list-none p-0">
        {parts.map((part) => (
          <li key={part.key} className="flex items-center gap-2 py-1.5 text-[13px] leading-5" style={NUMERIC_STYLE}>
            <span aria-hidden="true" className="inline-block size-2 shrink-0 rounded-[2px]" style={{ background: part.color }} />
            <span className="min-w-0 flex-1 text-[var(--fg-dim)]">{part.label}</span>
            <span className="text-[var(--fg)]">{formatTokens(part.value)}</span>
            <span className="w-11 text-right text-xs text-[var(--fg-muted)]">{total > 0 ? shareText(part.ratio * 100) : "—"}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function BreakdownDetail({
  t,
  item,
  series,
  agentSkills,
  skillsLoading = false,
}: {
  t: TFunction;
  item: BreakdownItem | null;
  series: DailySeriesDescriptor[];
  agentSkills: AgentSkillRow[];
  skillsLoading?: boolean;
}) {
  if (!item) {
    return (
      <StatsEmpty
        icon={<SearchX size={18} />}
        testId="stats-detail-missing"
        title={t(msg("이 기간에는 선택한 항목이 없어요", "The selected item is not in this range"))}
        text={t(msg("기간을 바꾸면서 목록에서 빠졌어요. 다른 항목을 골라 보세요.", "It dropped out when the range changed. Pick another row."))}
      />
    );
  }

  const kind = item.category === "models" ? t(msg("모델", "Model")) : t(msg("에이전트", "Agent"));
  const facts: Array<{ label: string; value: string }> = [{ label: t(msg("비용", "Cost")), value: costText(t, item.cost) }];
  if (item.costWithoutCache !== null) facts.push({ label: t(msg("캐시 없이", "Without cache")), value: formatCurrency(item.costWithoutCache) });
  if (item.savedCost !== null) facts.push({ label: t(msg("캐시 절감", "Cache savings")), value: formatCurrency(item.savedCost) });
  if (item.cacheHitRate !== null) facts.push({ label: t(msg("캐시 적중률", "Cache hit rate")), value: formatPercent(item.cacheHitRate) });
  if (item.promptTokens !== null) facts.push({ label: t(msg("프롬프트 토큰", "Prompt tokens")), value: formatTokens(item.promptTokens) });
  const skills = agentSkills.slice(0, 5);

  return (
    <div className="flex min-w-0 flex-col gap-4" data-testid="stats-detail-body" data-item={item.id}>
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-xs leading-4 text-[var(--fg-muted)]">{[kind, item.sublabel].filter(Boolean).join(" · ")}</span>
        <span className="flex flex-wrap items-baseline gap-x-2">
          <span className="font-display text-xl leading-7 font-semibold text-[var(--fg)]" style={NUMERIC_STYLE}>{formatTokens(item.tokens)}</span>
          <span className="text-xs text-[var(--fg-muted)]" style={NUMERIC_STYLE}>{t(msg(`전체의 ${shareText(item.share)}`, `${shareText(item.share)} of the total`))}</span>
        </span>
      </div>
      <dl className="m-0 border-t border-[var(--line-soft)] pt-3">
        {facts.map((fact) => (
          <div key={fact.label} className="flex min-w-0 items-baseline justify-between gap-3 py-1 text-[13px] leading-5">
            <dt className="text-[var(--fg-muted)]">{fact.label}</dt>
            <dd className="m-0 text-right text-[var(--fg)] [overflow-wrap:anywhere]" style={NUMERIC_STYLE}>{fact.value}</dd>
          </div>
        ))}
      </dl>
      {item.composition ? (
        <CompositionBlock t={t} composition={item.composition} series={series} />
      ) : (
        <p className="m-0 text-xs leading-5 text-[var(--fg-muted)]">{t(msg("이 항목은 토큰 구성을 보내지 않았어요.", "No token split was reported for this item."))}</p>
      )}
      {item.category === "agents" ? (
        <section className={SECTION_CLASS} aria-label={t(msg("많이 쓴 스킬", "Top skills"))}>
          <h4 className={HEADING_CLASS}>{t(msg("많이 쓴 스킬", "Top skills"))}</h4>
          {skills.length ? (
            <ul className="m-0 list-none p-0">
              {skills.map((skill) => (
                <li key={skill.id} className="flex min-w-0 items-center justify-between gap-3 py-1.5 text-[13px] leading-5">
                  <span className="min-w-0 text-[var(--fg)] [overflow-wrap:anywhere]">{skill.skillName}</span>
                  <span className="shrink-0 text-[var(--fg-muted)]" style={NUMERIC_STYLE}>{skill.calls.toLocaleString()}{t(msg("회", " calls", "回", "次"))}</span>
                </li>
              ))}
            </ul>
          ) : (
            <p className="m-0 text-xs leading-5 text-[var(--fg-muted)]">
              {skillsLoading
                ? t(msg("스킬 호출을 불러오는 중이에요.", "Loading skill calls."))
                : t(msg("이 기간에 기록된 스킬 호출이 없어요.", "No skill calls were recorded in this range."))}
            </p>
          )}
        </section>
      ) : null}
    </div>
  );
}

export function StatsBreakdown({
  t,
  loading,
  failed,
  models,
  agents,
  overallCacheHitRate,
  agentSkillRows,
  series,
  skillsLoading = false,
  onAgentInspect,
  className,
}: {
  t: TFunction;
  loading: boolean;
  failed: boolean;
  models: BreakdownItem[];
  agents: BreakdownItem[];
  overallCacheHitRate: number;
  agentSkillRows: AgentSkillRow[];
  series: DailySeriesDescriptor[];
  skillsLoading?: boolean;
  onAgentInspect?: () => void;
  className?: string;
}) {
  const panelId = `${useId()}-panel`;
  const [category, setCategory] = useState<BreakdownCategory>("models");
  const [selection, setSelection] = useState<{ category: BreakdownCategory; id: string; label: string } | null>(null);

  const list = category === "models" ? models : agents;
  const selectedItem = selection
    ? (selection.category === "models" ? models : agents).find((item) => item.id === selection.id) ?? null
    : null;
  const selectedSkills = selectedItem?.category === "agents" ? skillsForAgent(agentSkillRows, selectedItem.id) : [];
  const listLabel = category === "models" ? t(msg("모델별 토큰", "Tokens by model")) : t(msg("에이전트별 토큰", "Tokens by agent"));

  const openRow = (rowId: string) => {
    const item = list.find((entry) => entry.id === rowId);
    if (!item) return;
    if (item.category === "agents") onAgentInspect?.();
    setSelection({ category: item.category, id: item.id, label: item.label });
  };

  return (
    <SectionCard
      title={t(msg("어디에 썼나", "Where tokens went"))}
      testId="stats-breakdown"
      className={className}
      aside={
        <div className="ml-auto w-48 max-w-full">
          <SegmentedControl<BreakdownCategory>
            kind="tabs"
            variant="tray"
            size="sm"
            fullWidth
            value={category}
            onChange={setCategory}
            aria-label={t(msg("토큰 분류", "Token breakdown"))}
            options={[
              { value: "models", label: t(msg("모델", "Models")), count: models.length, controls: panelId },
              { value: "agents", label: t(msg("에이전트", "Agents")), count: agents.length, controls: panelId },
            ]}
          />
        </div>
      }
    >
      <div id={panelId} role="tabpanel" aria-label={listLabel} data-testid={category === "models" ? "stats-model-share" : "stats-agent-cache"} className="min-w-0 border-t border-[var(--line-soft)]">
        {list.length > 0 ? (
          <>
            <ShareRows
              key={category}
              items={list.map((item) => ({ id: item.id, label: item.label, value: item.tokens, extra: costText(t, item.cost) }))}
              ariaLabel={listLabel}
              format={formatTokens}
              rowLabel={(label, value, share) => t(msg(`${label}, ${value}, 전체의 ${share}`, `${label}, ${value}, ${share} of the total`))}
              selectedId={selection?.category === category ? selection.id : null}
              onSelect={openRow}
              moreLabel={(rest) => t(msg(`${rest}개 더 보기`, `Show ${rest} more`))}
            />
            {category === "agents" ? (
              <p className="m-0 border-t border-[var(--line-soft)] px-3 py-2.5 text-xs leading-4 text-[var(--fg-muted)] tabular-nums sm:px-4">
                {t(msg(`전체 캐시 적중률 ${formatPercent(overallCacheHitRate)}`, `${formatPercent(overallCacheHitRate)} overall cache hit rate`))}
              </p>
            ) : null}
          </>
        ) : loading ? (
          <CardSkeleton
            label={category === "models"
              ? t(msg("모델 기록을 불러오는 중이에요", "Loading model distribution."))
              : t(msg("에이전트 기록을 불러오는 중이에요", "Loading agent cache data."))}
          />
        ) : (
          <StatsEmpty
            icon={category === "models" ? <Cpu size={18} /> : <Bot size={18} />}
            title={failed
              ? t(msg("분류를 불러오지 못했어요", "The breakdown could not be loaded"))
              : category === "models"
                ? t(msg("보여 줄 모델 기록이 없어요", "No model data available."))
                : t(msg("보여 줄 에이전트 기록이 없어요", "No agent cache data available."))}
            text={failed
              ? t(msg("위의 다시 시도를 누르면 다시 불러와요.", "Use Retry above to load it again."))
              : t(msg("이 분류에는 이 기간 토큰이 없어요. 다른 분류를 골라 보세요.", "Nothing in this breakdown for the range. Try the other tab."))}
          />
        )}
      </div>
      <Drawer
        open={selection !== null}
        onClose={() => setSelection(null)}
        title={selectedItem?.label ?? selection?.label}
        ariaLabel={t(msg("항목 상세", "Item detail"))}
        width="min(480px, 100vw)"
        closeLabel={t(msg("닫기", "Close"))}
      >
        {selection ? <BreakdownDetail t={t} item={selectedItem} series={series} agentSkills={selectedSkills} skillsLoading={skillsLoading} /> : null}
      </Drawer>
    </SectionCard>
  );
}
