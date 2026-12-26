import { queryOptions, useQuery } from "@tanstack/react-query";
import { Check, ChevronRight, Copy } from "lucide-react";
import { useId, useMemo, useRef, useState } from "react";
import { getPromptAudit, type AuditProvider, type PromptSection, type PromptSource } from "../../api/promptAudit";
import { Button } from "../../kit/free/button-clean";
import { CodeBlock } from "../../kit/free/code-block-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { TreeView, type TreeNode } from "../../kit/free/tree-view-clean";
import type { Agent } from "../../types";
import { Cap, Chip, InspSection, KitCard, Row, RowButton } from "../common/KitPrimitives";
import { auditState, fullPromptText, sectionLabels, sourceLabel, sourceShares } from "./auditModel";
import { AuditSummaryCard, counter, FULL_TOUCH_BUTTON_STYLE, sessionMeta, ShareBar, useCachedCaptions, useCopyFeedback, type AuditDetailProps } from "./AuditDetailFrame";
import { AuditRequestState } from "./AuditWorkspace";

type Tr = (ko: string, en: string) => string;

const PHONE_SECTION_LIMIT = 5;
const SOURCE_CSS_COLOR: Record<PromptSource, string> = {
  canon_file: "var(--accent)", memento: "var(--info)", runtime: "var(--fg-faint)", conditional: "color-mix(in oklch, var(--accent) 45%, var(--bg-3))",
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

function PromptOutline({ items, selected, onSelect, tr }: { items: TreeNode[]; selected: string | null; onSelect: (id: string) => void; tr: Tr }) {
  return (
    <aside aria-label={tr("목차", "Outline")} data-testid="audit-source-summary" className="w-full min-[1280px]:sticky min-[1280px]:top-4 min-[1280px]:w-[272px] min-[1280px]:shrink-0">
      <KitCard>
        <div className="px-4 py-3 font-semibold text-[var(--fg)]">{tr("목차", "Outline")}</div>
        <InspSection data-testid="audit-prompt-toc" className="max-h-[calc(100dvh-16rem)] overflow-y-auto">
          <TreeView aria-label={tr("프롬프트 항목 목차", "Prompt section outline")} items={items} selected={selected} onSelect={onSelect} />
        </InspSection>
      </KitCard>
    </aside>
  );
}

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
        stats={data ? [{ value: total, label: tr("자", "chars") }, { value: sections.length, label: tr("항목", "sections") }, { value: data.masked_count, label: tr("가림", "masked") }] : null}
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
          <KitCard as="section" aria-label={tr("항목", "Sections")} data-testid="audit-sections">
            {visible.map((section, index) => {
              const expanded = open.has(index);
              return (
                <div key={index} ref={(el) => { if (el) sectionRefs.current.set(index, el); else sectionRefs.current.delete(index); }} data-testid="audit-section" className="border-t border-[var(--line-soft)] first:border-t-0">
                  <div className="flex min-w-0 items-center">
                    <RowButton aria-expanded={expanded} aria-controls={expanded ? `${listId}-${index}` : undefined} onClick={() => toggle(index)} className="min-h-12 flex-1 py-2.5">
                      <i aria-hidden className="block size-2 shrink-0 rounded-[2px]" style={{ background: SOURCE_CSS_COLOR[section.source] }} />
                      <span className="min-w-0 flex-1">
                        <span className="flex flex-wrap items-center gap-2 leading-5 font-medium break-keep text-[var(--fg)]">
                          {labels[index]}
                          {section.masked_count ? <Chip tone="neutral">{tr(`가림 ${section.masked_count}`, `${section.masked_count} masked`)}</Chip> : null}
                        </span>
                        <Cap className="mt-0.5 block leading-5 [overflow-wrap:anywhere]">
                          {sourceLabel(section.source, tr)}
                        </Cap>
                      </span>
                      <Cap className="shrink-0 font-display tabular-nums">{chars(section.chars)}</Cap>
                      <ChevronRight size={16} aria-hidden className={`shrink-0 text-[var(--fg-muted)] transition-transform motion-reduce:transition-none ${expanded ? "rotate-90" : ""}`} />
                    </RowButton>
                    {section.source === "memento" ? (
                      <button type="button" onClick={onOpenAnchors} data-testid="audit-open-anchors" className="mr-2 inline-flex min-h-11 min-w-11 shrink-0 cursor-pointer items-center justify-center rounded-[var(--r-sm)] px-2.5 text-xs leading-4 font-medium text-[var(--accent-fg)] hover:underline focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--th-focus-ring,var(--accent))]">
                        {tr("앵커 보기", "View anchors")}
                      </button>
                    ) : null}
                  </div>
                  {expanded ? (
                    <div id={`${listId}-${index}`} className="border-t border-[var(--line-soft)] pb-2 [&_.aui-code-block-clean]:rounded-none! [&_.aui-code-block-clean]:bg-transparent! [&_.aui-code-block-clean]:shadow-none! [&_.aui-code-block-clean\_\_head]:shadow-none! [&_.aui-code-block-clean\_\_label]:invisible">
                      {section.path ? <Cap className="block px-3 pt-2.5 font-mono [overflow-wrap:anywhere] sm:px-4">{section.path}</Cap> : null}
                      <CodeBlock code={trimSectionEdges(section.text)} filename={section.path || labels[index]} showLineNumbers wrap maxHeight={420} highlightLines={highlightedLine?.sec === index ? [highlightedLine.line] : undefined} />
                    </div>
                  ) : null}
                </div>
              );
            })}
            {visible.length < sections.length ? (
              <Row className="justify-center py-1.5">
                <Button variant="ghost" style={FULL_TOUCH_BUTTON_STYLE} onClick={() => setShowAll(true)}>
                  {tr(`${sections.length - visible.length}개 더 보기`, `Show ${sections.length - visible.length} more sections`)}
                </Button>
              </Row>
            ) : null}
          </KitCard>
        </>
      )}
    </>
  );

  if (phone) return <div className="flex min-w-0 flex-col gap-3" data-testid="audit-prompt-detail" data-state={state}>{mainContent}</div>;

  return (
    <div className="flex min-w-0 flex-col gap-5 min-[1280px]:flex-row min-[1280px]:items-start" data-testid="audit-prompt-detail" data-state={state}>
      <div className="flex min-w-0 flex-1 flex-col gap-3">{mainContent}</div>
      {treeItems.length > 0 ? <PromptOutline items={treeItems} selected={selectedNode} onSelect={jumpToNode} tr={tr} /> : null}
    </div>
  );
}
