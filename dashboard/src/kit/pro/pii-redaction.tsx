"use client";
// Clean-room implementation from the public pii-redaction specification and reference screenshots.
// No external Pro source, bundle, or original personal sample copy is used.

import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  AtSign,
  CreditCard,
  Loader2,
  Phone,
  RotateCcw,
  ScanText,
  Send,
  ShieldAlert,
  ShieldCheck,
  Square,
  User,
} from "lucide-react";

export type PiiType = "name" | "email" | "phone" | "card";

export type PiiRedactionPhase =
  | "idle"
  | "scanning"
  | "redacted"
  | "sending"
  | "thinking"
  | "streaming"
  | "restoring"
  | "done"
  | "error";

export interface PiiMatch {
  type: PiiType;
  start: number;
  end: number;
}

export interface PiiEntity extends PiiMatch {
  value: string;
  token: string;
}

export interface PiiRedactionProps {
  defaultMessage?: string;
  editable?: boolean;
  names?: string[];
  detect?: (text: string, signal: AbortSignal) => PiiMatch[] | Promise<PiiMatch[]>;
  send?: (prompt: string, signal: AbortSignal) => Promise<string>;
  model?: { name: string; mark?: ReactNode };
  autoPlay?: boolean;
  showOriginal?: boolean;
  defaultShowOriginal?: boolean;
  onShowOriginalChange?: (show: boolean) => void;
  onRedact?: (result: { prompt: string; entities: PiiEntity[] }) => void;
  onReply?: (reply: { raw: string; restored: string }) => void;
  onPhaseChange?: (phase: PiiRedactionPhase) => void;
  loading?: boolean;
  className?: string;
  style?: CSSProperties;
}

export const piiSampleMessage =
  "Hi, this is Hana Seo from Harbor Ops. I was charged twice for my October 24 lane run on card 4539 1488 0343 6467. Could you refund the duplicate $48.00 to hana@harbor.ops or +82 10 3948 7120?";

function passesLuhn(digits: string): boolean {
  if (digits.length < 13 || digits.length > 19) return false;
  let sum = 0;
  let doubleIt = false;
  for (let i = digits.length - 1; i >= 0; i -= 1) {
    let d = Number(digits[i]);
    if (doubleIt) {
      d *= 2;
      if (d > 9) d -= 9;
    }
    sum += d;
    doubleIt = !doubleIt;
  }
  return sum % 10 === 0;
}

