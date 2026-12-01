"use client";
// Clean-room implementation from the public provider-keys specification and reference screenshots.
// No external Pro source, bundle, or original personal sample copy is used.

import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type FormEvent,
  type ReactNode,
} from "react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  CircleDashed,
  Copy,
  Eye,
  EyeOff,
  Loader2,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  Undo2,
} from "lucide-react";

export type ProviderId = "anthropic" | "openai" | "google" | "mistral" | "xai";
export type ProviderKeyStatus = "connected" | "invalid" | "unset";

export interface ProviderKey {
  provider: ProviderId;
  status: ProviderKeyStatus;
  value?: string;
  last4?: string;
  lastUsedAt?: string;
  checkedAt?: string;
  error?: string;
}

export type KeyTestResult = { ok: true; detail?: string } | { ok: false; error: string };

export interface ProviderKeysProps {
  keys?: ProviderKey[];
  defaultKeys?: ProviderKey[];
  onKeysChange?: (keys: ProviderKey[]) => void;
  providers?: ProviderId[];
  testKey?: (request: {
    provider: ProviderId;
    key?: string;
    signal: AbortSignal;
  }) => Promise<KeyTestResult>;
  onSave?: (provider: ProviderId, key: string, mode: "add" | "rotate") => void;
  onRemove?: (provider: ProviderId) => void;
  onCopy?: (provider: ProviderId) => void;
  revealDuration?: number;
  undoDuration?: number;
  loading?: boolean;
  title?: ReactNode;
  description?: ReactNode;
  footer?: ReactNode | null;
  className?: string;
  style?: CSSProperties;
}

interface ProviderSpec {
  id: ProviderId;
  name: string;
  prefix: string;
  consoleHost: string;
  placeholder: string;
  validate: (val: string) => string | null;
}

const PROVIDER_SPECS: Record<ProviderId, ProviderSpec> = {
  anthropic: {
    id: "anthropic",
    name: "Anthropic",
    prefix: "sk-ant-",
    consoleHost: "console.anthropic.com",
    placeholder: "sk-ant-api03-...",
    validate: (v) =>
      v.startsWith("sk-ant-") && v.length >= 14
        ? null
        : "Anthropic keys start with sk-ant- and are at least 14 characters.",
  },
  openai: {
    id: "openai",
    name: "OpenAI",
    prefix: "sk-proj-",
    consoleHost: "platform.openai.com",
    placeholder: "sk-proj-...",
    validate: (v) =>
      v.startsWith("sk-") && v.length >= 12
        ? null
        : "OpenAI keys start with sk- and are at least 12 characters.",
  },
  google: {
    id: "google",
    name: "Google AI",
    prefix: "AIza",
    consoleHost: "aistudio.google.com",
    placeholder: "AIzaSy...",
    validate: (v) =>
      v.startsWith("AIza") && v.length >= 12
        ? null
        : "Google AI keys start with AIza and are at least 12 characters.",
  },
  mistral: {
    id: "mistral",
    name: "Mistral",
    prefix: "",
    consoleHost: "console.mistral.ai",
    placeholder: "Paste Mistral API key...",
    validate: (v) =>
      /^[A-Za-z0-9_-]{12,}$/.test(v)
        ? null
        : "Mistral keys are at least 12 alphanumeric characters.",
  },
  xai: {
    id: "xai",
    name: "xAI",
    prefix: "xai-",
    consoleHost: "console.x.ai",
    placeholder: "xai-...",
    validate: (v) =>
      v.startsWith("xai-") && v.length >= 12
        ? null
        : "xAI keys start with xai- and are at least 12 characters.",
  },
};

