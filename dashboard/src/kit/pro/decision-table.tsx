// Clean-room implementation from public specification (decision-table-clean.md).
// No affectUI Pro source, registry, bundle, or proprietary assets were accessed or used.
"use client";

import { Check, HelpCircle, History, Minus, ShieldAlert, Sparkles, User, X } from "lucide-react";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from "react";

export type DecisionHitPolicy = "U" | "F" | "P" | "A" | "C";
export type DecisionOutputTone = "ok" | "warn" | "bad" | "info";
export type DecisionCellResult = "true" | "false" | "unknown" | "skipped";

export interface DecisionInput {
  id: string;
  label: string;
  type?: "number" | "string" | "boolean";
  format?: (value: unknown) => string;
  width?: number;
}

export interface DecisionOutput {
  id: string;
  label: string;
  width?: number;
}

export interface DecisionOutputObject {
  text: string;
  tone?: DecisionOutputTone;
  logo?: ReactNode;
}

export type DecisionOutputValue = string | DecisionOutputObject;

export interface DecisionRule {
  id: string;
  when: Record<string, string | undefined>;
  then: Record<string, DecisionOutputValue | undefined>;
  note?: string;
}

export interface DecisionRequest {
  id: string;
  name: string;
  photo?: string;
  source?: string;
  detail?: string;
  values: Record<string, unknown>;
}

export interface DecisionAgent {
  id: string;
  name: string;
}

export interface DecisionTableLabels {
  defaultName: string;
  empty: string;
  notesHeader: string;
  rulePrefix: string;
  matched: string;
  notMatched: string;
  checkingRule: (num: number) => string;
  matchedAnnouncement: (nums: number[]) => string;
  noMatchAnnouncement: string;
  closeCard: string;
  historyLabel: string;
  hitPolicyTitles: Record<DecisionHitPolicy, string>;
  cellState: Record<DecisionCellResult, string>;
}

export interface DecisionTableProps {
  name?: string;
  version?: string;
  inputs?: DecisionInput[];
  outputs?: DecisionOutput[];
  rules?: DecisionRule[];
  hitPolicy?: DecisionHitPolicy;
  request?: DecisionRequest;
  agent?: DecisionAgent;
  history?: DecisionRequest[];
  onPick?: (requestId: string) => void;
  onDecide?: (ruleIds: string[]) => void;
  pace?: number;
  labels?: Partial<DecisionTableLabels>;
  className?: string;
  style?: CSSProperties;
}

const DEFAULT_LABELS: DecisionTableLabels = {
  defaultName: "Decision Table",
  empty: "정의된 결정 규칙이 없습니다.",
  notesHeader: "비고",
  rulePrefix: "규칙",
  matched: "일치",
  notMatched: "불일치",
  checkingRule: (num) => `규칙 ${num} 조건 검사 중`,
  matchedAnnouncement: (nums) => `규칙 ${nums.join(", ")} 일치`,
  noMatchAnnouncement: "일치하는 규칙이 없습니다",
  closeCard: "규칙 상세 닫기",
  historyLabel: "이전 요청 다시 검사",
  hitPolicyTitles: {
    U: "Unique — 단일 규칙만 일치",
    F: "First — 첫 번째 일치 규칙 선택",
    P: "Priority — 우선순위 일치",
    A: "Any — 동일 결론 다중 일치",
    C: "Collect — 모든 일치 규칙 수집",
  },
  cellState: {
    true: "true",
    false: "false",
    unknown: "unknown",
    skipped: "건너뜀",
  },
};

function splitDmnDisjunction(expr: string): string[] {
  const parts: string[] = [];
  let cur = "";
  let quote: '"' | "'" | null = null;
  let depth = 0;
  for (let i = 0; i < expr.length; i += 1) {
    const ch = expr[i];
    if (quote) {
      cur += ch;
      if (ch === quote && expr[i - 1] !== "\\") quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      cur += ch;
      continue;
    }
    if (ch === "[" || ch === "(") depth += 1;
    else if (ch === "]" || ch === ")") depth = Math.max(0, depth - 1);
    if (ch === "," && depth === 0) {
      if (cur.trim()) parts.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) parts.push(cur.trim());
  return parts;
}

function unquote(raw: string): { quoted: boolean; text: string } {
  const trimmed = raw.trim();
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    return { quoted: true, text: trimmed.slice(1, -1) };
  }
  return { quoted: false, text: trimmed };
}