export function detectPii(text: string, options?: { names?: string[] }): PiiMatch[] {
  const candidates: PiiMatch[] = [];
  const knownNames = options?.names ?? ["Hana Seo", "Jiwon Namgung", "Minjun Park"];

  for (const nm of knownNames) {
    if (!nm.trim()) continue;
    const escaped = nm.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const re = new RegExp(`\\b${escaped}\\b`, "gi");
    let m: RegExpExecArray | null;
    while ((m = re.exec(text)) !== null) {
      candidates.push({ type: "name", start: m.index, end: m.index + m[0].length });
    }
  }

  const introRe = /\b(?:this is|I'm|I am|my name is)\s+([A-Z][a-z]+(?:\s+[A-Z][a-z]+){1,2})/g;
  let im: RegExpExecArray | null;
  while ((im = introRe.exec(text)) !== null) {
    const val = im[1];
    const start = im.index + im[0].lastIndexOf(val);
    candidates.push({ type: "name", start, end: start + val.length });
  }

  const emailRe = /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g;
  let em: RegExpExecArray | null;
  while ((em = emailRe.exec(text)) !== null) {
    candidates.push({ type: "email", start: em.index, end: em.index + em[0].length });
  }

  const cardRe = /\b(?:\d[ -]*?){13,19}\b/g;
  let cm: RegExpExecArray | null;
  while ((cm = cardRe.exec(text)) !== null) {
    const raw = cm[0].trim();
    const digits = raw.replace(/\D/g, "");
    if (passesLuhn(digits)) {
      const offset = cm[0].indexOf(raw);
      candidates.push({
        type: "card",
        start: cm.index + offset,
        end: cm.index + offset + raw.length,
      });
    }
  }

  const phoneRe = /(?:\+\d{1,3}[\s.-]?)?(?:\(?\d{2,4}\)?[\s.-]?)?\d{3,4}[\s.-]?\d{4}\b/g;
  let pm: RegExpExecArray | null;
  while ((pm = phoneRe.exec(text)) !== null) {
    const raw = pm[0].trim();
    const digits = raw.replace(/\D/g, "");
    if (digits.length >= 7 && digits.length <= 15 && !passesLuhn(digits)) {
      const offset = pm[0].indexOf(raw);
      candidates.push({
        type: "phone",
        start: pm.index + offset,
        end: pm.index + offset + raw.length,
      });
    }
  }

  candidates.sort((a, b) => a.start - b.start || b.end - a.end);
  const nonOverlapping: PiiMatch[] = [];
  let cursor = 0;
  for (const span of candidates) {
    if (span.start >= cursor && span.end > span.start) {
      nonOverlapping.push(span);
      cursor = span.end;
    }
  }
  return nonOverlapping;
}

export function redactPii(
  text: string,
  matches: PiiMatch[]
): { prompt: string; entities: PiiEntity[] } {
  const sorted = [...matches].sort((a, b) => a.start - b.start);
  const counters: Record<PiiType, number> = { name: 0, email: 0, phone: 0, card: 0 };
  const tokenByKey = new Map<string, string>();
  const entities: PiiEntity[] = [];
  let out = "";
  let cursor = 0;

  for (const m of sorted) {
    if (m.start < cursor || m.end > text.length) continue;
    const value = text.slice(m.start, m.end);
    const key = `${m.type}:${value.toLowerCase()}`;
    let token = tokenByKey.get(key);
    if (!token) {
      counters[m.type] += 1;
      token = `[${m.type.toUpperCase()}_${counters[m.type]}]`;
      tokenByKey.set(key, token);
    }
    out += text.slice(cursor, m.start) + token;
    cursor = m.end;
    entities.push({ ...m, value, token });
  }
  out += text.slice(cursor);
  return { prompt: out, entities };
}

export function restorePii(reply: string, entities: PiiEntity[]): string {
  let restored = reply;
  const unique = new Map<string, string>();
  for (const ent of entities) {
    if (!unique.has(ent.token)) unique.set(ent.token, ent.value);
  }
  for (const [token, value] of unique) {
    restored = restored.split(token).join(value);
  }
  return restored;
}

function SparkMark() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <g stroke="#d97757" strokeWidth="1.5" strokeLinecap="round">
        <line x1="8" y1="1.5" x2="8" y2="14.5" />
        <line x1="1.5" y1="8" x2="14.5" y2="8" />
        <line x1="3.4" y1="3.4" x2="12.6" y2="12.6" />
        <line x1="12.6" y1="3.4" x2="3.4" y2="12.6" />
      </g>
    </svg>
  );
}

