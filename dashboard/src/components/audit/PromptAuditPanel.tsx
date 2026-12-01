import { queryOptions, useQuery } from "@tanstack/react-query";
import { Check, ChevronRight, Copy } from "lucide-react";
import { useId, useMemo, useRef, useState } from "react";
import { getPromptAudit, type AuditOrigin, type AuditProvider, type PromptSection, type PromptSource } from "../../api/promptAudit";
import { Button } from "../../kit/free/button-clean";
import { CodeBlock } from "../../kit/free/code-block-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { TreeView, type TreeNode } from "../../kit/free/tree-view-clean";
import {
  DecisionTable,
  type DecisionInput,
  type DecisionOutput,
  type DecisionRequest,
  type DecisionRule,
  type DecisionTableLabels,
} from "../../kit/pro/decision-table";
import { PiiRedaction, detectPii, type PiiMatch } from "../../kit/pro/pii-redaction";
import type { Agent } from "../../types";
import { Cap, Chip, Desc, Eyebrow, InspSection, KitCard, Row, RowButton, RuleItem } from "../common/KitPrimitives";
import { PROMPT_SOURCES, auditState, fullPromptText, sectionLabels, sourceLabel, sourceShares } from "./auditModel";
import { AuditSummaryCard, counter, FULL_TOUCH_BUTTON_STYLE, sessionMeta, ShareBar, useCachedCaptions, useCopyFeedback, type AuditDetailProps } from "./AuditDetailFrame";
import { AuditRequestState } from "./AuditWorkspace";

type Tr = (ko: string, en: string) => string;

const PHONE_SECTION_LIMIT = 5;
const SOURCE_CSS_COLOR: Record<PromptSource, string> = {
  canon_file: "var(--accent)", memento: "var(--info)", runtime: "var(--fg-faint)", conditional: "var(--warn)",
};

const promptAuditQuery = (agentId: string, provider: AuditProvider) => queryOptions({
  queryKey: ["audit", "prompt", agentId, provider],
  queryFn: ({ signal }) => getPromptAudit(agentId, provider, signal),
  retry: false,
});

export function usePromptCaptions(list: Agent[], isKo: boolean, tr: Tr): (agent: Agent) => string {
  const count = counter(isKo);
  return useCachedCaptions(list, promptAuditQuery, (data) => {
    if (data.origin === "unavailable") return tr("세션 없음", "No session");
    const total = data.sections.reduce((sum, section) => sum + section.chars, 0);
    const chars = tr(`${count(total)}자`, `${count(total)} chars`);
    return data.origin === "latest_saved" ? `${chars} · ${tr("최근 저장본", "latest saved")}` : chars;
  });
}

const trimSectionEdges = (text: string) => text.replace(/^\n+|\n+$/g, "");
const isPromptSource = (value: unknown): value is PromptSource =>
  typeof value === "string" && (PROMPT_SOURCES as readonly string[]).includes(value);

export function resolveSelectedSectionIndex(selectedNode: string | null, sectionCount: number): number {
  if (sectionCount <= 0 || !selectedNode) return 0;
  const m = /^sec-(\d+)(?:-line-\d+)?$/.exec(selectedNode);
  const idx = m ? Number(m[1]) : -1;
  return Number.isInteger(idx) && idx >= 0 && idx < sectionCount ? idx : 0;
}

function summarizeSnippet(raw: string, maxChars = 200): string {
  const cleaned = trimSectionEdges(raw).replace(/\s+/g, " ").trim();
  if (!cleaned) return "—";
  return cleaned.length <= maxChars ? cleaned : `${cleaned.slice(0, maxChars)}…`;
}