/** Evaluates a single DMN unary test expression against a request value */
export function evaluateDmnCondition(
  condition: string | undefined,
  value: unknown,
): "true" | "false" | "unknown" {
  const raw = (condition ?? "-").trim();
  if (raw === "" || raw === "-") return "true";
  if (value === undefined || value === null || (typeof value === "number" && Number.isNaN(value))) {
    return "unknown";
  }

  // Negation: not(...)
  const notMatch = raw.match(/^not\s*\(([\s\S]*)\)$/i);
  if (notMatch) {
    const inner = evaluateDmnCondition(notMatch[1], value);
    if (inner === "unknown") return "unknown";
    return inner === "true" ? "false" : "true";
  }

  // Disjunction: a, b, c
  const branches = splitDmnDisjunction(raw);
  if (branches.length > 1) {
    let sawUnknown = false;
    for (const branch of branches) {
      const res = evaluateDmnCondition(branch, value);
      if (res === "true") return "true";
      if (res === "unknown") sawUnknown = true;
    }
    return sawUnknown ? "unknown" : "false";
  }

  const term = branches[0] ?? raw;

  // Range: [50..500], (50..500], [50..500), ]50..500[
  const rangeMatch = term.match(
    /^([\[(\]])\s*(-?\d+(?:\.\d+)?)\s*\.\.\s*(-?\d+(?:\.\d+)?)\s*([\](\[])$/,
  );
  if (rangeMatch) {
    const num = typeof value === "number" ? value : Number(value);
    if (!Number.isFinite(num)) return "unknown";
    const leftInc = rangeMatch[1] === "[";
    const rightInc = rangeMatch[4] === "]";
    const min = Number(rangeMatch[2]);
    const max = Number(rangeMatch[3]);
    const okLeft = leftInc ? num >= min : num > min;
    const okRight = rightInc ? num <= max : num < max;
    return okLeft && okRight ? "true" : "false";
  }

  // Comparison: <=, >=, !=, <>, <, >, =
  const cmpMatch = term.match(/^(<=|>=|!=|<>|<|>|=)\s*(.+)$/);
  if (cmpMatch) {
    const op = cmpMatch[1];
    const rhsInfo = unquote(cmpMatch[2]);
    if (!rhsInfo.quoted && /^-?\d+(?:\.\d+)?$/.test(rhsInfo.text)) {
      const lhsNum = typeof value === "number" ? value : Number(value);
      const rhsNum = Number(rhsInfo.text);
      if (!Number.isFinite(lhsNum)) return "unknown";
      if (op === "<") return lhsNum < rhsNum ? "true" : "false";
      if (op === "<=") return lhsNum <= rhsNum ? "true" : "false";
      if (op === ">") return lhsNum > rhsNum ? "true" : "false";
      if (op === ">=") return lhsNum >= rhsNum ? "true" : "false";
      if (op === "=") return lhsNum === rhsNum ? "true" : "false";
      return lhsNum !== rhsNum ? "true" : "false";
    }
    const lhsStr = String(value);
    if (op === "=") return lhsStr === rhsInfo.text ? "true" : "false";
    if (op === "!=" || op === "<>") return lhsStr !== rhsInfo.text ? "true" : "false";
    if (op === "<") return lhsStr < rhsInfo.text ? "true" : "false";
    if (op === "<=") return lhsStr <= rhsInfo.text ? "true" : "false";
    if (op === ">") return lhsStr > rhsInfo.text ? "true" : "false";
    return lhsStr >= rhsInfo.text ? "true" : "false";
  }

  // Quoted string literal
  const unq = unquote(term);
  if (unq.quoted) {
    return String(value) === unq.text ? "true" : "false";
  }

  // Boolean literal
  if (term === "true" || term === "false") {
    const expected = term === "true";
    if (typeof value === "boolean") return value === expected ? "true" : "false";
    if (String(value).toLowerCase() === term) return "true";
    return "false";
  }

  // Numeric literal
  if (/^-?\d+(?:\.\d+)?$/.test(term)) {
    const num = typeof value === "number" ? value : Number(value);
    if (!Number.isFinite(num)) return "false";
    return num === Number(term) ? "true" : "false";
  }

  return String(value).trim() === term ? "true" : "false";
}

export interface EvaluatedDecisionRow {
  ruleId: string;
  checked: boolean;
  matched: boolean;
  cells: Record<string, DecisionCellResult>;
}

export function evaluateDecisionRules(
  inputs: DecisionInput[],
  rules: DecisionRule[],
  values: Record<string, unknown>,
  hitPolicy: DecisionHitPolicy = "F",
): { rows: EvaluatedDecisionRow[]; matchedRuleIds: string[] } {
  const rows: EvaluatedDecisionRow[] = [];
  const matchedRuleIds: string[] = [];
  let haltedByFirst = false;

  for (const rule of rules) {
    if (haltedByFirst) {
      const skippedCells: Record<string, DecisionCellResult> = {};
      for (const inp of inputs) skippedCells[inp.id] = "skipped";
      rows.push({ ruleId: rule.id, checked: false, matched: false, cells: skippedCells });
      continue;
    }

    const cells: Record<string, DecisionCellResult> = {};
    let rowMatched = true;
    let failedAlready = false;

    for (const inp of inputs) {
      if (failedAlready) {
        cells[inp.id] = "skipped";
        continue;
      }
      const cond = rule.when?.[inp.id];
      const res = evaluateDmnCondition(cond, values[inp.id]);
      cells[inp.id] = res;
      if (res !== "true") {
        rowMatched = false;
        failedAlready = true;
      }
    }

    rows.push({ ruleId: rule.id, checked: true, matched: rowMatched, cells });
    if (rowMatched) {
      matchedRuleIds.push(rule.id);
      if (hitPolicy === "F") {
        haltedByFirst = true;
      }
    }
  }

  return { rows, matchedRuleIds };
}

function dmnPixelMatrix(seed: string): boolean[] {
  const s = String(seed || "agent");
  let h = 2166136261;
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const half: boolean[] = [];
  let lit = 0;
  for (let i = 0; i < 15; i += 1) {
    const on = (((h >>> (i % 21)) ^ (h >>> ((i * 5) % 17))) & 1) === 1;
    half.push(on);
    if (on) lit += 1;
  }
  if (lit < 5) {
    half[0] = true;
    half[4] = true;
    half[7] = true;
    half[12] = true;
  }
  const out: boolean[] = [];
  for (let r = 0; r < 5; r += 1) {
    out.push(half[r * 3], half[r * 3 + 1], half[r * 3 + 2], half[r * 3 + 1], half[r * 3]);
  }
  return out;
}

function AgentPixel({ id, twinkle }: { id: string; twinkle?: boolean }) {
  const cells = useMemo(() => dmnPixelMatrix(id), [id]);
  return (
    <span className="aui-decision-table-agent-mark" data-twinkle={twinkle || undefined} aria-hidden="true">
      {cells.map((on, i) => (
        <i
          key={i}
          data-on={on || undefined}
          style={on && twinkle ? { animationDelay: `${(Math.floor(i / 5) + (i % 5)) * 80}ms` } : undefined}
        />
      ))}
    </span>
  );
}

function formatInputValue(inp: DecisionInput, val: unknown): string {
  if (val === undefined || val === null) return "—";
  if (inp.format) {
    try {
      return inp.format(val);
    } catch {
      return String(val);
    }
  }
  return String(val);
}

function normalizeOutput(val: DecisionOutputValue | undefined): DecisionOutputObject | null {
  if (val === undefined || val === null) return null;
  if (typeof val === "string") return { text: val };
  return val;
}

function useReducedMotion() {
  const [reduced, setReduced] = useState(
    () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true,
  );
  useEffect(() => {
    const mq = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    if (!mq) return;
    const sync = () => setReduced(mq.matches);
    sync();
    mq.addEventListener("change", sync);
    return () => mq.removeEventListener("change", sync);
  }, []);
  return reduced;
}

export function DecisionTable({
  name,
  version,
  inputs: rawInputs = [],
  outputs: rawOutputs = [],
  rules: rawRules = [],
  hitPolicy = "F",
  request,
  agent,
  history: rawHistory = [],
  onPick,
  onDecide,
  pace = 420,
  labels: labelOverrides,
  className,
  style,
}: DecisionTableProps) {
  const copy = useMemo(
    () => ({
      ...DEFAULT_LABELS,
      ...labelOverrides,
      hitPolicyTitles: { ...DEFAULT_LABELS.hitPolicyTitles, ...labelOverrides?.hitPolicyTitles },
      cellState: { ...DEFAULT_LABELS.cellState, ...labelOverrides?.cellState },
    }),
    [labelOverrides],
  );
  const heading = name ?? copy.defaultName;
  const reduced = useReducedMotion();

  const inputs = useMemo(
    () => (Array.isArray(rawInputs) ? rawInputs.filter((i): i is DecisionInput => Boolean(i && i.id)) : []),
    [rawInputs],
  );
  const outputs = useMemo(
    () => (Array.isArray(rawOutputs) ? rawOutputs.filter((o): o is DecisionOutput => Boolean(o && o.id)) : []),
    [rawOutputs],
  );
  const rules = useMemo(
    () => (Array.isArray(rawRules) ? rawRules.filter((r): r is DecisionRule => Boolean(r && r.id)) : []),
    [rawRules],
  );
  const history = useMemo(
    () => (Array.isArray(rawHistory) ? rawHistory.filter((h): h is DecisionRequest => Boolean(h && h.id)) : []),
    [rawHistory],
  );

  const safePace = typeof pace === "number" && Number.isFinite(pace) ? Math.max(0, pace) : 420;

  const evaluation = useMemo(
    () => evaluateDecisionRules(inputs, rules, request?.values ?? {}, hitPolicy),
    [inputs, rules, request?.values, hitPolicy],
  );

  const checkedCountTotal = useMemo(
    () => evaluation.rows.filter((r) => r.checked).length,
    [evaluation.rows],
  );

  // Progressive row reveal index when a new request.id arrives
  const [revealedCount, setRevealedCount] = useState<number>(() =>
    reduced || safePace === 0 || !request ? checkedCountTotal : 0,
  );
  const [focusedRow, setFocusedRow] = useState<number>(0);
  const [openRuleId, setOpenRuleId] = useState<string | null>(null);

  const rowRefs = useRef<(HTMLTableRowElement | null)[]>([]);
  const onDecideRef = useRef(onDecide);
  onDecideRef.current = onDecide;
  const decidedRequestIdRef = useRef<string | null>(null);
  const seenRequestIdRef = useRef<string | undefined>(request?.id);

  // Start checking when a new request.id arrives; same id does not re-check
  useEffect(() => {
    if (!request) {
      seenRequestIdRef.current = undefined;
      decidedRequestIdRef.current = null;
      setRevealedCount(checkedCountTotal);
      return;
    }
    if (seenRequestIdRef.current !== request.id) {
      seenRequestIdRef.current = request.id;
      decidedRequestIdRef.current = null;
      if (reduced || safePace === 0 || checkedCountTotal === 0) {
        setRevealedCount(checkedCountTotal);
      } else {
        setRevealedCount(0);
      }
    }
  }, [request, reduced, safePace, checkedCountTotal]);

  useEffect(() => {
    if (!request) return;
    if (reduced || safePace === 0) {
      if (revealedCount < checkedCountTotal) {
        setRevealedCount(checkedCountTotal);
        return;
      }
    }
    if (revealedCount >= checkedCountTotal) {
      if (decidedRequestIdRef.current !== request.id) {
        decidedRequestIdRef.current = request.id;
        onDecideRef.current?.(evaluation.matchedRuleIds);
      }
      return;
    }
    const timer = window.setTimeout(() => {
      setRevealedCount((c) => Math.min(checkedCountTotal, c + 1));
    }, safePace);
    return () => window.clearTimeout(timer);
  }, [request, reduced, safePace, revealedCount, checkedCountTotal, evaluation.matchedRuleIds]);

  const isChecking = Boolean(request) && revealedCount < checkedCountTotal && !reduced;

  // Determine which input chip is currently highlighted while checking
  const activeCheckingRowIndex = isChecking ? revealedCount : -1;
  const activeInputIds = useMemo(() => {
    if (activeCheckingRowIndex < 0 || activeCheckingRowIndex >= rules.length) return new Set<string>();
    const r = rules[activeCheckingRowIndex];
    const set = new Set<string>();
    for (const inp of inputs) {
      const cond = r.when?.[inp.id];
      if (cond && cond.trim() !== "-" && cond.trim() !== "") set.add(inp.id);
    }
    return set;
  }, [activeCheckingRowIndex, rules, inputs]);

  const liveAnnouncement = useMemo(() => {
    if (!request || !rules.length) return "";
    if (isChecking) {
      return copy.checkingRule(Math.min(rules.length, revealedCount + 1));
    }
    const matchedNums = evaluation.rows
      .map((r, i) => (r.matched ? i + 1 : -1))
      .filter((n) => n > 0);
    return matchedNums.length ? copy.matchedAnnouncement(matchedNums) : copy.noMatchAnnouncement;
  }, [request, rules.length, isChecking, revealedCount, evaluation.rows, copy]);

  const onRowKeyDown = (e: KeyboardEvent<HTMLTableRowElement>, idx: number) => {
    if (!rules.length) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      const next = Math.min(rules.length - 1, idx + 1);
      setFocusedRow(next);
      rowRefs.current[next]?.focus();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      const prev = Math.max(0, idx - 1);
      setFocusedRow(prev);
      rowRefs.current[prev]?.focus();
    } else if (e.key === "Home") {
      e.preventDefault();
      setFocusedRow(0);
      rowRefs.current[0]?.focus();
    } else if (e.key === "End") {
      e.preventDefault();
      const last = rules.length - 1;
      setFocusedRow(last);
      rowRefs.current[last]?.focus();
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      const targetId = rules[idx].id;
      setOpenRuleId((cur) => (cur === targetId ? null : targetId));
    } else if (e.key === "Escape" && openRuleId) {
      e.preventDefault();
      setOpenRuleId(null);
    }
  };

  const openRuleIndex = openRuleId ? rules.findIndex((r) => r.id === openRuleId) : -1;
  const openRule = openRuleIndex >= 0 ? rules[openRuleIndex] : undefined;
  const openEval = openRuleIndex >= 0 ? evaluation.rows[openRuleIndex] : undefined;

  return (
    <section
      className={["aui-decision-table", className].filter(Boolean).join(" ")}
      style={style}
      aria-label={heading}
      onKeyDown={(e) => {
        if (e.key === "Escape" && openRuleId) {
          e.stopPropagation();
          setOpenRuleId(null);
        }
      }}
    >
      <style href="aui-decision-table" precedence="default">
        {css}
      </style>

      <div className="aui-decision-table-sr" role="status" aria-live="polite">
        {liveAnnouncement}
      </div>

      {/* Header */}
      <header className="aui-decision-table-head">
        <div className="aui-decision-table-title-row">
          <h3 className="aui-decision-table-title">{heading}</h3>
          {version && <span className="aui-decision-table-version">{version}</span>}
        </div>

        <div className="aui-decision-table-head-right">
          {agent && (
            <span className="aui-decision-table-agent" title={agent.name}>
              <AgentPixel id={agent.id} twinkle={isChecking} />
              <span>{agent.name}</span>
            </span>
          )}
          <span
            className="aui-decision-table-policy"
            title={copy.hitPolicyTitles[hitPolicy]}
            aria-label={`Hit policy ${hitPolicy}: ${copy.hitPolicyTitles[hitPolicy]}`}
          >
            {hitPolicy}
          </span>
        </div>
      </header>

      {/* Request Strip */}
      {request && (
        <div className="aui-decision-table-request">
          <div className="aui-decision-table-requester">
            <span className="aui-decision-table-avatar" aria-hidden="true">
              {request.photo ? (
                <img src={request.photo} alt="" />
              ) : (
                <User size={14} />
              )}
            </span>
            <div className="aui-decision-table-req-meta">
              <strong>{request.name}</strong>
              {(request.source || request.detail) && (
                <span>{[request.source, request.detail].filter(Boolean).join(" · ")}</span>
              )}
            </div>
          </div>

          <div className="aui-decision-table-chips">
            {inputs.map((inp) => (
              <span
                key={inp.id}
                className="aui-decision-table-chip"
                data-lit={activeInputIds.has(inp.id) || undefined}
              >
                <span className="aui-decision-table-chip-key">{inp.label}</span>
                <strong className="aui-decision-table-chip-val">
                  {formatInputValue(inp, request.values[inp.id])}
                </strong>
              </span>
            ))}
          </div>
        </div>
      )}

      {/* Rules Table */}
      {rules.length === 0 ? (
        <div className="aui-decision-table-empty">{copy.empty}</div>
      ) : (
        <div className="aui-decision-table-scroll">
          <table className="aui-decision-table-grid">
            <thead>
              <tr>
                <th scope="col" className="aui-decision-table-col-num">
                  #
                </th>
                {inputs.map((inp) => (
                  <th
                    key={inp.id}
                    scope="col"
                    style={inp.width ? { width: `${inp.width * 120}px` } : undefined}
                  >
                    {inp.label}
                  </th>
                ))}
                {outputs.map((out, oIdx) => (
                  <th
                    key={out.id}
                    scope="col"
                    className={oIdx === 0 ? "aui-decision-table-divider" : undefined}
                    style={out.width ? { width: `${out.width * 120}px` } : undefined}
                  >
                    {out.label}
                  </th>
                ))}
                <th scope="col" className="aui-decision-table-col-note">
                  {copy.notesHeader}
                </th>
              </tr>
            </thead>
            <tbody>
              {rules.map((rule, idx) => {
                const evalRow = evaluation.rows[idx];
                const isRowRevealed = !request ? false : idx < revealedCount || reduced;
                const isRowChecking = isChecking && idx === revealedCount;
                const isMatched = isRowRevealed && evalRow?.matched;
                const isFailed = isRowRevealed && evalRow?.checked && !evalRow?.matched;
                const isSelected = openRuleId === rule.id;

                return (
                  <tr
                    key={rule.id}
                    ref={(el) => {
                      rowRefs.current[idx] = el;
                    }}
                    tabIndex={Math.min(focusedRow, rules.length - 1) === idx ? 0 : -1}
                    aria-label={`${copy.rulePrefix} ${idx + 1}${
                      isRowRevealed ? ` — ${isMatched ? copy.matched : copy.notMatched}` : ""
                    }`}
                    data-matched={isMatched || undefined}
                    data-failed={isFailed || undefined}
                    data-checking={isRowChecking || undefined}
                    data-selected={isSelected || undefined}
                    onFocus={() => setFocusedRow(idx)}
                    onKeyDown={(e) => onRowKeyDown(e, idx)}
                    onClick={() => {
                      setFocusedRow(idx);
                      setOpenRuleId((cur) => (cur === rule.id ? null : rule.id));
                    }}
                  >
                    <td className="aui-decision-table-col-num">
                      <span>{idx + 1}</span>
                    </td>

                    {inputs.map((inp) => {
                      const rawCond = rule.when?.[inp.id];
                      let displayCond = rawCond && rawCond.trim() !== "" ? rawCond : "-";
                      if (rawCond && inp.format) {
                        const quoted = /^"(.*)"$/.exec(rawCond.trim());
                        if (quoted) {
                          try { displayCond = inp.format(quoted[1]); } catch { /* keep rawCond */ }
                        }
                      }
                      const cellRes = isRowRevealed ? evalRow?.cells[inp.id] ?? "skipped" : undefined;

                      return (
                        <td key={inp.id} data-result={cellRes}>
                          <div className="aui-decision-table-cell">
                            <code className="aui-decision-table-cond">{displayCond}</code>
                            {cellRes && cellRes !== "skipped" && (
                              <span
                                className="aui-decision-table-mark"
                                data-res={cellRes}
                                aria-label={copy.cellState[cellRes]}
                                title={copy.cellState[cellRes]}
                              >
                                {cellRes === "true" ? (
                                  <Check size={12} aria-hidden="true" />
                                ) : cellRes === "false" ? (
                                  <X size={12} aria-hidden="true" />
                                ) : (
                                  <HelpCircle size={12} aria-hidden="true" />
                                )}
                              </span>
                            )}
                          </div>
                        </td>
                      );
                    })}

                    {outputs.map((out, oIdx) => {
                      const spec = normalizeOutput(rule.then?.[out.id]);
                      return (
                        <td
                          key={out.id}
                          className={oIdx === 0 ? "aui-decision-table-divider" : undefined}
                        >
                          {spec ? (
                            spec.tone ? (
                              <span
                                className="aui-decision-table-out-badge"
                                data-tone={spec.tone}
                                data-pop={isMatched || undefined}
                              >
                                {spec.logo && <span aria-hidden="true">{spec.logo}</span>}
                                <span>{spec.text}</span>
                              </span>
                            ) : (
                              <span className="aui-decision-table-out-text">{spec.text}</span>
                            )
                          ) : (
                            <Minus size={12} aria-hidden="true" className="aui-decision-table-dash" />
                          )}
                        </td>
                      );
                    })}

                    <td className="aui-decision-table-col-note">
                      <span className="aui-decision-table-note-text" title={rule.note}>
                        {rule.note || "—"}
                      </span>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      {/* Rule Detail Card */}
      {openRule && (
        <div
          role="dialog"
          aria-modal="false"
          aria-label={`${copy.rulePrefix} ${openRuleIndex + 1} 상세`}
          className="aui-decision-table-card"
        >
          <div className="aui-decision-table-card-head">
            <div className="aui-decision-table-card-title">
              <strong>
                {copy.rulePrefix} #{openRuleIndex + 1}
              </strong>
              {openEval && request && (
                <span
                  className="aui-decision-table-card-verdict"
                  data-matched={openEval.matched || undefined}
                >
                  {openEval.matched ? copy.matched : copy.notMatched}
                </span>
              )}
            </div>
            <button
              type="button"
              className="aui-decision-table-close"
              aria-label={copy.closeCard}
              onClick={() => setOpenRuleId(null)}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          <ul className="aui-decision-table-card-list">
            {inputs.map((inp) => {
              const cond = openRule.when?.[inp.id]?.trim() || "-";
              const actual = request ? formatInputValue(inp, request.values[inp.id]) : "—";
              const res = request ? evaluateDmnCondition(cond, request.values[inp.id]) : undefined;
              return (
                <li key={inp.id}>
                  <span className="aui-decision-table-card-col">{inp.label}</span>
                  <code>{cond}</code>
                  <span className="aui-decision-table-card-val">요청값: {actual}</span>
                  {res && (
                    <span className="aui-decision-table-card-res" data-res={res}>
                      {copy.cellState[res]}
                    </span>
                  )}
                </li>
              );
            })}
          </ul>

          {openRule.note && <p className="aui-decision-table-card-note">{openRule.note}</p>}
        </div>
      )}

      {/* History Footer (>=44x44px buttons) */}
      {history.length > 0 && (
        <footer className="aui-decision-table-foot" aria-label={copy.historyLabel}>
          <span className="aui-decision-table-foot-label">
            <History size={13} aria-hidden="true" />
            <span>{copy.historyLabel}</span>
          </span>
          <div className="aui-decision-table-history">
            {history.map((item) => {
              const active = request?.id === item.id;
              const initial = Array.from(item.name.trim())[0]?.toUpperCase() ?? "?";
              return (
                <button
                  key={item.id}
                  type="button"
                  className="aui-decision-table-hist-btn"
                  aria-pressed={active}
                  aria-label={`${item.name}${item.detail ? ` (${item.detail})` : ""}`}
                  onClick={() => onPick?.(item.id)}
                >
                  <span className="aui-decision-table-hist-face" aria-hidden="true">
                    {initial}
                  </span>
                  <span className="aui-decision-table-hist-name">{item.name}</span>
                </button>
              );
            })}
          </div>
        </footer>
      )}
    </section>
  );
}

const css = /* css */ `
.aui-decision-table {
  --aui-decision-table-bg: var(--aui-bg-2, #ffffff);
  --aui-decision-table-subtle: var(--aui-bg-1, #f8fafc);
  --aui-decision-table-ink: var(--aui-fg, #182235);
  --aui-decision-table-dim: var(--aui-fg-dim, #465269);
  --aui-decision-table-muted: var(--aui-fg-muted, #64748b);
  --aui-decision-table-faint: var(--aui-fg-faint, #94a3b8);
  --aui-decision-table-line: var(--aui-line, #dbe2ec);
  --aui-decision-table-line-soft: var(--aui-line-soft, #eef2f6);
  --aui-decision-table-blue: var(--aui-accent, #2563eb);
  --aui-decision-table-ok: var(--aui-ok, #15803d);
  --aui-decision-table-ok-bg: rgba(21, 128, 61, 0.11);
  --aui-decision-table-warn: var(--aui-warn, #b45309);
  --aui-decision-table-warn-bg: rgba(180, 83, 9, 0.12);
  --aui-decision-table-bad: var(--aui-err, #dc2626);
  --aui-decision-table-bad-bg: rgba(220, 38, 38, 0.11);
  --aui-decision-table-info: var(--aui-info, #0369a1);
  --aui-decision-table-info-bg: rgba(3, 105, 161, 0.11);
  --aui-decision-table-focus: var(--aui-focus, #2563eb);
  box-sizing: border-box;
  container-type: inline-size;
  width: 100%;
  min-width: 0;
  border: 1px solid var(--aui-decision-table-line);
  border-radius: var(--aui-r-xl, 18px);
  background: var(--aui-decision-table-bg);
  color: var(--aui-decision-table-ink);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgba(15, 23, 42, 0.05));
  font: 13px/1.45 var(--aui-font-sans, "Inter", ui-sans-serif, system-ui, sans-serif);
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-decision-table *, .aui-decision-table *::before, .aui-decision-table *::after {
  box-sizing: border-box;
}
.aui-decision-table-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.aui-decision-table-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  padding: 14px 16px;
  border-bottom: 1px solid var(--aui-decision-table-line-soft);
}
.aui-decision-table-title-row {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.aui-decision-table-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
}
.aui-decision-table-version {
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--aui-decision-table-subtle);
  border: 1px solid var(--aui-decision-table-line);
  color: var(--aui-decision-table-muted);
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-size: 11px;
  font-weight: 600;
}
.aui-decision-table-head-right {
  display: inline-flex;
  align-items: center;
  gap: 10px;
}
.aui-decision-table-agent {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--aui-decision-table-dim);
  font-size: 12px;
  font-weight: 500;
}
.aui-decision-table-agent-mark {
  display: grid;
  grid-template-columns: repeat(5, 2.2px);
  gap: 1.1px;
}
.aui-decision-table-agent-mark > i {
  width: 2.2px;
  height: 2.2px;
  border-radius: 0.6px;
  background: var(--aui-decision-table-blue);
  opacity: 0.14;
}
.aui-decision-table-agent-mark > i[data-on] {
  opacity: 0.92;
}
.aui-decision-table-agent-mark[data-twinkle] > i[data-on] {
  animation: aui-decision-table-twinkle 900ms ease-in-out infinite;
}
.aui-decision-table-policy {
  display: grid;
  place-items: center;
  min-width: 26px;
  height: 24px;
  padding: 0 6px;
  border-radius: 6px;
  border: 1px solid var(--aui-decision-table-line);
  background: var(--aui-decision-table-subtle);
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-size: 11.5px;
  font-weight: 700;
  color: var(--aui-decision-table-ink);
}
.aui-decision-table-request {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px 14px;
  padding: 12px 16px;
  background: var(--aui-decision-table-subtle);
  border-bottom: 1px solid var(--aui-decision-table-line-soft);
}
.aui-decision-table-requester {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.aui-decision-table-avatar {
  flex: none;
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  border-radius: 999px;
  background: var(--aui-decision-table-bg);
  border: 1px solid var(--aui-decision-table-line);
  color: var(--aui-decision-table-dim);
  overflow: hidden;
}
.aui-decision-table-avatar img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}
.aui-decision-table-req-meta {
  display: grid;
  min-width: 0;
}
.aui-decision-table-req-meta strong {
  font-size: 13px;
}
.aui-decision-table-req-meta span {
  color: var(--aui-decision-table-muted);
  font-size: 11.5px;
}
.aui-decision-table-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.aui-decision-table-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 9px;
  border-radius: 8px;
  background: var(--aui-decision-table-bg);
  border: 1px solid var(--aui-decision-table-line);
  font-size: 12px;
  transition: border-color 160ms ease, background-color 160ms ease;
}
.aui-decision-table-chip[data-lit] {
  border-color: var(--aui-decision-table-blue);
  background: color-mix(in srgb, var(--aui-decision-table-blue) 10%, var(--aui-decision-table-bg));
}
.aui-decision-table-chip-key {
  color: var(--aui-decision-table-muted);
}
.aui-decision-table-chip-val {
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-size: 12px;
}
.aui-decision-table-empty {
  padding: 24px 16px;
  text-align: center;
  color: var(--aui-decision-table-muted);
}
.aui-decision-table-scroll {
  width: 100%;
  overflow-x: auto;
  overscroll-behavior-x: contain;
}
.aui-decision-table-grid {
  width: 100%;
  min-width: 480px;
  border-collapse: collapse;
  text-align: left;
}
.aui-decision-table-grid th {
  padding: 9px 12px;
  border-bottom: 1px solid var(--aui-decision-table-line);
  color: var(--aui-decision-table-muted);
  font-size: 11.5px;
  font-weight: 600;
  white-space: nowrap;
}
.aui-decision-table-grid tbody tr {
  height: 46px;
  cursor: pointer;
  outline: none;
  transition: background-color 160ms ease, opacity 180ms ease;
}
.aui-decision-table-grid tbody tr:hover {
  background: var(--aui-decision-table-subtle);
}
.aui-decision-table-grid tbody tr:focus-visible {
  outline: 2px solid var(--aui-decision-table-focus);
  outline-offset: -2px;
}
.aui-decision-table-grid tbody tr[data-checking] {
  background: color-mix(in srgb, var(--aui-decision-table-blue) 7%, transparent);
}
.aui-decision-table-grid tbody tr[data-failed] {
  opacity: 0.62;
}
.aui-decision-table-grid tbody tr[data-matched] {
  background: color-mix(in srgb, var(--aui-decision-table-blue) 9%, transparent);
}
.aui-decision-table-grid td {
  height: 46px;
  padding: 10px 12px;
  border-bottom: 1px solid var(--aui-decision-table-line-soft);
  vertical-align: middle;
}
.aui-decision-table-grid tbody tr:last-child td {
  border-bottom: 0;
}
.aui-decision-table-col-num {
  width: 38px;
  color: var(--aui-decision-table-muted);
  font-variant-numeric: tabular-nums;
  text-align: center;
}
.aui-decision-table-divider {
  border-left: 3px double var(--aui-decision-table-line);
}
.aui-decision-table-cell {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.aui-decision-table-cond {
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-size: 12px;
  color: var(--aui-decision-table-ink);
  white-space: nowrap;
}
.aui-decision-table-mark {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  border-radius: 999px;
}
.aui-decision-table-mark[data-res="true"] {
  color: var(--aui-decision-table-ok);
  background: var(--aui-decision-table-ok-bg);
}
.aui-decision-table-mark[data-res="false"] {
  color: var(--aui-decision-table-bad);
  background: var(--aui-decision-table-bad-bg);
}
.aui-decision-table-mark[data-res="unknown"] {
  color: var(--aui-decision-table-warn);
  background: var(--aui-decision-table-warn-bg);
}
.aui-decision-table-out-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
}
.aui-decision-table-out-badge[data-pop] {
  animation: aui-decision-table-pop 220ms cubic-bezier(0.22, 1, 0.36, 1);
}
.aui-decision-table-out-badge[data-tone="ok"] {
  color: var(--aui-decision-table-ok);
  background: var(--aui-decision-table-ok-bg);
}
.aui-decision-table-out-badge[data-tone="warn"] {
  color: var(--aui-decision-table-warn);
  background: var(--aui-decision-table-warn-bg);
}
.aui-decision-table-out-badge[data-tone="bad"] {
  color: var(--aui-decision-table-bad);
  background: var(--aui-decision-table-bad-bg);
}
.aui-decision-table-out-badge[data-tone="info"] {
  color: var(--aui-decision-table-info);
  background: var(--aui-decision-table-info-bg);
}
.aui-decision-table-out-text {
  font-weight: 500;
}
.aui-decision-table-dash {
  color: var(--aui-decision-table-faint);
}
.aui-decision-table-note-text {
  color: var(--aui-decision-table-muted);
  font-size: 12px;
}
@container (max-width: 799px) {
  .aui-decision-table-col-note {
    display: none;
  }
}
.aui-decision-table-card {
  margin: 12px 16px;
  padding: 12px 14px;
  border: 1px solid var(--aui-decision-table-line);
  border-radius: 14px;
  background: var(--aui-decision-table-subtle);
}
.aui-decision-table-card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.aui-decision-table-card-title {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.aui-decision-table-card-verdict {
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--aui-decision-table-bad);
  background: var(--aui-decision-table-bad-bg);
}
.aui-decision-table-card-verdict[data-matched] {
  color: var(--aui-decision-table-ok);
  background: var(--aui-decision-table-ok-bg);
}
.aui-decision-table-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  min-width: 44px;
  height: 44px;
  min-height: 44px;
  padding: 0;
  border: 1px solid var(--aui-decision-table-line);
  border-radius: 10px;
  background: var(--aui-decision-table-bg);
  color: var(--aui-decision-table-dim);
  cursor: pointer;
  touch-action: manipulation;
}
.aui-decision-table-close:focus-visible,
.aui-decision-table-hist-btn:focus-visible {
  outline: 2px solid var(--aui-decision-table-focus);
  outline-offset: 2px;
}
.aui-decision-table-card-list {
  list-style: none;
  margin: 10px 0 0;
  padding: 0;
  display: grid;
  gap: 6px;
}
.aui-decision-table-card-list li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
  padding: 6px 10px;
  border-radius: 8px;
  background: var(--aui-decision-table-bg);
  font-size: 12px;
}
.aui-decision-table-card-col {
  font-weight: 600;
}
.aui-decision-table-card-val {
  color: var(--aui-decision-table-muted);
}
.aui-decision-table-card-res {
  margin-left: auto;
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-weight: 600;
}
.aui-decision-table-card-res[data-res="true"] { color: var(--aui-decision-table-ok); }
.aui-decision-table-card-res[data-res="false"] { color: var(--aui-decision-table-bad); }
.aui-decision-table-card-res[data-res="unknown"] { color: var(--aui-decision-table-warn); }
.aui-decision-table-card-note {
  margin: 8px 0 0;
  color: var(--aui-decision-table-dim);
  font-size: 12px;
}
.aui-decision-table-foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  padding: 10px 16px;
  border-top: 1px solid var(--aui-decision-table-line-soft);
}
.aui-decision-table-foot-label {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--aui-decision-table-muted);
  font-size: 12px;
}
.aui-decision-table-history {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.aui-decision-table-hist-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-width: 44px;
  min-height: 44px;
  padding: 0 11px 0 8px;
  border: 1px solid var(--aui-decision-table-line);
  border-radius: 11px;
  background: var(--aui-decision-table-subtle);
  color: var(--aui-decision-table-ink);
  font: 500 12px/1.2 inherit;
  cursor: pointer;
  touch-action: manipulation;
}
.aui-decision-table-hist-btn[aria-pressed="true"] {
  border-color: var(--aui-decision-table-blue);
  background: color-mix(in srgb, var(--aui-decision-table-blue) 10%, var(--aui-decision-table-bg));
}
.aui-decision-table-hist-face {
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border-radius: 999px;
  background: var(--aui-decision-table-bg);
  border: 1px solid var(--aui-decision-table-line);
  font-size: 11px;
  font-weight: 700;
}
.aui-decision-table-hist-name {
  max-width: 110px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
@keyframes aui-decision-table-pop {
  from { transform: scale(0.92); opacity: 0.5; }
  to { transform: scale(1); opacity: 1; }
}
@keyframes aui-decision-table-twinkle {
  0%, 100% { opacity: 0.95; }
  50% { opacity: 0.25; }
}
@media (prefers-reduced-motion: reduce) {
  .aui-decision-table *, .aui-decision-table *::before, .aui-decision-table *::after {
    animation: none !important;
    transition: none !important;
  }
}
:where(.dark, [data-theme="dark"]) .aui-decision-table {
  --aui-decision-table-bg: var(--aui-bg-2, #191e29);
  --aui-decision-table-subtle: var(--aui-bg-1, #222936);
  --aui-decision-table-ink: var(--aui-fg, #f2f5fa);
  --aui-decision-table-dim: var(--aui-fg-dim, #c4cddd);
  --aui-decision-table-muted: var(--aui-fg-muted, #9aa8bd);
  --aui-decision-table-faint: var(--aui-fg-faint, #738198);
  --aui-decision-table-line: var(--aui-line, #333d50);
  --aui-decision-table-line-soft: var(--aui-line-soft, #283141);
  --aui-decision-table-blue: var(--aui-accent, #7da8ff);
  --aui-decision-table-ok: var(--aui-ok, #62d697);
  --aui-decision-table-ok-bg: rgba(98, 214, 151, 0.14);
  --aui-decision-table-warn: var(--aui-warn, #f59e0b);
  --aui-decision-table-warn-bg: rgba(245, 158, 11, 0.16);
  --aui-decision-table-bad: var(--aui-err, #f77987);
  --aui-decision-table-bad-bg: rgba(247, 121, 135, 0.15);
  --aui-decision-table-info: var(--aui-info, #6dc6ed);
  --aui-decision-table-info-bg: rgba(109, 198, 237, 0.15);
  --aui-decision-table-focus: var(--aui-focus, #9692ff);
  box-shadow: none;
}
`;

const DEMO_INPUTS: DecisionInput[] = [
  { id: "amount", label: "금액", type: "number", format: (v) => `$${v}` },
  { id: "tier", label: "등급", type: "string" },
  { id: "days", label: "경과일", type: "number", format: (v) => `${v}일` },
];

const DEMO_OUTPUTS: DecisionOutput[] = [
  { id: "decision", label: "판정" },
  { id: "lane", label: "처리 레인" },
];

const DEMO_RULES: DecisionRule[] = [
  {
    id: "r1",
    when: { amount: "> 500" },
    then: {
      decision: { text: "수동 검토", tone: "warn", logo: <ShieldAlert size={12} /> },
      lane: "재무 승인 큐",
    },
    note: "고액 환불은 담당자 승인 필수",
  },
  {
    id: "r2",
    when: { amount: "[50..500]", tier: '"Gold", "Platinum"', days: "<= 60" },
    then: {
      decision: { text: "즉시 승인", tone: "ok", logo: <Sparkles size={12} /> },
      lane: "자동 환불 봇",
    },
    note: "우수 등급 60일 이내 자동 처리",
  },
  {
    id: "r3",
    when: { amount: "< 50", tier: 'not("Trial")', days: "<= 30" },
    then: {
      decision: { text: "소액 승인", tone: "info" },
      lane: "자동 환불 봇",
    },
    note: "체험 계정을 제외한 소액 건",
  },
  {
    id: "r4",
    when: {},
    then: {
      decision: { text: "거절", tone: "bad" },
      lane: "정책 안내 발송",
    },
    note: "기본 폴백 규칙 (Catch-all)",
  },
];

const DEMO_REQUESTS: DecisionRequest[] = [
  {
    id: "req-gold",
    name: "김서연",
    source: "Discord #billing",
    detail: "주문 #8841",
    values: { amount: 180, tier: "Gold", days: 24 },
  },
  {
    id: "req-high",
    name: "박준호",
    source: "API Webhook",
    detail: "주문 #8902",
    values: { amount: 920, tier: "Platinum", days: 12 },
  },
  {
    id: "req-reject",
    name: "이민수",
    source: "Support Portal",
    detail: "주문 #7104",
    values: { amount: 120, tier: "Trial", days: 75 },
  },
];

export function DecisionTableDemo({
  variant,
  state,
}: {
  variant?: string;
  state?: string;
}) {
  const mode = state ?? variant ?? "default";
  const [selectedReqId, setSelectedReqId] = useState<string>(
    mode === "error" ? "req-reject" : DEMO_REQUESTS[0].id,
  );

  if (mode === "empty") {
    return <DecisionTable key="empty" name="빈 결정표" inputs={[]} outputs={[]} rules={[]} />;
  }

  if (mode === "long") {
    const longRequest: DecisionRequest = {
      id: "req-long",
      name: "장문식별자검증담당_agentdesk_policy_audit_requester",
      source: "channel/agentdesk_enterprise_refund_escalation_queue",
      detail: "correlation_20261201_long_token",
      values: { amount: 640, tier: "Enterprise_Custom_Long_Tier", days: 14 },
    };
    return (
      <DecisionTable
        key="long"
        name="환불 정책 감사 결정표 · 장문 데이터 검증"
        version="v3.2"
        hitPolicy="C"
        inputs={DEMO_INPUTS}
        outputs={DEMO_OUTPUTS}
        rules={DEMO_RULES}
        request={longRequest}
        agent={{ id: "policy-auditor", name: "정책 감사 에이전트" }}
        pace={0}
      />
    );
  }

  const activeRequest =
    DEMO_REQUESTS.find((r) => r.id === selectedReqId) ?? DEMO_REQUESTS[0];

  return (
    <DecisionTable
      key={mode}
      name="환불 자동 판정 결정표"
      version="v3"
      hitPolicy="F"
      inputs={DEMO_INPUTS}
      outputs={DEMO_OUTPUTS}
      rules={DEMO_RULES}
      request={activeRequest}
      agent={{ id: "dmn-judge", name: "규칙 판정 에이전트" }}
      history={DEMO_REQUESTS}
      onPick={setSelectedReqId}
      pace={mode === "interactive" ? 260 : 420}
    />
  );
}