function ProviderMark({ provider }: { provider: ProviderId }) {
  if (provider === "anthropic") {
    return (
      <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
        <path
          d="M6.4 3.5L2.6 14.5H4.7L5.5 12H9.1L9.9 14.5H12L8.2 3.5H6.4ZM6.1 10.2L7.3 6.3L8.5 10.2H6.1ZM11.7 3.5L15.3 14.5H13.3L9.7 3.5H11.7Z"
          fill="currentColor"
        />
      </svg>
    );
  }
  if (provider === "openai") {
    return (
      <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
        <circle cx="9" cy="9" r="6.2" stroke="currentColor" strokeWidth="1.4" />
        <polygon
          points="9,4.5 12.9,6.8 12.9,11.2 9,13.5 5.1,11.2 5.1,6.8"
          stroke="currentColor"
          strokeWidth="1.2"
          fill="none"
        />
      </svg>
    );
  }
  if (provider === "google") {
    return (
      <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
        <defs>
          <linearGradient id="aui-pk-gem" x1="2" y1="2" x2="16" y2="16" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stopColor="#4285F4" />
            <stop offset="50%" stopColor="#9B72CB" />
            <stop offset="100%" stopColor="#34A853" />
          </linearGradient>
        </defs>
        <path
          d="M9 2C9.5 6.1 11.9 8.5 16 9C11.9 9.5 9.5 11.9 9 16C8.5 11.9 6.1 9.5 2 9C6.1 8.5 8.5 6.1 9 2Z"
          fill="url(#aui-pk-gem)"
        />
      </svg>
    );
  }
  if (provider === "mistral") {
    return (
      <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
        <rect x="3" y="4" width="3" height="2.5" fill="#F7D046" />
        <rect x="12" y="4" width="3" height="2.5" fill="#F7D046" />
        <rect x="3" y="6.5" width="5" height="2.5" fill="#F2A73B" />
        <rect x="10" y="6.5" width="5" height="2.5" fill="#F2A73B" />
        <rect x="3" y="9" width="12" height="2.5" fill="#EE792F" />
        <rect x="3" y="11.5" width="3" height="2.5" fill="#E53935" />
        <rect x="7.5" y="11.5" width="3" height="2.5" fill="#E53935" />
        <rect x="12" y="11.5" width="3" height="2.5" fill="#E53935" />
      </svg>
    );
  }
  return (
    <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
      <path
        d="M3.2 5.2L8.8 14H6.7L2.2 6.8L3.2 5.2ZM2.8 14L11.6 4H13.7L4.9 14H2.8ZM13.2 6.8H15V14H13.2V6.8Z"
        fill="currentColor"
      />
    </svg>
  );
}

const SAMPLE_KEYS: ProviderKey[] = [
  {
    provider: "anthropic",
    status: "connected",
    value: "sk-ant-harbor03-91b7c8e4d24f2a",
    last4: "4f2a",
    lastUsedAt: "Used 2 min ago",
  },
  {
    provider: "openai",
    status: "connected",
    value: "sk-proj-harbor88-40a2f1d79c1e",
    last4: "9c1e",
    lastUsedAt: "Used 14 min ago",
  },
  {
    provider: "google",
    status: "connected",
    value: "AIzaSyHarborOpsRoute09Qk7w",
    last4: "Qk7w",
    lastUsedAt: "Used yesterday",
  },
  {
    provider: "mistral",
    status: "invalid",
    value: "mst_harbor_revoked_04h7Qd",
    last4: "h7Qd",
    lastUsedAt: "Rejected 3 days ago",
    error: "401 Unauthorized, the key was revoked.",
  },
];