export function buildPromptRedactionSummaryText(
  sections: PromptSection[],
  labels: string[],
  maskedCount: number,
  activeSectionIndex: number,
  tr: Tr,
): string {
  const maskedRows = sections
    .map((section, idx) => ({ section, label: labels[idx] ?? section.name }))
    .filter(({ section }) => section.masked_count > 0);
  if (maskedRows.length > 0) {
    return maskedRows
      .map(({ section, label }) => `[${label} · ${tr(`가림 ${section.masked_count}곳`, `${section.masked_count} masked`)}] ${summarizeSnippet(section.text, 180)}`)
      .join("\n\n");
  }
  const active = sections[activeSectionIndex] ?? sections[0];
  if (!active) return "";
  const activeLabel = labels[activeSectionIndex] ?? active.name;
  const header = maskedCount > 0
    ? tr(`[전체 가림 ${maskedCount}곳 · ${activeLabel}]`, `[${maskedCount} masked · ${activeLabel}]`)
    : tr(`[마스킹 구간 없음 (0곳) · ${activeLabel}]`, `[No masked spans (0) · ${activeLabel}]`);
  return `${header} ${summarizeSnippet(active.text, 200)}`;
}

export function detectServerMaskedSpans(text: string): PiiMatch[] {
  const candidates: PiiMatch[] = [...detectPii(text, { names: [] })];
  const maskRe = /\*{3,}|\[REDACTED[^\]]*\]|<redacted>/gi;
  let match: RegExpExecArray | null;
  while ((match = maskRe.exec(text)) !== null) {
    candidates.push({ type: "name", start: match.index, end: match.index + match[0].length });
  }
  candidates.sort((a, b) => a.start - b.start || a.end - b.end);
  const merged: PiiMatch[] = [];
  let cursor = 0;
  for (const span of candidates) {
    if (span.start >= cursor && span.end > span.start) {
      merged.push(span);
      cursor = span.end;
    }
  }
  return merged;
}