const STYLES = `
.aui-pii-redaction-root {
  --aui-pii-bg: #ffffff;
  --aui-pii-fg: #171717;
  --aui-pii-muted: #6e6e6e;
  --aui-pii-faint: #8f8f8f;
  --aui-pii-border: #e6e6e6;
  --aui-pii-divider: #f1f1f1;
  --aui-pii-well: #f6f6f6;
  --aui-pii-switch-off: #eaeaea;
  --aui-pii-switch-on: #171717;
  --aui-pii-switch-thumb: #ffffff;
  --aui-pii-btn-bg: #2f2f2f;
  --aui-pii-btn-fg: #ffffff;
  --aui-pii-token-bg: #e9e9ec;
  --aui-pii-name-tint: rgba(124, 58, 237, 0.14);
  --aui-pii-email-tint: rgba(2, 132, 199, 0.14);
  --aui-pii-phone-tint: rgba(16, 152, 104, 0.15);
  --aui-pii-card-tint: rgba(217, 119, 6, 0.16);
  --aui-pii-focus: rgba(0, 96, 226, 0.75);
  box-sizing: border-box;
  width: 100%;
  max-width: 640px;
  border: 1px solid var(--aui-pii-border);
  border-radius: 20px;
  background: var(--aui-pii-bg);
  color: var(--aui-pii-fg);
  font-family: var(--aui-font-sans, Inter, ui-sans-serif, system-ui, -apple-system, sans-serif);
  font-size: 13.5px;
  line-height: 20px;
  container-type: inline-size;
  container-name: aui-pii;
  word-break: keep-all;
}
:where(.dark, [data-theme="dark"]) .aui-pii-redaction-root {
  --aui-pii-bg: #181818;
  --aui-pii-fg: #ededed;
  --aui-pii-muted: #9a9a9a;
  --aui-pii-faint: #7c7c7c;
  --aui-pii-border: #262626;
  --aui-pii-divider: #222222;
  --aui-pii-well: #202020;
  --aui-pii-switch-off: #2a2a2a;
  --aui-pii-switch-on: #ededed;
  --aui-pii-switch-thumb: #181818;
  --aui-pii-btn-bg: #d4d4d4;
  --aui-pii-btn-fg: #171717;
  --aui-pii-token-bg: #2c2c30;
  --aui-pii-name-tint: rgba(167, 139, 250, 0.22);
  --aui-pii-email-tint: rgba(56, 189, 248, 0.22);
  --aui-pii-phone-tint: rgba(52, 211, 153, 0.22);
  --aui-pii-card-tint: rgba(251, 191, 36, 0.22);
  --aui-pii-focus: rgba(92, 154, 255, 0.85);
}
:where(.aui-pii-redaction-root) button,
:where(.aui-pii-redaction-root) textarea {
  appearance: none;
  margin: 0;
  border: 0;
  background: none;
  color: inherit;
  font: inherit;
}
.aui-pii-redaction-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}
.aui-pii-redaction-body {
  padding: 20px 20px 16px;
}
.aui-pii-redaction-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 22px;
}
.aui-pii-redaction-section-title {
  color: var(--aui-pii-muted);
  font-size: 13px;
  font-weight: 500;
  line-height: 18px;
}
.aui-pii-redaction-switch-wrap {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--aui-pii-muted);
  font-size: 13px;
  cursor: pointer;
  user-select: none;
}
.aui-pii-redaction-switch-wrap[data-disabled="true"] {
  opacity: 0.65;
  cursor: default;
}
.aui-pii-redaction-switch {
  position: relative;
  display: inline-flex;
  align-items: center;
  width: 36px;
  height: 20px;
  padding: 2px;
  border-radius: 999px;
  background: var(--aui-pii-switch-off);
  cursor: pointer;
  transition: background-color 150ms ease;
}
.aui-pii-redaction-switch::before {
  content: "";
  position: absolute;
  inset: -12px -6px;
}
.aui-pii-redaction-switch[aria-checked="true"] {
  background: var(--aui-pii-switch-on);
}
.aui-pii-redaction-switch:disabled {
  cursor: default;
}
.aui-pii-redaction-switch:focus-visible {
  outline: 2px solid var(--aui-pii-focus);
  outline-offset: 2px;
}
.aui-pii-redaction-switch-thumb {
  width: 16px;
  height: 16px;
  border-radius: 50%;
  background: #ffffff;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.16);
  transition: transform 160ms cubic-bezier(0.22, 1, 0.36, 1);
}
:where(.dark, [data-theme="dark"]) .aui-pii-redaction-switch:not([aria-checked="true"]) .aui-pii-redaction-switch-thumb {
  background: #8a8a8a;
}
:where(.dark, [data-theme="dark"]) .aui-pii-redaction-switch[aria-checked="true"] .aui-pii-redaction-switch-thumb {
  background: #181818;
}
.aui-pii-redaction-switch[aria-checked="true"] .aui-pii-redaction-switch-thumb {
  transform: translateX(16px);
}
.aui-pii-redaction-well {
  position: relative;
  display: grid;
  margin-top: 11px;
  min-height: 90px;
  border-radius: 12px;
  background: var(--aui-pii-well);
}
.aui-pii-redaction-textarea,
.aui-pii-redaction-layer {
  grid-area: 1 / 1;
  box-sizing: border-box;
  width: 100%;
  min-height: 90px;
  padding: 13px 15px;
  font-size: 13.5px;
  line-height: 21px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.aui-pii-redaction-textarea {
  resize: none;
  color: var(--aui-pii-fg);
}
.aui-pii-redaction-textarea:focus {
  outline: 2px solid var(--aui-pii-focus);
  outline-offset: -2px;
  border-radius: 12px;
}
.aui-pii-redaction-mark {
  border-radius: 4px;
  padding: 1px 4px;
  color: inherit;
}
.aui-pii-redaction-mark[data-type="name"] { background: var(--aui-pii-name-tint); }
.aui-pii-redaction-mark[data-type="email"] { background: var(--aui-pii-email-tint); }
.aui-pii-redaction-mark[data-type="phone"] { background: var(--aui-pii-phone-tint); }
.aui-pii-redaction-mark[data-type="card"] { background: var(--aui-pii-card-tint); }
.aui-pii-redaction-token {
  display: inline-block;
  padding: 0 5px;
  border-radius: 5px;
  background: var(--aui-pii-token-bg);
  font-family: var(--aui-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 12px;
  font-weight: 500;
}
.aui-pii-redaction-entities {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 12px;
  margin: 14px 0 0;
  padding: 0;
  list-style: none;
}
.aui-pii-redaction-entity {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.aui-pii-redaction-entity-btn {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  width: 100%;
  padding: 2px 4px;
  margin: -2px -4px;
  border-radius: 7px;
  text-align: left;
  cursor: pointer;
}
.aui-pii-redaction-entity-btn::before {
  content: "";
  position: absolute;
  inset: -6px 0;
}
.aui-pii-redaction-entity-btn:focus-visible {
  outline: 2px solid var(--aui-pii-focus);
}
.aui-pii-redaction-entity-top {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--aui-pii-muted);
  font-size: 12.5px;
  font-weight: 500;
  line-height: 17px;
}
.aui-pii-redaction-entity-val {
  padding-left: 19px;
  color: var(--aui-pii-faint);
  font-size: 11.5px;
  line-height: 16px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-pii-redaction-entity-val[data-active="true"] {
  color: var(--aui-pii-fg);
  font-family: var(--aui-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
}
.aui-pii-redaction-flow {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 16px;
  color: var(--aui-pii-muted);
  font-size: 12.5px;
  line-height: 18px;
}
.aui-pii-redaction-node {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  white-space: nowrap;
}
.aui-pii-redaction-node[data-active="true"] {
  color: var(--aui-pii-fg);
  font-weight: 500;
}
.aui-pii-redaction-rail {
  position: relative;
  flex: 1;
  height: 1px;
  min-width: 18px;
  background: var(--aui-pii-divider);
  overflow: hidden;
}
.aui-pii-redaction-rail[data-travel="true"]::after {
  content: "";
  position: absolute;
  top: -2px;
  left: 0;
  width: 18px;
  height: 5px;
  border-radius: 999px;
  background: var(--aui-pii-fg);
  animation: aui-pii-redaction-hop 460ms ease-in-out infinite;
}
@keyframes aui-pii-redaction-hop {
  from { transform: translateX(-18px); }
  to { transform: translateX(180px); }
}
.aui-pii-redaction-reply-wrap {
  margin-top: 18px;
}
.aui-pii-redaction-reply-head {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  color: var(--aui-pii-muted);
  font-size: 12.5px;
  font-weight: 500;
  line-height: 18px;
}
.aui-pii-redaction-reply-box {
  box-sizing: border-box;
  margin-top: 10px;
  min-height: 112px;
  padding: 13px 15px;
  border-radius: 12px;
  background: var(--aui-pii-well);
  font-size: 13.5px;
  line-height: 21px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.aui-pii-redaction-reply-placeholder {
  margin: 0;
  color: var(--aui-pii-faint);
}
.aui-pii-redaction-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 64px;
  padding: 0 20px;
  border-top: 1px solid var(--aui-pii-divider);
}
.aui-pii-redaction-status {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  color: var(--aui-pii-muted);
  font-size: 12.5px;
  line-height: 18px;
}
.aui-pii-redaction-actions {
  display: inline-flex;
  align-items: center;
  gap: 10px;
}
.aui-pii-redaction-reset {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-width: 56px;
  height: 34px;
  padding: 0 11px;
  border-radius: 999px;
  color: var(--aui-pii-muted);
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
}
.aui-pii-redaction-reset::before {
  content: "";
  position: absolute;
  inset: -8px 0;
}
.aui-pii-redaction-reset:hover {
  color: var(--aui-pii-fg);
}
.aui-pii-redaction-primary {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 7px;
  min-width: 84px;
  height: 34px;
  padding: 0 15px;
  border-radius: 999px;
  background: var(--aui-pii-btn-bg);
  color: var(--aui-pii-btn-fg);
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
  transition: opacity 120ms ease;
}
.aui-pii-redaction-primary::before {
  content: "";
  position: absolute;
  inset: -8px 0;
}
.aui-pii-redaction-primary:focus-visible,
.aui-pii-redaction-reset:focus-visible {
  outline: 2px solid var(--aui-pii-focus);
  outline-offset: 2px;
}
.aui-pii-redaction-spin {
  animation: aui-pii-redaction-rotate 800ms linear infinite;
}
@keyframes aui-pii-redaction-rotate {
  to { transform: rotate(360deg); }
}
@container aui-pii (max-width: 520px) {
  .aui-pii-redaction-entities {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    row-gap: 12px;
  }
  .aui-pii-redaction-you-label {
    display: none;
  }
}
@media (max-width: 460px) {
  .aui-pii-redaction-root {
    border: 0;
    border-radius: 0;
    background: transparent;
  }
  .aui-pii-redaction-body {
    padding: 4px 0 14px;
  }
  .aui-pii-redaction-footer {
    border-top: 0;
    padding: 4px 0 0;
    min-height: 48px;
  }
}
@media (pointer: coarse) {
  .aui-pii-redaction-textarea {
    font-size: 16px !important;
    line-height: 22px;
  }
}
@media (prefers-reduced-motion: reduce) {
  .aui-pii-redaction-switch,
  .aui-pii-redaction-switch-thumb,
  .aui-pii-redaction-rail::after,
  .aui-pii-redaction-spin {
    transition: none !important;
    animation: none !important;
  }
}
`;