const STYLES = `
.aui-provider-keys-root {
  --aui-pk-bg: #ffffff;
  --aui-pk-fg: #171717;
  --aui-pk-muted: #737373;
  --aui-pk-faint: #8f8f8f;
  --aui-pk-border: #e6e6e6;
  --aui-pk-row-line: #f1f1f1;
  --aui-pk-ok: #117651;
  --aui-pk-err: #b3274a;
  --aui-pk-pill-border: #e6e6e6;
  --aui-pk-pill-bg: #ffffff;
  --aui-pk-input-bg: #f7f7f7;
  --aui-pk-save-bg: #171717;
  --aui-pk-save-fg: #ffffff;
  --aui-pk-focus: rgba(0, 96, 226, 0.75);
  box-sizing: border-box;
  width: 100%;
  max-width: 680px;
  border: 1px solid var(--aui-pk-border);
  border-radius: 20px;
  background: var(--aui-pk-bg);
  color: var(--aui-pk-fg);
  font-family: var(--aui-font-sans, Inter, ui-sans-serif, system-ui, -apple-system, sans-serif);
  font-size: 13.5px;
  line-height: 19px;
  container-type: inline-size;
  container-name: aui-pk;
  word-break: keep-all;
}
:where(.dark, [data-theme="dark"]) .aui-provider-keys-root {
  --aui-pk-bg: #181818;
  --aui-pk-fg: #ededed;
  --aui-pk-muted: #9a9a9a;
  --aui-pk-faint: #7c7c7c;
  --aui-pk-border: #262626;
  --aui-pk-row-line: #1f1f1f;
  --aui-pk-ok: #47c48c;
  --aui-pk-err: #ee6884;
  --aui-pk-pill-border: #2c2c2c;
  --aui-pk-pill-bg: #181818;
  --aui-pk-input-bg: #222222;
  --aui-pk-save-bg: #ededed;
  --aui-pk-save-fg: #141414;
  --aui-pk-focus: rgba(92, 154, 255, 0.85);
}
:where(.aui-provider-keys-root) button,
:where(.aui-provider-keys-root) input {
  appearance: none;
  margin: 0;
  font: inherit;
  color: inherit;
}
.aui-provider-keys-sr {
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
.aui-provider-keys-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  min-height: 71px;
  padding: 14px 20px;
  box-sizing: border-box;
  border-bottom: 1px solid var(--aui-pk-row-line);
}
.aui-provider-keys-title {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  color: var(--aui-pk-fg);
}
.aui-provider-keys-desc {
  margin: 2px 0 0;
  color: var(--aui-pk-muted);
  font-size: 12.5px;
  line-height: 17px;
}
.aui-provider-keys-add-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-width: 88px;
  height: 32px;
  padding: 0 13px;
  border: 1px solid var(--aui-pk-pill-border);
  border-radius: 999px;
  background: var(--aui-pk-pill-bg);
  color: var(--aui-pk-fg);
  font-size: 12.5px;
  font-weight: 500;
  white-space: nowrap;
  cursor: pointer;
  flex-shrink: 0;
}
.aui-provider-keys-add-btn::before {
  content: "";
  position: absolute;
  inset: -8px 0;
}
.aui-provider-keys-add-btn:focus-visible {
  outline: 2px solid var(--aui-pk-focus);
  outline-offset: 2px;
}
.aui-provider-keys-list {
  margin: 0;
  padding: 0;
  list-style: none;
}
.aui-provider-keys-item {
  border-bottom: 1px solid var(--aui-pk-row-line);
}
.aui-provider-keys-row {
  display: grid;
  grid-template-columns: 28px minmax(150px, 1fr) minmax(136px, 168px) auto;
  align-items: center;
  column-gap: 10px;
  min-height: 69px;
  padding: 10px 20px;
  box-sizing: border-box;
}
.aui-provider-keys-mark {
  display: inline-flex;
  align-items: center;
  justify-content: flex-start;
  color: var(--aui-pk-fg);
}
.aui-provider-keys-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}
.aui-provider-keys-name {
  font-size: 13.5px;
  font-weight: 550;
  line-height: 19px;
}
.aui-provider-keys-key {
  color: var(--aui-pk-muted);
  font-family: var(--aui-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 12px;
  line-height: 17px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-provider-keys-helper-link {
  color: var(--aui-pk-muted);
  font-size: 12px;
  line-height: 17px;
}
.aui-provider-keys-meta {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  min-width: 0;
}
.aui-provider-keys-status-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 84px;
  min-height: 22px;
  padding: 0;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: var(--aui-pk-muted);
  font-size: 12.5px;
  line-height: 18px;
  cursor: pointer;
}
.aui-provider-keys-status-btn::before {
  content: "";
  position: absolute;
  inset: -11px 0;
}
.aui-provider-keys-status-btn:focus-visible {
  outline: 2px solid var(--aui-pk-focus);
}
.aui-provider-keys-status-static {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--aui-pk-muted);
  font-size: 12.5px;
  line-height: 18px;
}
.aui-provider-keys-used {
  color: var(--aui-pk-faint);
  font-size: 12px;
  line-height: 17px;
}
.aui-provider-keys-actions {
  display: inline-flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
}
.aui-provider-keys-icon-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  padding: 0;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--aui-pk-muted);
  cursor: pointer;
}
.aui-provider-keys-icon-btn::before {
  content: "";
  position: absolute;
  inset: -8px;
}
.aui-provider-keys-icon-btn:hover:not(:disabled) {
  color: var(--aui-pk-fg);
}
.aui-provider-keys-icon-btn:disabled {
  opacity: 0.4;
  cursor: default;
}
.aui-provider-keys-icon-btn:focus-visible {
  outline: 2px solid var(--aui-pk-focus);
}
.aui-provider-keys-form {
  padding: 0 20px 14px 48px;
}
.aui-provider-keys-form-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.aui-provider-keys-input {
  flex: 1;
  min-width: 0;
  height: 34px;
  padding: 0 11px;
  border: 1px solid var(--aui-pk-border);
  border-radius: 9px;
  background: var(--aui-pk-input-bg);
  font-family: var(--aui-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 12.5px;
}
.aui-provider-keys-input:focus {
  outline: 2px solid var(--aui-pk-focus);
  outline-offset: -1px;
}
.aui-provider-keys-save-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-width: 68px;
  height: 34px;
  padding: 0 14px;
  border: 0;
  border-radius: 999px;
  background: var(--aui-pk-save-bg);
  color: var(--aui-pk-save-fg);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
}
.aui-provider-keys-save-btn::before {
  content: "";
  position: absolute;
  inset: -6px 0;
}
.aui-provider-keys-save-btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.aui-provider-keys-form-help {
  margin: 6px 0 0;
  font-size: 12px;
  line-height: 16px;
  color: var(--aui-pk-muted);
}
.aui-provider-keys-form-help[data-err="true"] {
  color: var(--aui-pk-err);
}
.aui-provider-keys-footer {
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 45px;
  padding: 10px 20px;
  box-sizing: border-box;
  color: var(--aui-pk-muted);
  font-size: 12px;
  line-height: 17px;
}
.aui-provider-keys-bone {
  height: 13px;
  border-radius: 5px;
  background: var(--aui-pk-row-line);
}
.aui-provider-keys-spin {
  animation: aui-provider-keys-rotate 800ms linear infinite;
}
@keyframes aui-provider-keys-rotate {
  to { transform: rotate(360deg); }
}
@container aui-pk (max-width: 559px) {
  .aui-provider-keys-row {
    grid-template-columns: 28px minmax(0, 1fr) auto;
    row-gap: 8px;
    padding: 14px 16px;
  }
  .aui-provider-keys-meta {
    grid-column: 3;
    grid-row: 1;
    align-items: flex-end;
  }
  .aui-provider-keys-used {
    display: none;
  }
  .aui-provider-keys-mobile-sub {
    grid-column: 2 / 4;
    display: flex !important;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .aui-provider-keys-desktop-actions {
    display: none !important;
  }
  .aui-provider-keys-form {
    padding: 0 16px 14px 16px;
  }
  .aui-provider-keys-form-row {
    flex-wrap: wrap;
  }
}
@media (max-width: 460px) {
  .aui-provider-keys-root {
    border: 0;
    border-radius: 0;
    background: transparent;
  }
  .aui-provider-keys-header {
    padding: 8px 0 16px;
    border-bottom: 0;
  }
  .aui-provider-keys-row {
    padding: 14px 0;
  }
  .aui-provider-keys-footer {
    padding: 12px 0 4px;
  }
}
@media (pointer: coarse) {
  .aui-provider-keys-actions {
    gap: 17px;
  }
  .aui-provider-keys-input {
    font-size: 16px !important;
    height: 40px;
  }
}
@media (prefers-reduced-motion: reduce) {
  .aui-provider-keys-spin {
    animation: none !important;
  }
}
`;