export function buildPromptDecisionModel(
  agentId: string,
  provider: AuditProvider,
  sections: PromptSection[],
  labels: string[],
  activeSectionIndex: number,
  isKo: boolean,
  tr: Tr,
) {
  const count = counter(isKo);
  const charsFmt = (value: number) => tr(`${count(value)}자`, `${count(value)} chars`);

  const inputs: DecisionInput[] = [
    { id: "source", label: tr("출처", "Source"), type: "string", format: (v) => (isPromptSource(v) ? sourceLabel(v, tr) : String(v ?? "—")) },
    { id: "chars", label: tr("길이", "Chars"), type: "number", format: (v) => charsFmt(Number(v ?? 0)) },
    { id: "masked_count", label: tr("가림", "Masked"), type: "number", format: (v) => tr(`${count(Number(v ?? 0))}곳`, `${count(Number(v ?? 0))}`) },
  ];
  const outputs: DecisionOutput[] = [
    { id: "policy", label: tr("조립·보호 정책", "Assembly policy") },
    { id: "basis", label: tr("감사 근거", "Audit basis") },
  ];
  const rules: DecisionRule[] = [
    {
      id: "rule-masked",
      when: { masked_count: "> 0" },
      then: { policy: { text: tr("비밀값 마스킹 적용", "Secret masking applied"), tone: "warn" }, basis: tr("민감 토큰 *** 가림 처리", "Sensitive values masked with ***") },
      note: tr("민감한 비밀값이 감지되어 서버 경계에서 *** 로 마스킹된 뒤 전달되었습니다.", "Sensitive values were masked with *** at the server boundary before inspection."),
    },
    {
      id: "rule-canon",
      when: { source: '"canon_file"', masked_count: "0" },
      then: { policy: { text: tr("정본 보호 읽기 전용", "Canon protected read-only"), tone: "ok" }, basis: tr("정본 파일 원문 직결", "Loaded verbatim from canon file") },
      note: tr("저장소 정본 마크다운 파일에서 변조 없이 읽기 전용으로 조립된 섹션입니다.", "Assembled read-only and verbatim from the repository canon file."),
    },
    {
      id: "rule-memento",
      when: { source: '"memento"', masked_count: "0" },
      then: { policy: { text: tr("앵커 한도 검사", "Anchor limit check"), tone: "info" }, basis: tr("기억 앵커 용량·범위 검증", "Memento anchor budget verified") },
      note: tr("세션 시작 시 주입된 Memento 앵커 기억 블록으로 글자 수 한도 감사를 따릅니다.", "Memento anchor memory block injected at session start under character budget checks."),
    },
    {
      id: "rule-conditional",
      when: { source: '"conditional"', masked_count: "0" },
      then: { policy: { text: tr("조건부 주입", "Conditional injection"), tone: "info" }, basis: tr("역할·채널 활성 조건 충족", "Active role/channel condition matched") },
      note: tr("채널 역할 바인딩 또는 대기 턴 정책 조건이 켜졌을 때만 포함되는 섹션입니다.", "Included only when channel binding or queued-turn conditions are active."),
    },
    {
      id: "rule-runtime",
      when: {},
      then: { policy: { text: tr("런타임 주입", "Runtime injection"), tone: "ok" }, basis: tr("동적 세션 문맥 조립", "Dynamic session context") },
      note: tr("기본 폴백 규칙 — 현재 세션·시각·호스트 런타임 문맥으로 조립되었습니다.", "Default fallback rule — populated from live session, time, and host context."),
    },
  ];

  const history: DecisionRequest[] = sections.map((sec, idx) => ({
    id: `${agentId}:${provider}:sec-${idx}`,
    name: labels[idx] ?? sec.name,
    source: sourceLabel(sec.source, tr),
    detail: sec.path ?? `#${idx + 1}`,
    values: { source: sec.source, chars: sec.chars, masked_count: sec.masked_count },
  }));

  const tableLabels: Partial<DecisionTableLabels> = {
    defaultName: tr("프롬프트 조립·마스킹 정책 결정표", "Prompt assembly & masking policy"),
    empty: tr("정의된 감사 정책 규칙이 없습니다.", "No audit policy rules defined."),
    notesHeader: tr("감사 비고", "Audit note"),
    rulePrefix: tr("규칙", "Rule"),
    matched: tr("일치", "Matched"),
    notMatched: tr("불일치", "Not matched"),
    checkingRule: (num) => tr(`규칙 ${num} 조건 검사 중`, `Checking rule ${num}`),
    matchedAnnouncement: (nums) => tr(`규칙 ${nums.join(", ")} 일치`, `Matched rule ${nums.join(", ")}`),
    noMatchAnnouncement: tr("일치하는 규칙이 없습니다", "No matching rule"),
    closeCard: tr("규칙 상세 닫기", "Close rule details"),
    historyLabel: tr("섹션 선택", "Inspect section"),
    hitPolicyTitles: {
      U: tr("Unique — 단일 규칙만 일치", "Unique — single matching rule"),
      F: tr("First — 첫 번째 일치 규칙 선택", "First — first matching rule wins"),
      P: tr("Priority — 우선순위 일치", "Priority — priority order"),
      A: tr("Any — 동일 결론 다중 일치", "Any — matching rules agree"),
      C: tr("Collect — 모든 일치 규칙 수집", "Collect — collect all matches"),
    },
    cellState: { true: tr("충족", "true"), false: tr("미충족", "false"), unknown: tr("미확인", "unknown"), skipped: tr("건너뜀", "skipped") },
  };

  return { inputs, outputs, rules, request: history[activeSectionIndex] ?? history[0], history, tableLabels };
}