const TYPE_META: { type: PiiType; label: string; Icon: typeof User }[] = [
  { type: "name", label: "Name", Icon: User },
  { type: "email", label: "Email", Icon: AtSign },
  { type: "phone", label: "Phone", Icon: Phone },
  { type: "card", label: "Card", Icon: CreditCard },
];

export function PiiRedaction({
  defaultMessage = piiSampleMessage,
  editable = true,
  names = ["Hana Seo", "Jiwon Namgung", "Minjun Park"],
  detect,
  send,
  model = { name: "Claude Sonnet 5.5" },
  autoPlay = false,
  showOriginal: controlledShowOriginal,
  defaultShowOriginal = false,
  onShowOriginalChange,
  onRedact,
  onReply,
  onPhaseChange,
  loading = false,
  className = "",
  style,
}: PiiRedactionProps) {
  const uid = useId().replace(/:/g, "");
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const primaryBtnRef = useRef<HTMLButtonElement | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  const [message, setMessage] = useState<string>(defaultMessage);
  const [phase, setPhase] = useState<PiiRedactionPhase>("idle");
  const [rawMatches, setRawMatches] = useState<PiiMatch[]>([]);
  const [disabledTypes, setDisabledTypes] = useState<Record<PiiType, boolean>>({
    name: false,
    email: false,
    phone: false,
    card: false,
  });
  const [revealedCount, setRevealedCount] = useState<number>(0);
  const [rawReply, setRawReply] = useState<string>("");
  const [streamedReply, setStreamedReply] = useState<string>("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [uncontrolledShowOrig, setUncontrolledShowOrig] = useState<boolean>(defaultShowOriginal);

  const showOriginal =
    controlledShowOriginal !== undefined ? controlledShowOriginal : uncontrolledShowOrig;

  const updatePhase = (next: PiiRedactionPhase) => {
    setPhase(next);
    onPhaseChange?.(next);
  };

  useEffect(() => {
    setMessage(defaultMessage);
  }, [defaultMessage]);

  useEffect(() => {
    return () => abortRef.current?.abort();
  }, []);

  const activeMatches = useMemo(
    () => rawMatches.filter((m) => !disabledTypes[m.type]),
    [rawMatches, disabledTypes]
  );

  const redaction = useMemo(
    () => redactPii(message, activeMatches),
    [message, activeMatches]
  );

  const fullRedaction = useMemo(() => redactPii(message, rawMatches), [message, rawMatches]);

  const restoredReply = useMemo(
    () => restorePii(rawReply, redaction.entities),
    [rawReply, redaction.entities]
  );

  const setShowOrig = (val: boolean) => {
    if (controlledShowOriginal === undefined) setUncontrolledShowOrig(val);
    onShowOriginalChange?.(val);
  };

  const stopFlow = () => {
    abortRef.current?.abort();
    abortRef.current = null;
    if (phase === "scanning") {
      updatePhase("idle");
    } else {
      updatePhase("redacted");
    }
  };

  const runScan = async () => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setErrorMsg(null);
    setRawReply("");
    setStreamedReply("");
    updatePhase("scanning");

    try {
      const found = detect
        ? await detect(message, ctrl.signal)
        : detectPii(message, { names });
      if (ctrl.signal.aborted) return;
      setRawMatches(found);
      setDisabledTypes({ name: false, email: false, phone: false, card: false });

      const reduced =
        typeof window !== "undefined" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;

      if (!reduced && found.length > 0) {
        for (let i = 1; i <= found.length; i += 1) {
          setRevealedCount(i);
          await new Promise((r) => setTimeout(r, 110));
          if (ctrl.signal.aborted) return;
        }
      } else {
        setRevealedCount(found.length);
      }

      const result = redactPii(message, found);
      onRedact?.(result);
      updatePhase("redacted");
    } catch (err) {
      if (ctrl.signal.aborted) return;
      setErrorMsg(err instanceof Error ? err.message : "Scan failed");
      updatePhase("error");
    }
  };

  const runSend = async () => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setErrorMsg(null);
    updatePhase("sending");

    const buildSimulatedReply = (entities: PiiEntity[]) => {
      const nameTok = entities.find((e) => e.type === "name")?.token ?? "there";
      const cardTok = entities.find((e) => e.type === "card")?.token ?? "your card";
      const emailTok = entities.find((e) => e.type === "email")?.token ?? "your email";
      const phoneTok = entities.find((e) => e.type === "phone")?.token ?? "your phone";
      return `Hi ${nameTok} — I verified the duplicate $48.00 charge on ${cardTok} and queued a full refund. Confirmation goes to ${emailTok}, with SMS fallback to ${phoneTok}.`;
    };

    try {
      const reduced =
        typeof window !== "undefined" &&
        window.matchMedia("(prefers-reduced-motion: reduce)").matches;

      if (!reduced) {
        await new Promise((r) => setTimeout(r, 260));
        if (ctrl.signal.aborted) return;
      }
      updatePhase("thinking");

      const replyRaw = send
        ? await send(redaction.prompt, ctrl.signal)
        : await new Promise<string>((resolve) =>
            setTimeout(() => resolve(buildSimulatedReply(redaction.entities)), reduced ? 0 : 280)
          );
      if (ctrl.signal.aborted) return;
      setRawReply(replyRaw);

      if (!reduced) {
        updatePhase("streaming");
        const words = replyRaw.split(" ");
        for (let i = 4; i < words.length; i += 4) {
          setStreamedReply(words.slice(0, i).join(" "));
          await new Promise((r) => setTimeout(r, 34));
          if (ctrl.signal.aborted) return;
        }
        setStreamedReply(replyRaw);
        updatePhase("restoring");
        await new Promise((r) => setTimeout(r, 180));
        if (ctrl.signal.aborted) return;
      }

      const finalRestored = restorePii(replyRaw, redaction.entities);
      onReply?.({ raw: replyRaw, restored: finalRestored });
      updatePhase("done");
    } catch (err) {
      if (ctrl.signal.aborted) return;
      setErrorMsg(err instanceof Error ? err.message : "Failed to reach model");
      updatePhase("error");
    }
  };

  useEffect(() => {
    if (!autoPlay) return;
    if (
      typeof window !== "undefined" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
    ) {
      return;
    }
    const timer = setTimeout(() => {
      void runScan();
    }, 600);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoPlay]);

  const handleReset = () => {
    abortRef.current?.abort();
    setRawMatches([]);
    setRevealedCount(0);
    setRawReply("");
    setStreamedReply("");
    setErrorMsg(null);
    setShowOrig(false);
    updatePhase("idle");
    requestAnimationFrame(() => textareaRef.current?.focus());
  };

  const handlePrimaryClick = () => {
    if (phase === "idle") {
      void runScan();
    } else if (
      phase === "scanning" ||
      phase === "sending" ||
      phase === "thinking" ||
      phase === "streaming" ||
      phase === "restoring"
    ) {
      stopFlow();
    } else if (phase === "redacted") {
      void runSend();
    } else if (phase === "done") {
      void runScan();
    } else if (phase === "error") {
      void runScan();
    }
  };

  const handleTextareaKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      void runScan();
      primaryBtnRef.current?.focus();
    }
  };

  const hasSafePrompt =
    phase === "redacted" ||
    phase === "sending" ||
    phase === "thinking" ||
    phase === "streaming" ||
    phase === "restoring" ||
    phase === "done";

  const highlightedMessageNodes = useMemo(() => {
    const spans = phase === "scanning" ? rawMatches.slice(0, revealedCount) : activeMatches;
    if (!spans.length) return message;
    const nodes: ReactNode[] = [];
    let cursor = 0;
    spans.forEach((m, i) => {
      if (m.start > cursor) nodes.push(message.slice(cursor, m.start));
      const ent = fullRedaction.entities.find((e) => e.start === m.start && e.end === m.end);
      nodes.push(
        <mark
          key={`${m.type}-${m.start}-${i}`}
          data-type={m.type}
          aria-label={ent ? `${m.type}, redacted as ${ent.token}` : m.type}
          className="aui-pii-redaction-mark"
        >
          {message.slice(m.start, m.end)}
        </mark>
      );
      cursor = m.end;
    });
    if (cursor < message.length) nodes.push(message.slice(cursor));
    return nodes;
  }, [message, phase, rawMatches, revealedCount, activeMatches, fullRedaction.entities]);

  const safePromptNodes = useMemo(() => {
    const parts = redaction.prompt.split(/(\[(?:NAME|EMAIL|PHONE|CARD)_\d+\])/g);
    return parts.map((part, idx) =>
      /^\[(?:NAME|EMAIL|PHONE|CARD)_\d+\]$/.test(part) ? (
        <span key={idx} className="aui-pii-redaction-token">
          {part}
        </span>
      ) : (
        part
      )
    );
  }, [redaction.prompt]);

  const isBusy =
    phase === "scanning" ||
    phase === "sending" ||
    phase === "thinking" ||
    phase === "streaming" ||
    phase === "restoring";

  const statusText = useMemo(() => {
    if (loading) return "Loading guardrail…";
    if (phase === "idle") return "Ready to scan";
    if (phase === "scanning") return "Scanning for personal data…";
    if (phase === "redacted") return `${redaction.entities.length} items redacted`;
    if (phase === "sending") return "Sending safe prompt…";
    if (phase === "thinking") return `${model.name} is thinking…`;
    if (phase === "streaming") return "Streaming safe reply…";
    if (phase === "restoring") return "Restoring original details…";
    if (phase === "done") return send ? "Reply restored" : "Reply restored · Simulated";
    return errorMsg ?? "Guardrail check failed";
  }, [loading, phase, redaction.entities.length, model.name, send, errorMsg]);

  const primaryLabel =
    phase === "idle"
      ? "Scan"
      : isBusy
      ? "Stop"
      : phase === "redacted"
      ? "Send"
      : phase === "done"
      ? "Run again"
      : "Retry";

  return (
    <div className={`aui-pii-redaction-root ${className}`.trim()} style={style}>
      <style>{STYLES}</style>

      <div className="aui-pii-redaction-body">
        <section aria-label="Message">
          <div className="aui-pii-redaction-head">
            <span className="aui-pii-redaction-section-title">Message</span>

            <label
              htmlFor={`${uid}-show-orig`}
              data-disabled={!hasSafePrompt ? "true" : undefined}
              className="aui-pii-redaction-switch-wrap"
            >
              <span>Show original</span>
              <button
                id={`${uid}-show-orig`}
                type="button"
                role="switch"
                data-hit-slop="8"
                disabled={!hasSafePrompt}
                aria-checked={showOriginal}
                className="aui-pii-redaction-switch"
                onClick={() => setShowOrig(!showOriginal)}
              >
                <span className="aui-pii-redaction-switch-thumb" aria-hidden="true" />
              </button>
            </label>
          </div>

          <div className="aui-pii-redaction-well">
            {phase === "idle" && editable ? (
              <textarea
                ref={textareaRef}
                aria-label="Message to check for personal data"
                disabled={loading}
                value={message}
                className="aui-pii-redaction-textarea"
                onChange={(e) => setMessage(e.target.value)}
                onKeyDown={handleTextareaKeyDown}
              />
            ) : (
              <div className="aui-pii-redaction-layer">
                {phase === "scanning" || showOriginal
                  ? highlightedMessageNodes
                  : safePromptNodes}
              </div>
            )}
          </div>

          <ul aria-label="Detected entities" className="aui-pii-redaction-entities">
            {TYPE_META.map(({ type, label, Icon }) => {
              const ent = fullRedaction.entities.find((e) => e.type === type);
              const isMasked = !disabledTypes[type];
              const subText =
                phase === "idle"
                  ? "Not scanned"
                  : phase === "scanning"
                  ? "Checking…"
                  : !ent
                  ? "None found"
                  : isMasked
                  ? ent.token
                  : "Unmasked";

              if (hasSafePrompt && ent) {
                return (
                  <li key={type} className="aui-pii-redaction-entity">
                    <button
                      type="button"
                      data-hit-slop="8"
                      aria-pressed={isMasked}
                      aria-label={`Toggle ${label} masking (${ent.token})`}
                      className="aui-pii-redaction-entity-btn"
                      onClick={() =>
                        setDisabledTypes((prev) => ({ ...prev, [type]: !prev[type] }))
                      }
                    >
                      <span className="aui-pii-redaction-entity-top">
                        <Icon size={13} strokeWidth={1.8} aria-hidden="true" />
                        <span>{label}</span>
                      </span>
                      <span
                        data-active={isMasked ? "true" : undefined}
                        className="aui-pii-redaction-entity-val"
                      >
                        {subText}
                      </span>
                    </button>
                  </li>
                );
              }

              return (
                <li key={type} className="aui-pii-redaction-entity">
                  <span className="aui-pii-redaction-entity-top">
                    <Icon size={13} strokeWidth={1.8} aria-hidden="true" />
                    <span>{label}</span>
                  </span>
                  <span className="aui-pii-redaction-entity-val">{subText}</span>
                </li>
              );
            })}
          </ul>
        </section>

        <div aria-hidden="true" className="aui-pii-redaction-flow">
          <span
            data-active={phase === "idle" || phase === "done" ? "true" : undefined}
            className="aui-pii-redaction-node"
          >
            <span
              style={{
                width: 18,
                height: 18,
                borderRadius: "50%",
                background: "linear-gradient(135deg, #f5b963 0%, #5691e8 100%)",
                flexShrink: 0,
              }}
            />
            <span className="aui-pii-redaction-you-label">You</span>
          </span>

          <span
            data-travel={phase === "sending" ? "true" : undefined}
            className="aui-pii-redaction-rail"
          />

          <span
            data-active={phase === "scanning" || phase === "restoring" ? "true" : undefined}
            className="aui-pii-redaction-node"
          >
            <ShieldCheck size={14} strokeWidth={1.8} />
            <span>PII guard</span>
          </span>

          <span
            data-travel={phase === "thinking" || phase === "streaming" ? "true" : undefined}
            className="aui-pii-redaction-rail"
          />

          <span
            data-active={phase === "thinking" || phase === "streaming" ? "true" : undefined}
            className="aui-pii-redaction-node"
            style={{ overflow: "hidden" }}
          >
            {model.mark ?? <SparkMark />}
            <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>{model.name}</span>
          </span>
        </div>

        <section aria-label={`Reply from ${model.name}`} className="aui-pii-redaction-reply-wrap">
          <div className="aui-pii-redaction-reply-head">
            {model.mark ?? <SparkMark />}
            <span>Reply from {model.name}</span>
          </div>

          <div className="aui-pii-redaction-reply-box">
            {phase === "streaming" || phase === "restoring" ? (
              <span>{streamedReply}</span>
            ) : phase === "done" && rawReply ? (
              <span>{showOriginal ? rawReply : restoredReply}</span>
            ) : (
              <p className="aui-pii-redaction-reply-placeholder">
                The reply shows here, with your details put back.
              </p>
            )}
          </div>
        </section>
      </div>

      <div className="aui-pii-redaction-footer">
        <div className="aui-pii-redaction-status">
          {phase === "error" ? (
            <ShieldAlert size={15} strokeWidth={1.8} aria-hidden="true" />
          ) : isBusy ? (
            <Loader2 size={15} className="aui-pii-redaction-spin" aria-hidden="true" />
          ) : (
            <ShieldCheck size={15} strokeWidth={1.8} aria-hidden="true" />
          )}
          <span>{statusText}</span>
        </div>

        <div className="aui-pii-redaction-actions">
          {phase !== "idle" ? (
            <button
              type="button"
              data-hit-slop="8"
              className="aui-pii-redaction-reset"
              onClick={handleReset}
            >
              <RotateCcw size={13} strokeWidth={1.9} aria-hidden="true" />
              <span>Reset</span>
            </button>
          ) : null}

          <button
            ref={primaryBtnRef}
            type="button"
            data-hit-slop="8"
            disabled={loading || !message.trim()}
            className="aui-pii-redaction-primary"
            onClick={handlePrimaryClick}
          >
            {isBusy ? (
              <Square size={12} strokeWidth={2.2} aria-hidden="true" />
            ) : phase === "redacted" ? (
              <Send size={13} strokeWidth={2} aria-hidden="true" />
            ) : (
              <ScanText size={14} strokeWidth={2} aria-hidden="true" />
            )}
            <span>{primaryLabel}</span>
          </button>
        </div>
      </div>

      <span className="aui-pii-redaction-sr" role="status" aria-live="polite">
        {statusText}. {!send && phase === "done" ? "Simulated, nothing was sent." : ""}
      </span>
    </div>
  );
}

export function PiiRedactionDemo({
  state = "default",
}: {
  state?: "default" | "loading" | "empty" | "long";
}) {
  if (state === "empty") {
    return (
      <div style={{ width: "100%", maxWidth: 640 }}>
        <PiiRedaction defaultMessage="" autoPlay={false} />
      </div>
    );
  }
  if (state === "long") {
    return (
      <div style={{ width: "100%", maxWidth: 640 }}>
        <PiiRedaction
          defaultMessage="Hi, this is Jiwon Namgung and Hana Seo from Harbor Autonomous Gateway Operations. Please audit duplicate invoice #INV-2025-8841 on card 4539 1488 0343 6467 and send confirmation to hana@harbor.ops and jiwon@harbor.ops or +82 10 3948 7120."
          autoPlay={false}
          model={{ name: "Claude Sonnet 5.5 (Harbor Guardrail Route)" }}
        />
      </div>
    );
  }
  return (
    <div style={{ width: "100%", maxWidth: 640 }}>
      <PiiRedaction autoPlay={false} loading={state === "loading"} />
    </div>
  );
}

export default PiiRedaction;