export function ProviderKeys({
  keys: controlledKeys,
  defaultKeys = SAMPLE_KEYS,
  onKeysChange,
  providers = ["anthropic", "openai", "google", "mistral", "xai"],
  testKey,
  onSave,
  onRemove,
  onCopy,
  revealDuration = 5000,
  undoDuration = 5000,
  loading = false,
  title = "Provider keys",
  description = "Your own keys, encrypted at rest and only used by this workspace.",
  footer = "Keys are encrypted with AES-256 and never written to logs.",
  className = "",
  style,
}: ProviderKeysProps) {
  const uid = useId().replace(/:/g, "");
  const [internalKeys, setInternalKeys] = useState<ProviderKey[]>(defaultKeys);
  const currentKeys = controlledKeys ?? internalKeys;

  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [copied, setCopied] = useState<Record<string, boolean>>({});
  const [testingId, setTestingId] = useState<ProviderId | null>(null);
  const [editing, setEditing] = useState<{
    provider: ProviderId;
    mode: "add" | "rotate";
  } | null>(null);
  const [draftKey, setDraftKey] = useState<string>("");
  const [formError, setFormError] = useState<string | null>(null);
  const [removedBackup, setRemovedBackup] = useState<{
    provider: ProviderId;
    entry: ProviderKey;
  } | null>(null);
  const [liveNotice, setLiveNotice] = useState<string>("");

  const inputRef = useRef<HTMLInputElement | null>(null);
  const triggerRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  const undoTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    return () => {
      if (undoTimerRef.current) clearTimeout(undoTimerRef.current);
      abortRef.current?.abort();
    };
  }, []);

  const byProvider = useMemo(() => {
    const map = new Map<ProviderId, ProviderKey>();
    for (const k of currentKeys) map.set(k.provider, k);
    return map;
  }, [currentKeys]);

  const commitKeys = (next: ProviderKey[]) => {
    if (controlledKeys === undefined) setInternalKeys(next);
    onKeysChange?.(next);
  };

  const toggleReveal = (provider: ProviderId) => {
    const nextState = !revealed[provider];
    setRevealed((prev) => ({ ...prev, [provider]: nextState }));
    if (nextState) {
      setLiveNotice(
        `${PROVIDER_SPECS[provider].name} key revealed for ${Math.round(revealDuration / 1000)} seconds.`
      );
      setTimeout(() => {
        setRevealed((prev) => ({ ...prev, [provider]: false }));
      }, revealDuration);
    }
  };

  const handleCopy = async (provider: ProviderId, val?: string) => {
    if (!val) return;
    try {
      await navigator.clipboard?.writeText(val);
    } catch {
      // Clipboard unavailable in restricted context
    }
    setCopied((prev) => ({ ...prev, [provider]: true }));
    onCopy?.(provider);
    setLiveNotice(`${PROVIDER_SPECS[provider].name} key copied to clipboard.`);
    setTimeout(() => {
      setCopied((prev) => ({ ...prev, [provider]: false }));
    }, 1800);
  };

  const openForm = (provider: ProviderId, mode: "add" | "rotate") => {
    abortRef.current?.abort();
    setEditing({ provider, mode });
    setDraftKey("");
    setFormError(null);
    requestAnimationFrame(() => inputRef.current?.focus());
  };

  const closeForm = (returnFocusId?: string) => {
    abortRef.current?.abort();
    setEditing(null);
    setDraftKey("");
    setFormError(null);
    setTestingId(null);
    if (returnFocusId) {
      requestAnimationFrame(() => triggerRefs.current[returnFocusId]?.focus());
    }
  };

  const handleRetest = async (provider: ProviderId, existing: ProviderKey) => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setTestingId(provider);
    setLiveNotice(`Testing ${PROVIDER_SPECS[provider].name} connection…`);

    try {
      const res: KeyTestResult = testKey
        ? await testKey({ provider, signal: ctrl.signal })
        : await new Promise((resolve) =>
            setTimeout(
              () =>
                resolve(
                  existing.status === "invalid"
                    ? { ok: false, error: existing.error ?? "401 Unauthorized" }
                    : { ok: true }
                ),
              260
            )
          );
      if (ctrl.signal.aborted) return;
      const updated: ProviderKey = res.ok
        ? { ...existing, status: "connected", error: undefined, lastUsedAt: "Verified just now" }
        : { ...existing, status: "invalid", error: res.error, lastUsedAt: "Rejected just now" };
      commitKeys(
        currentKeys.map((k) => (k.provider === provider ? updated : k))
      );
      setLiveNotice(
        `${PROVIDER_SPECS[provider].name}: ${res.ok ? "Connected" : res.error}.${
          !testKey ? " Simulated, nothing was sent." : ""
        }`
      );
    } finally {
      setTestingId(null);
    }
  };

  const handleFormSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!editing) return;
    const spec = PROVIDER_SPECS[editing.provider];
    const trimmed = draftKey.trim();
    const formatIssue = spec.validate(trimmed);
    if (formatIssue) {
      setFormError(formatIssue);
      return;
    }

    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setTestingId(editing.provider);
    setFormError(null);

    try {
      const res: KeyTestResult = testKey
        ? await testKey({ provider: editing.provider, key: trimmed, signal: ctrl.signal })
        : await new Promise((resolve) => setTimeout(() => resolve({ ok: true }), 280));
      if (ctrl.signal.aborted) return;
      if (!res.ok) {
        setFormError(res.error);
        setTestingId(null);
        return;
      }

      const nextEntry: ProviderKey = {
        provider: editing.provider,
        status: "connected",
        value: trimmed,
        last4: trimmed.slice(-4),
        lastUsedAt: "Connected just now",
      };
      const exists = currentKeys.some((k) => k.provider === editing.provider);
      const nextList = exists
        ? currentKeys.map((k) => (k.provider === editing.provider ? nextEntry : k))
        : [...currentKeys, nextEntry];

      commitKeys(nextList);
      onSave?.(editing.provider, trimmed, editing.mode);
      setLiveNotice(
        `${spec.name} key connected.${!testKey ? " Simulated, nothing was sent." : ""}`
      );
      closeForm();
    } finally {
      setTestingId(null);
    }
  };

  const handleRemove = (provider: ProviderId, entry: ProviderKey) => {
    if (undoTimerRef.current) clearTimeout(undoTimerRef.current);
    setRemovedBackup({ provider, entry });
    commitKeys(currentKeys.filter((k) => k.provider !== provider));
    setLiveNotice(`${PROVIDER_SPECS[provider].name} key removed. Undo available.`);

    undoTimerRef.current = setTimeout(() => {
      setRemovedBackup(null);
      onRemove?.(provider);
    }, undoDuration);
  };

  const handleUndo = () => {
    if (!removedBackup) return;
    if (undoTimerRef.current) clearTimeout(undoTimerRef.current);
    commitKeys([...currentKeys, removedBackup.entry]);
    setLiveNotice(`${PROVIDER_SPECS[removedBackup.provider].name} key restored.`);
    setRemovedBackup(null);
  };

  const handleHeaderAdd = () => {
    const firstUnset =
      providers.find((p) => {
        const entry = byProvider.get(p);
        return !entry || entry.status === "unset";
      }) ?? providers[0];
    if (firstUnset) openForm(firstUnset, "add");
  };

  const renderActions = (provider: ProviderId, spec: ProviderSpec, entry?: ProviderKey) => {
    if (removedBackup?.provider === provider) {
      return (
        <button
          type="button"
          data-hit-slop="8"
          className="aui-provider-keys-add-btn"
          onClick={handleUndo}
        >
          <Undo2 size={13} strokeWidth={1.9} aria-hidden="true" />
          <span>Undo</span>
        </button>
      );
    }

    if (!entry || entry.status === "unset") {
      const btnKey = `${provider}-add`;
      return (
        <button
          ref={(el) => {
            triggerRefs.current[btnKey] = el;
          }}
          type="button"
          data-hit-slop="8"
          aria-label={`Add an ${spec.name} key`}
          aria-expanded={editing?.provider === provider}
          className="aui-provider-keys-add-btn"
          onClick={() =>
            editing?.provider === provider ? closeForm(btnKey) : openForm(provider, "add")
          }
        >
          <Plus size={13} strokeWidth={2} aria-hidden="true" />
          <span>Add key</span>
        </button>
      );
    }

    const isRevealed = Boolean(revealed[provider]);
    const isCopied = Boolean(copied[provider]);
    const rotKey = `${provider}-rot`;
    const rotateVerb = entry.status === "invalid" ? "Replace" : "Rotate";

    return (
      <div className="aui-provider-keys-actions">
        <button
          type="button"
          data-hit-slop="8"
          disabled={!entry.value}
          aria-pressed={isRevealed}
          aria-label={`Reveal the ${spec.name} key for ${Math.round(revealDuration / 1000)} seconds`}
          className="aui-provider-keys-icon-btn"
          onClick={() => toggleReveal(provider)}
        >
          {isRevealed ? (
            <EyeOff size={15} strokeWidth={1.7} aria-hidden="true" />
          ) : (
            <Eye size={15} strokeWidth={1.7} aria-hidden="true" />
          )}
        </button>

        <button
          type="button"
          data-hit-slop="8"
          disabled={!entry.value}
          aria-label={`Copy the ${spec.name} key`}
          className="aui-provider-keys-icon-btn"
          onClick={() => void handleCopy(provider, entry.value)}
        >
          {isCopied ? (
            <Check size={15} strokeWidth={2} aria-hidden="true" />
          ) : (
            <Copy size={15} strokeWidth={1.7} aria-hidden="true" />
          )}
        </button>

        <button
          ref={(el) => {
            triggerRefs.current[rotKey] = el;
          }}
          type="button"
          data-hit-slop="8"
          aria-expanded={editing?.provider === provider}
          aria-label={`${rotateVerb} the ${spec.name} key`}
          className="aui-provider-keys-icon-btn"
          onClick={() =>
            editing?.provider === provider ? closeForm(rotKey) : openForm(provider, "rotate")
          }
        >
          <RefreshCw size={15} strokeWidth={1.7} aria-hidden="true" />
        </button>

        <button
          type="button"
          data-hit-slop="8"
          aria-label={`Remove the ${spec.name} key`}
          className="aui-provider-keys-icon-btn"
          onClick={() => handleRemove(provider, entry)}
        >
          <Trash2 size={15} strokeWidth={1.7} aria-hidden="true" />
        </button>
      </div>
    );
  };

  return (
    <section
      aria-labelledby={`${uid}-title`}
      className={`aui-provider-keys-root ${className}`.trim()}
      style={style}
    >
      <style>{STYLES}</style>

      <header className="aui-provider-keys-header">
        <div>
          <h3 id={`${uid}-title`} className="aui-provider-keys-title">
            {title}
          </h3>
          {description ? <p className="aui-provider-keys-desc">{description}</p> : null}
        </div>

        <button
          type="button"
          data-hit-slop="8"
          className="aui-provider-keys-add-btn"
          onClick={handleHeaderAdd}
        >
          <Plus size={13} strokeWidth={2} aria-hidden="true" />
          <span>Add key</span>
        </button>
      </header>

      <ul aria-label="API keys by provider" className="aui-provider-keys-list">
        {providers.map((provider) => {
          const spec = PROVIDER_SPECS[provider];
          const entry = byProvider.get(provider);
          const isSet = Boolean(entry && entry.status !== "unset");
          const isTesting = testingId === provider && editing?.provider !== provider;
          const isRevealed = Boolean(revealed[provider] && entry?.value);
          const last4 = entry?.last4 ?? entry?.value?.slice(-4) ?? "";
          const liveFormatHint =
            editing?.provider === provider && draftKey.trim()
              ? spec.validate(draftKey.trim())
              : null;

          return (
            <li key={provider} className="aui-provider-keys-item">
              <div className="aui-provider-keys-row">
                <span className="aui-provider-keys-mark">
                  <ProviderMark provider={provider} />
                </span>

                <div className="aui-provider-keys-info">
                  <span className="aui-provider-keys-name">{spec.name}</span>
                  {loading ? (
                    <div className="aui-provider-keys-bone" style={{ width: 108 }} />
                  ) : isSet ? (
                    <span className="aui-provider-keys-key">
                      {isRevealed ? (
                        entry?.value
                      ) : (
                        <>
                          {spec.prefix ? <span>{spec.prefix}</span> : null}
                          <span>••••</span>
                          <span>{last4}</span>
                        </>
                      )}
                    </span>
                  ) : (
                    <span className="aui-provider-keys-helper-link">
                      Get one at {spec.consoleHost}
                    </span>
                  )}
                </div>

                <div className="aui-provider-keys-meta">
                  {loading ? (
                    <div className="aui-provider-keys-bone" style={{ width: 76 }} />
                  ) : isSet && entry ? (
                    <>
                      <button
                        type="button"
                        data-hit-slop="8"
                        aria-label={
                          entry.status === "invalid"
                            ? `${spec.name}: Invalid. ${entry.error ?? "Key rejected."} Test again`
                            : `${spec.name}: Connected. Test connection`
                        }
                        className="aui-provider-keys-status-btn"
                        onClick={() => void handleRetest(provider, entry)}
                      >
                        {isTesting ? (
                          <>
                            <Loader2
                              size={14}
                              className="aui-provider-keys-spin"
                              aria-hidden="true"
                            />
                            <span>Testing</span>
                          </>
                        ) : entry.status === "connected" ? (
                          <>
                            <CheckCircle2
                              size={14}
                              strokeWidth={1.9}
                              style={{ color: "var(--aui-pk-ok)", flexShrink: 0 }}
                              aria-hidden="true"
                            />
                            <span>Connected</span>
                          </>
                        ) : (
                          <>
                            <AlertCircle
                              size={14}
                              strokeWidth={1.9}
                              style={{ color: "var(--aui-pk-err)", flexShrink: 0 }}
                              aria-hidden="true"
                            />
                            <span>Invalid</span>
                          </>
                        )}
                      </button>
                      {entry.lastUsedAt ? (
                        <span className="aui-provider-keys-used">{entry.lastUsedAt}</span>
                      ) : null}
                    </>
                  ) : (
                    <span className="aui-provider-keys-status-static">
                      <CircleDashed
                        size={14}
                        strokeWidth={1.8}
                        style={{ color: "var(--aui-pk-faint)", flexShrink: 0 }}
                        aria-hidden="true"
                      />
                      <span>Not set</span>
                    </span>
                  )}
                </div>

                <div className="aui-provider-keys-desktop-actions">
                  {loading ? (
                    <div className="aui-provider-keys-bone" style={{ width: 88 }} />
                  ) : (
                    renderActions(provider, spec, entry)
                  )}
                </div>

                {/* Narrow container (<560px) bottom sub-row */}
                <div className="aui-provider-keys-mobile-sub" style={{ display: "none" }}>
                  <span style={{ color: "var(--aui-pk-faint)", fontSize: 12 }}>
                    {entry?.lastUsedAt ?? ""}
                  </span>
                  {renderActions(provider, spec, entry)}
                </div>
              </div>

              {editing?.provider === provider ? (
                <form className="aui-provider-keys-form" onSubmit={handleFormSubmit}>
                  <div className="aui-provider-keys-form-row">
                    <label htmlFor={`${uid}-input-${provider}`} className="aui-provider-keys-sr">
                      {spec.name} API key
                    </label>
                    <input
                      ref={inputRef}
                      id={`${uid}-input-${provider}`}
                      type="text"
                      autoComplete="off"
                      spellCheck={false}
                      value={draftKey}
                      placeholder={spec.placeholder}
                      aria-invalid={Boolean(formError || liveFormatHint) || undefined}
                      aria-describedby={`${uid}-help-${provider}`}
                      className="aui-provider-keys-input"
                      onChange={(e) => {
                        setDraftKey(e.target.value);
                        if (formError) setFormError(null);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Escape") {
                          e.preventDefault();
                          closeForm(
                            editing.mode === "add" ? `${provider}-add` : `${provider}-rot`
                          );
                        }
                      }}
                    />

                    <button
                      type="button"
                      data-hit-slop="8"
                      className="aui-provider-keys-add-btn"
                      onClick={() =>
                        closeForm(
                          editing.mode === "add" ? `${provider}-add` : `${provider}-rot`
                        )
                      }
                    >
                      Cancel
                    </button>

                    <button
                      type="submit"
                      data-hit-slop="8"
                      disabled={!draftKey.trim() || testingId === provider}
                      className="aui-provider-keys-save-btn"
                    >
                      {testingId === provider ? (
                        <>
                          <Loader2
                            size={13}
                            className="aui-provider-keys-spin"
                            aria-hidden="true"
                          />
                          <span>Testing</span>
                        </>
                      ) : (
                        <span>Save</span>
                      )}
                    </button>
                  </div>

                  <p
                    id={`${uid}-help-${provider}`}
                    data-err={formError || liveFormatHint ? "true" : undefined}
                    className="aui-provider-keys-form-help"
                  >
                    {formError ??
                      liveFormatHint ??
                      `Connection is verified before replacing the ${spec.name} key.`}
                  </p>
                </form>
              ) : null}
            </li>
          );
        })}
      </ul>

      {footer !== null ? (
        <div className="aui-provider-keys-footer">
          <ShieldCheck size={14} strokeWidth={1.8} style={{ flexShrink: 0 }} aria-hidden="true" />
          <span>{footer}</span>
        </div>
      ) : null}

      <span className="aui-provider-keys-sr" role="status" aria-live="polite">
        {liveNotice}
      </span>
    </section>
  );
}

export function ProviderKeysDemo({
  state = "default",
}: {
  state?: "default" | "loading" | "empty" | "long";
}) {
  if (state === "empty") {
    return (
      <div style={{ width: "100%", maxWidth: 680 }}>
        <ProviderKeys defaultKeys={[]} />
      </div>
    );
  }
  if (state === "long") {
    return (
      <div style={{ width: "100%", maxWidth: 680 }}>
        <ProviderKeys
          title="Harbor Gateway BYOK Provider Credentials"
          description="Workspace-scoped model keys managed by Hana Seo and Jiwon Namgung for #gateway-ops lanes."
          footer="Keys are sealed in 1Password AgentDesk vault with AES-256-GCM and never written to stdout or transcripts."
        />
      </div>
    );
  }
  return (
    <div style={{ width: "100%", maxWidth: 680 }}>
      <ProviderKeys loading={state === "loading"} />
    </div>
  );
}

export default ProviderKeys;