function buildSectionTree(sections: PromptSection[], labels: string[], charsFmt: (n: number) => string): TreeNode[] {
  return sections.map((section, index) => {
    const headings: TreeNode[] = [];
    let inFence = false;
    trimSectionEdges(section.text).split("\n").forEach((raw, lineIdx) => {
      const trimmed = raw.trimStart();
      if (/^(`{3,}|~{3,})/.test(trimmed)) inFence = !inFence;
      else if (!inFence) {
        const m = /^(#{1,2})\s+(.+?)\s*#*$/.exec(trimmed);
        if (m) headings.push({ id: `sec-${index}-line-${lineIdx + 1}`, label: `${m[1]} ${m[2].trim()}`, meta: `L${lineIdx + 1}` });
      }
    });
    return {
      id: `sec-${index}`,
      label: labels[index] ?? section.name,
      meta: charsFmt(section.chars),
      icon: <i aria-hidden className="block size-2 rounded-[2px]" style={{ background: SOURCE_CSS_COLOR[section.source] }} />,
      children: headings.length > 0 ? headings : undefined,
    };
  });
}

/** Right-hand desktop inspector summarizing section TOC (`TreeView`), canon logical paths and origin semantics. */
function PromptSourceInspector({ sections, labels, treeItems, selectedNode, onSelectNode, origin, maskedCount, isKo, tr }: {
  sections: PromptSection[]; labels: string[]; treeItems: TreeNode[];
  selectedNode: string | null; onSelectNode: (id: string) => void;
  origin: AuditOrigin; maskedCount: number; isKo: boolean; tr: Tr;
}) {
  const count = counter(isKo);
  const canonRows = sections.map((section, index) => ({ section, label: labels[index] })).filter(({ section }) => section.source === "canon_file");

  return (
    <aside aria-label={tr("출처 요약", "Source summary")} data-testid="audit-source-summary" className="w-full min-[1440px]:w-[288px] min-[1440px]:shrink-0">
      <KitCard>
        <div className="px-4 py-3.5 text-sm leading-5 font-semibold text-[var(--fg)]">{tr("출처 요약", "Source summary")}</div>
        {treeItems.length > 0 ? (
          <InspSection data-testid="audit-prompt-toc">
            <Eyebrow>{tr("섹션 목차", "Section outline")}</Eyebrow>
            <TreeView aria-label={tr("프롬프트 섹션 목차", "Prompt section outline")} items={treeItems} selected={selectedNode} onSelect={onSelectNode} />
          </InspSection>
        ) : null}
        {canonRows.length > 0 ? (
          <InspSection>
            <Eyebrow>{tr("정본 파일", "Canon files")}</Eyebrow>
            {canonRows.map(({ section, label }, index) => (
              <RuleItem key={index} tone="info">
                <div className="font-medium text-[var(--fg)]">{label}</div>
                {section.path ? <Cap className="block font-mono [overflow-wrap:anywhere]">{section.path}</Cap> : null}
              </RuleItem>
            ))}
          </InspSection>
        ) : null}
        <InspSection>
          <Eyebrow>{tr("이 화면이 쓰는 값", "What this screen shows")}</Eyebrow>
          <RuleItem tone={origin === "current_session" ? "ok" : "neutral"}>
            <Desc className="text-[var(--fg-dim)]">
              {origin === "current_session" ? tr("지금 열려 있는 세션의 시스템 프롬프트예요.", "System prompt from the live session.") : tr("열린 세션이 없어 최근 저장본을 보여 줘요.", "No live session; showing the latest saved copy.")}
            </Desc>
          </RuleItem>
          {maskedCount > 0 ? (
            <RuleItem tone="warn">
              <Desc className="text-[var(--fg-dim)]">{tr(`민감한 값 ${count(maskedCount)}곳을 *** 로 가렸어요.`, `Masked ${count(maskedCount)} sensitive values with ***.`)}</Desc>
            </RuleItem>
          ) : null}
          <RuleItem tone="neutral">
            <Desc>{tr("세션과 저장본이 모두 없으면 재구성하지 않고 비워 둬요.", "Shown empty without rebuilding when no session or saved copy exists.")}</Desc>
          </RuleItem>
        </InspSection>
      </KitCard>
    </aside>
  );
}

/** One agent's system prompt: head, totals, share by source, `TreeView` outline and `CodeBlock` section inspection. */
export function PromptAuditDetail({ onOpenAnchors, ...detail }: AuditDetailProps & { onOpenAnchors: () => void }) {
  const { agent, provider, phone, isKo, tr } = detail;
  const query = useQuery(promptAuditQuery(agent.id, provider));
  const state = auditState(query.error, query.data?.origin);
  const data = state === "ready" ? query.data : undefined;
  const sections = useMemo(() => data?.sections ?? [], [data]);
  const labels = useMemo(() => sectionLabels(sections, tr), [sections, tr]);
  const [open, setOpen] = useState<ReadonlySet<number>>(() => new Set());
  const [selectedNode, setSelectedNode] = useState<string | null>(null);
  const [highlightedLine, setHighlightedLine] = useState<{ sec: number; line: number } | null>(null);
  const [showAll, setShowAll] = useState(false);
  const sectionRefs = useRef(new Map<number, HTMLDivElement>());
  const copied = useCopyFeedback<"all">(tr);
  const listId = useId();
  const count = counter(isKo);
  const chars = (value: number) => tr(`${count(value)}자`, `${count(value)} chars`);
  const treeItems = useMemo(() => buildSectionTree(sections, labels, chars), [sections, labels, isKo]);

  const activeSectionIndex = useMemo(() => resolveSelectedSectionIndex(selectedNode, sections.length), [selectedNode, sections.length]);
  const decisionModel = useMemo(
    () => buildPromptDecisionModel(agent.id, provider, sections, labels, activeSectionIndex, isKo, tr),
    [agent.id, provider, sections, labels, activeSectionIndex, isKo, tr],
  );
  const redactionSummaryText = useMemo(
    () => buildPromptRedactionSummaryText(sections, labels, data?.masked_count ?? 0, activeSectionIndex, tr),
    [sections, labels, data?.masked_count, activeSectionIndex, tr],
  );
  const maskedSectionEntries = useMemo(
    () => sections.map((section, idx) => ({ section, label: labels[idx] ?? section.name, idx })).filter(({ section }) => section.masked_count > 0),
    [sections, labels],
  );

  const copyLabel = copied.label("all", tr("전문 복사", "Copy all"));
  const copyIcon = copied.done("all") ? <Check aria-hidden /> : <Copy aria-hidden />;
  const copyAll = () => copied.copy("all", fullPromptText(sections));
  const retry = () => void query.refetch();

  const total = sections.reduce((sum, section) => sum + section.chars, 0);
  const shares = sourceShares(sections).filter((share) => share.chars > 0);
  const visible = phone && !showAll ? sections.slice(0, PHONE_SECTION_LIMIT) : sections;
  const toggle = (index: number) => {
    setSelectedNode(`sec-${index}`);
    setOpen((current) => {
      const next = new Set(current);
      if (!next.delete(index)) next.add(index);
      return next;
    });
  };

  const jumpToNode = (id: string) => {
    setSelectedNode(id);
    const m = /^sec-(\d+)(?:-line-(\d+))?$/.exec(id);
    if (!m) return;
    const secIdx = Number(m[1]), lineNum = m[2] ? Number(m[2]) : null;
    if (phone && secIdx >= PHONE_SECTION_LIMIT) setShowAll(true);
    setOpen((cur) => new Set(cur).add(secIdx));
    setHighlightedLine(lineNum ? { sec: secIdx, line: lineNum } : null);
    requestAnimationFrame(() => sectionRefs.current.get(secIdx)?.scrollIntoView({ block: "nearest" }));
  };

  const agentDisplayName = isKo ? agent.name_ko || agent.name || agent.id : agent.name || agent.id;

  const mainContent = (
    <>
      <AuditSummaryCard
        detail={detail}
        label={tr("프롬프트 요약", "Prompt summary")}
        meta={sessionMeta(detail, data?.session_started_at, data?.origin, tr("최근 저장본", "latest saved copy"))}
        fetching={query.isFetching}
        onRefresh={retry}
        actions={phone ? (
          <IconButton className="min-h-11 min-w-11" icon={copyIcon} label={copyLabel} disabled={!sections.length} onClick={copyAll} data-testid="audit-copy" />
        ) : (
          <Button variant="secondary" size="sm" icon={copyIcon} disabled={!sections.length} onClick={copyAll} data-testid="audit-copy">{copyLabel}</Button>
        )}
        stats={data ? [{ value: total, label: tr("자", "chars") }, { value: sections.length, label: tr("섹션", "sections") }, { value: data.masked_count, label: tr("가림", "masked") }] : null}
      >
        {data ? (
          <ShareBar
            compact={phone}
            testId="audit-share-bar"
            ariaLabel={`${tr("출처별 비율", "Share by source")}: ${shares.map((s) => `${sourceLabel(s.source, tr)} ${s.percent}%`).join(", ")}`}
            segments={shares.map((s) => ({ key: s.source, value: s.chars, color: SOURCE_CSS_COLOR[s.source], label: `${sourceLabel(s.source, tr)} ${chars(s.chars)} (${s.percent}%)` }))}
          />
        ) : null}
      </AuditSummaryCard>

      {state !== "ready" ? (
        <AuditRequestState state={state} retrying={query.isFetching} onRetry={retry} tr={tr} />
      ) : (
        <>
          <KitCard as="section" aria-label={tr("섹션", "Sections")} data-testid="audit-sections">
            {visible.map((section, index) => {
              const expanded = open.has(index);
              return (
                <div key={index} ref={(el) => { if (el) sectionRefs.current.set(index, el); else sectionRefs.current.delete(index); }} data-testid="audit-section" className="border-t border-[var(--line-soft)] first:border-t-0">
                  <div className="flex min-w-0 items-center">
                    <RowButton aria-expanded={expanded} aria-controls={expanded ? `${listId}-${index}` : undefined} selected={expanded} aria-current={undefined} onClick={() => toggle(index)} className="min-h-14 flex-1 py-2.5">
                      <i aria-hidden className={`block shrink-0 ${phone ? "size-2 rounded-full" : "h-7 w-1 rounded-[2px]"}`} style={{ background: SOURCE_CSS_COLOR[section.source] }} />
                      <span className="min-w-0 flex-1">
                        <span className="flex flex-wrap items-center gap-2 text-sm leading-5 font-medium break-keep text-[var(--fg)]">
                          {labels[index]}
                          {section.masked_count ? <Chip tone="neutral">{tr(`가림 ${section.masked_count}`, `${section.masked_count} masked`)}</Chip> : null}
                        </span>
                        <Cap className="mt-0.5 block leading-5 [overflow-wrap:anywhere]">
                          {sourceLabel(section.source, tr)}
                          {section.path ? <> · <span className="font-mono">{section.path}</span></> : null}
                        </Cap>
                      </span>
                      <Cap className="shrink-0 font-display tabular-nums">{chars(section.chars)}</Cap>
                      <ChevronRight size={16} aria-hidden className={`shrink-0 text-[var(--fg-muted)] transition-transform motion-reduce:transition-none ${expanded ? "rotate-90" : ""}`} />
                    </RowButton>
                    {section.source === "memento" ? (
                      <button type="button" onClick={onOpenAnchors} data-testid="audit-open-anchors" className="mr-2 inline-flex min-h-11 min-w-11 shrink-0 cursor-pointer items-center justify-center rounded-[var(--r-sm)] px-2.5 text-xs leading-4 font-medium text-[var(--accent-fg)] hover:underline focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--accent)]">
                        {tr("앵커 감사", "Audit anchors")}
                      </button>
                    ) : null}
                  </div>
                  {expanded ? (
                    <div id={`${listId}-${index}`} className="mx-3 mb-3 sm:mx-4">
                      <CodeBlock code={trimSectionEdges(section.text)} filename={section.path || labels[index]} showLineNumbers wrap maxHeight={420} highlightLines={highlightedLine?.sec === index ? [highlightedLine.line] : undefined} />
                    </div>
                  ) : null}
                </div>
              );
            })}
            {visible.length < sections.length ? (
              <Row className="justify-center py-1.5">
                <Button variant="ghost" style={FULL_TOUCH_BUTTON_STYLE} onClick={() => setShowAll(true)}>
                  {tr(`섹션 ${sections.length - visible.length}개 더 보기`, `Show ${sections.length - visible.length} more sections`)}
                </Button>
              </Row>
            ) : null}
          </KitCard>

          {data && sections.length > 0 ? (
            <div className="grid min-w-0 gap-3" data-testid="audit-policy-diagnostics">
              <div className="min-w-0" data-testid="audit-decision-table">
                <DecisionTable
                  name={tr("프롬프트 조립·마스킹 정책 결정표", "Prompt assembly & masking policy")}
                  version="DMN"
                  hitPolicy="F"
                  pace={0}
                  inputs={decisionModel.inputs}
                  outputs={decisionModel.outputs}
                  rules={decisionModel.rules}
                  request={decisionModel.request}
                  history={decisionModel.history}
                  agent={{ id: agent.id, name: agentDisplayName }}
                  labels={decisionModel.tableLabels}
                  onPick={(reqId) => {
                    const m = /:sec-(\d+)$/.exec(reqId);
                    if (m) setSelectedNode(`sec-${Number(m[1])}`);
                  }}
                />
              </div>

              <KitCard as="section" aria-label={tr("민감정보 마스킹 요약", "Sensitive value masking summary")} data-testid="audit-pii-redaction">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--line-soft)] px-4 py-3">
                  <div className="min-w-0">
                    <div className="text-sm leading-5 font-semibold text-[var(--fg)]">
                      {tr("민감정보 마스킹 요약", "Sensitive value masking summary")}
                    </div>
                    <Cap className="mt-0.5 block break-keep">
                      {data.masked_count > 0
                        ? tr(`서버가 민감 구간 ${count(data.masked_count)}곳을 *** 로 마스킹한 요약 본문입니다.`, `Server-redacted summary covering ${count(data.masked_count)} masked sensitive span(s).`)
                        : tr("마스킹된 민감 구간이 없습니다(0곳). 선택된 섹션의 안전 본문을 검증할 수 있습니다.", "No masked sensitive spans (0). Inspect the active section preview safely.")}
                    </Cap>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Chip tone="neutral">{tr(`총 가림 ${count(data.masked_count)}곳`, `${count(data.masked_count)} masked`)}</Chip>
                    {maskedSectionEntries.map(({ label, section, idx }) => (
                      <button
                        key={idx}
                        type="button"
                        onClick={() => jumpToNode(`sec-${idx}`)}
                        className="inline-flex min-h-11 min-w-11 cursor-pointer items-center rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-[var(--bg-2)] px-2.5 text-xs font-medium text-[var(--fg)] hover:border-[var(--accent)] focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--accent)]"
                      >
                        {label} · {tr(`가림 ${section.masked_count}`, `${section.masked_count} masked`)}
                      </button>
                    ))}
                  </div>
                </div>
                <div className="min-w-0 p-3 sm:p-4">
                  <PiiRedaction
                    key={`${agent.id}:${provider}:${maskedSectionEntries.length ? "masked" : activeSectionIndex}`}
                    defaultMessage={redactionSummaryText}
                    editable={false}
                    names={[]}
                    autoPlay={false}
                    detect={(text) => detectServerMaskedSpans(text)}
                    send={async () =>
                      tr(
                        `프롬프트 마스킹 감사 확인: 총 가림 ${count(data.masked_count)}곳 (마스킹 섹션 ${count(maskedSectionEntries.length)}개 / 전체 ${count(sections.length)}개). 원문 비밀값은 대시보드로 전송되지 않습니다.`,
                        `Prompt masking audit verified: ${count(data.masked_count)} masked span(s) across ${count(maskedSectionEntries.length)} of ${count(sections.length)} section(s). Raw secrets never leave the server.`,
                      )
                    }
                    model={{ name: tr(`${provider.toUpperCase()} 마스킹 감사`, `${provider.toUpperCase()} Redaction Audit`) }}
                  />
                </div>
              </KitCard>
            </div>
          ) : null}
        </>
      )}
    </>
  );

  if (phone) return <div className="flex min-w-0 flex-col gap-3" data-testid="audit-prompt-detail" data-state={state}>{mainContent}</div>;

  return (
    <div className="flex min-w-0 flex-col gap-5 min-[1440px]:flex-row min-[1440px]:items-start" data-testid="audit-prompt-detail" data-state={state}>
      <div className="flex min-w-0 flex-1 flex-col gap-3">{mainContent}</div>
      {data ? <PromptSourceInspector sections={sections} labels={labels} treeItems={treeItems} selectedNode={selectedNode} onSelectNode={jumpToNode} origin={data.origin} maskedCount={data.masked_count} isKo={isKo} tr={tr} /> : null}
    </div>
  );
}
