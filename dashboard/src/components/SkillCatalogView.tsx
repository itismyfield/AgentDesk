import { BookOpen, ChevronRight, Search } from "lucide-react";
import { useEffect, useId, useMemo, useState } from "react";
import * as api from "../api/client";
import { localeName } from "../i18n";
import { Button } from "../kit/free/button-clean";
import { EmptyState } from "../kit/free/empty-state-clean";
import { SegmentedControl } from "../kit/free/segmented-control-clean";
import { TextField } from "../kit/free/text-field-clean";
import AgentPersona from "./AgentPersona";
import type { Translator } from "./agent-manager/types";
import { ShareRows } from "./ShareRows";
import { Cap, CardNote, CardSkeleton, KitCard, Row, RowButton, SectionCard } from "./common/KitPrimitives";
import { homePersonaState, type HomeAgent } from "./home/homeModel";
import {
  SKILL_CATEGORIES,
  categorizeSkill,
  compareSkills,
  formatDateShort,
  normalizeSkillText,
  plainSkillText,
  skillUsers,
  topSkillItems,
  type SkillCategoryId,
} from "./SkillCatalogModel";

const RANKING_DAYS = 30;

const readCatalog = () => api.getSkillCatalog();
const RANKING_LIMIT = 50;
const readRanking = () => api.getSkillRanking("30d", RANKING_LIMIT);

type Load<T> = { status: "loading" } | { status: "error" } | { status: "ready"; data: T };

function useRead<T>(read: () => Promise<T>, attempt: number): Load<T> {
  const [result, setResult] = useState<{ attempt: number; load: Load<T> } | null>(null);
  useEffect(() => {
    let live = true;
    read().then(
      (data) => live && setResult({ attempt, load: { status: "ready", data } }),
      () => live && setResult({ attempt, load: { status: "error" } }),
    );
    return () => {
      live = false;
    };
  }, [read, attempt]);
  return result?.attempt === attempt ? result.load : { status: "loading" };
}

export default function SkillCatalogView({ tr, locale, roster, onOpenAgent }: {
  tr: Translator;
  locale: string;
  roster: HomeAgent[];
  onOpenAgent: (agentId: string) => void;
}) {
  const isKo = locale.startsWith("ko");
  const panelId = useId();
  const [attempt, setAttempt] = useState(0);
  const catalogLoad = useRead(readCatalog, attempt);
  const rankingLoad = useRead(readRanking, attempt);
  const [search, setSearch] = useState("");
  const [category, setCategory] = useState<SkillCategoryId>("all");
  const [picked, setPicked] = useState<string | null>(null);
  const label = (id: SkillCategoryId) => tr(SKILL_CATEGORIES[id].ko, SKILL_CATEGORIES[id].en);

  const ranking = rankingLoad.status === "ready" ? rankingLoad.data : null;
  const top = useMemo(() => topSkillItems(ranking?.overall ?? []), [ranking]);
  const users = useMemo(() => (ranking && picked ? skillUsers(ranking.byAgent, picked, roster.map((entry) => entry.agent)) : []), [picked, ranking, roster]);

  const catalog = useMemo(() => {
    const skills = catalogLoad.status === "ready" ? catalogLoad.data : [];
    return [...skills].sort(compareSkills).map((skill) => ({ skill, category: categorizeSkill(skill), text: normalizeSkillText(skill) }));
  }, [catalogLoad]);
  const counts = useMemo(() => {
    const out: Record<string, number> = { all: catalog.length };
    for (const entry of catalog) out[entry.category] = (out[entry.category] ?? 0) + 1;
    return out;
  }, [catalog]);
  const categoryKeys = (Object.keys(SKILL_CATEGORIES) as SkillCategoryId[]).filter((id) => id === "all" || counts[id] || id === category);
  const query = search.trim().toLowerCase();
  const shown = catalog.filter((entry) =>
    (category === "all" || entry.category === category)
    && (!query || entry.text.includes(query) || label(entry.category).toLowerCase().includes(query)));

  const drill = (
    <div data-testid="skills-picked" className="flex min-w-0 flex-col">
      {users.length === 0 ? <Cap>{tr("에이전트 기록이 없어요.", "No agent recorded it.")}</Cap> : null}
      {users.map(({ row, agent }) => {
        const body = (
          <>
            {agent ? <span aria-hidden className="flex"><AgentPersona agent={agent} state={homePersonaState(roster.find((entry) => entry.agent.id === agent.id) ?? { state: "unknown" })} size={20} /></span> : null}
            <span className="min-w-0 flex-1 truncate text-[13px]">{agent ? localeName(locale, agent) : row.agent_name}</span>
            <Cap className="font-display tabular-nums">{tr(`${row.calls}회`, `${row.calls}`)}</Cap>
          </>
        );
        return agent ? (
          <RowButton key={row.agent_role_id} className="rounded-(--r-sm) px-2 py-1.5 sm:min-h-9 sm:px-2" onClick={() => onOpenAgent(agent.id)}>
            {body}
            <ChevronRight aria-hidden size={14} className="shrink-0 text-(--fg-faint)" />
          </RowButton>
        ) : (
          <Row key={row.agent_role_id} density="sm" divider={false} className="px-2 py-1.5 sm:px-2">{body}</Row>
        );
      })}
    </div>
  );

  const list = catalogLoad.status === "loading" ? (
    <CardSkeleton label={tr("스킬을 불러오는 중", "Loading skills")} rows={4} />
  ) : catalogLoad.status === "error" ? (
    <CardNote className="flex flex-wrap items-center gap-3">
      <span className="min-w-0 flex-1">{tr("스킬 목록을 불러오지 못했어요.", "Could not load the skills.")}</span>
      <Button variant="secondary" size="sm" onClick={() => setAttempt((value) => value + 1)}>{tr("다시 불러오기", "Reload")}</Button>
    </CardNote>
  ) : shown.length === 0 ? (
    <div className="p-3 sm:p-4">
      <EmptyState
        bare
        icon={catalog.length ? <Search size={18} /> : <BookOpen size={18} />}
        title={catalog.length ? tr("찾는 스킬이 없어요", "No skills found") : tr("등록된 스킬이 없어요", "No skills yet")}
        action={catalog.length ? (
          <Button variant="secondary" size="sm" onClick={() => { setSearch(""); setCategory("all"); }}>{tr("조건 지우기", "Clear filters")}</Button>
        ) : undefined}
      />
    </div>
  ) : (
    <ul data-testid="skills-list" className="m-0 min-w-0 list-none p-0">
      {shown.map(({ skill, category: kind }) => {
        const description = plainSkillText(isKo ? skill.description_ko || skill.description : skill.description);
        return (
          <li key={skill.name} data-testid={`skills-row-${skill.name}`} className="flex min-w-0 items-start gap-4 border-t border-(--line-soft) px-3 py-2.5 first:border-t-0 sm:px-4">
            <span className="min-w-0 flex-1">
              <span className="block text-[13.5px] leading-5 font-medium text-(--fg) [overflow-wrap:anywhere]">{skill.name}</span>
              {description ? <span className="line-clamp-2 text-xs leading-[18px] sm:line-clamp-1 text-(--fg-muted) [overflow-wrap:anywhere]">{description}</span> : null}
            </span>
            <span className="flex shrink-0 flex-col items-end gap-0.5 text-right">
              <span className="font-display text-xs leading-4 text-(--fg) tabular-nums">
                {skill.total_calls > 0 ? tr(`누적 ${skill.total_calls.toLocaleString()}회`, `${skill.total_calls.toLocaleString()} calls`) : tr("쓴 기록 없음", "Never used")}
              </span>
              <Cap>{[label(kind), skill.total_calls > 0 ? formatDateShort(skill.last_used_at, isKo) : null].filter(Boolean).join(" · ")}</Cap>
            </span>
          </li>
        );
      })}
    </ul>
  );

  const rankingNote = rankingLoad.status === "loading"
    ? tr("순위를 불러오는 중이에요.", "Loading the ranking.")
    : rankingLoad.status === "error"
      ? tr("순위를 불러오지 못했어요.", "Could not load the ranking.")
      : tr("이 기간에 기록된 호출이 없어요.", "No calls recorded in this range.");
  const topCalls = top.items.reduce((sum, item) => sum + item.value, 0);

  return (
    <div data-testid="skills-catalog" className="grid min-w-0 gap-3 sm:gap-4">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <div className="min-w-0 basis-full sm:w-[34rem] sm:max-w-full sm:basis-auto">
          <SegmentedControl<SkillCategoryId>
            kind="tabs"
            variant="tray"
            size="sm"
            aria-label={tr("스킬 분류", "Skill categories")}
            value={category}
            onChange={setCategory}
            options={categoryKeys.map((id) => ({
              value: id,
              label: label(id),
              count: catalogLoad.status === "ready" ? (counts[id] ?? 0) : "—",
              controls: panelId,
            }))}
          />
        </div>
        <div className="min-w-0 flex-1 sm:ml-auto sm:w-56 sm:flex-none">
          <TextField
            type="search"
            size="sm"
            aria-label={tr("스킬 검색", "Search skills")}
            placeholder={tr("스킬 검색", "Search skills")}
            prefix={<Search size={14} aria-hidden />}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            clearable
            onClear={() => setSearch("")}
          />
        </div>
      </div>
      {query || category !== "all" ? null : (
        <SectionCard
          title={tr(`많이 쓴 스킬 · ${RANKING_DAYS}일`, `Most used · ${RANKING_DAYS} days`)}
          testId="skills-top"
          aside={ranking && top.items.length > 0 ? (
            <Cap className="ml-auto tabular-nums">
              {tr(`상위 ${top.items.length}개 합계 ${topCalls.toLocaleString()}회 · 부른 스킬 ${top.called}개${top.called >= RANKING_LIMIT ? " 이상" : ""}`, `Top ${top.items.length} sum ${topCalls.toLocaleString()} · ${top.called}${top.called >= RANKING_LIMIT ? "+" : ""} skills called`)}
            </Cap>
          ) : undefined}
        >
          {top.items.length === 0 ? <CardNote>{rankingNote}</CardNote> : (
            <ShareRows
              className="border-t border-(--line-soft)"
              items={top.items}
              ariaLabel={tr("스킬별 호출과 비중", "Calls and share by skill")}
              format={(value) => value.toLocaleString()}
              rowLabel={(name, value, share) => tr(`${name}, ${value}회, 상위 스킬 호출의 ${share}`, `${name}, ${value} calls, ${share} of the top skills`)}
              selectedId={picked}
              onSelect={(id) => setPicked((current) => (current === id ? null : id))}
              renderDetail={() => drill}
              moreLabel={(rest) => tr(`${rest}개 더 보기`, `Show ${rest} more`)}
            />
          )}
        </SectionCard>
      )}
      <KitCard id={panelId} role="tabpanel" aria-label={label(category)}>
        {list}
      </KitCard>
    </div>
  );
}
