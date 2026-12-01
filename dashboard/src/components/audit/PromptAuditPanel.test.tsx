// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { evaluateDecisionRules } from "../../kit/pro/decision-table";
import type { PromptSection } from "../../api/promptAudit";
import type { Agent } from "../../types";
import {
  PromptAuditDetail,
  buildPromptDecisionModel,
  buildPromptRedactionSummaryText,
  detectServerMaskedSpans,
  resolveSelectedSectionIndex,
} from "./PromptAuditPanel";

const getPromptAuditMock = vi.fn();

vi.mock("../../api/promptAudit", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api/promptAudit")>();
  return {
    ...actual,
    getPromptAudit: (...args: unknown[]) => getPromptAuditMock(...args),
  };
});

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const ko = (k: string, _e: string) => k;
const en = (_k: string, e: string) => e;

const AGENT: Agent = {
  id: "adk-audit",
  name: "Audit Agent",
  name_ko: "감사 에이전트",
  status: "idle",
  cli_provider: "claude",
  discord_channel_cc: "101",
} as Agent;

const SECTIONS: PromptSection[] = [
  {
    name: "role_prompt",
    source: "canon_file",
    path: "agents/adk.md",
    chars: 120,
    masked_count: 0,
    text: "# Role\nFollow canon rules.",
  },
  {
    name: "memento_anchors",
    source: "memento",
    path: null,
    chars: 210,
    masked_count: 0,
    text: "[ANCHOR MEMORY]\nKeep verified facts.",
  },
  {
    name: "queued_turn_rules",
    source: "conditional",
    path: null,
    chars: 95,
    masked_count: 0,
    text: "Process queued turns cleanly.",
  },
  {
    name: "runtime",
    source: "runtime",
    path: null,
    chars: 64,
    masked_count: 2,
    text: "env_token=***\nwebhook_secret=***",
  },
  {
    name: "runtime",
    source: "runtime",
    path: null,
    chars: 32,
    masked_count: 0,
    text: "host=mac-mini",
  },
];

describe("PromptAuditPanel DMN & PII Redaction integration", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    getPromptAuditMock.mockReset();
  });

  it("evaluates all 5 DMN assembly & masking rules deterministically", () => {
    const labels = ["역할 정의", "메멘토 앵커", "대기 턴 규칙", "런타임 문맥 1", "런타임 문맥 2"];

    const checkSection = (index: number) => {
      const model = buildPromptDecisionModel("adk-audit", "claude", SECTIONS, labels, index, true, ko);
      const evalRes = evaluateDecisionRules(
        model.inputs,
        model.rules,
        model.request?.values ?? {},
        "F",
      );
      return evalRes.matchedRuleIds;
    };

    // canon_file with masked_count === 0 -> rule-canon (ok)
    expect(checkSection(0)).toEqual(["rule-canon"]);
    // memento -> rule-memento (info)
    expect(checkSection(1)).toEqual(["rule-memento"]);
    // conditional -> rule-conditional (info)
    expect(checkSection(2)).toEqual(["rule-conditional"]);
    // masked_count > 0 -> rule-masked (warn) wins first regardless of source
    expect(checkSection(3)).toEqual(["rule-masked"]);
    // runtime with masked_count === 0 -> rule-runtime fallback (ok)
    expect(checkSection(4)).toEqual(["rule-runtime"]);

    expect(resolveSelectedSectionIndex("sec-3-line-2", 5)).toBe(3);
    expect(resolveSelectedSectionIndex("sec-99", 5)).toBe(0);
    expect(resolveSelectedSectionIndex(null, 5)).toBe(0);
  });

  it("summarizes server-masked spans without sample PII leakage", () => {
    const labels = ["역할 정의", "메멘토 앵커", "대기 턴 규칙", "런타임 문맥 1", "런타임 문맥 2"];
    const summary = buildPromptRedactionSummaryText(SECTIONS, labels, 2, 0, ko);
    expect(summary).toContain("[런타임 문맥 1 · 가림 2곳]");
    expect(summary).toContain("env_token=***");
    expect(summary).not.toContain("Hana Seo");

    const spans = detectServerMaskedSpans(summary);
    expect(spans.length).toBeGreaterThanOrEqual(2);
  });

  it("renders DecisionTable immediately (pace=0) and updates verdict when switching sections", async () => {
    getPromptAuditMock.mockResolvedValue({
      agent_id: "adk-audit",
      provider: "claude",
      session_id: "s-audit",
      session_started_at: "2026-12-01T00:00:00Z",
      origin: "current_session",
      masked_count: 2,
      sections: SECTIONS,
    });

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <PromptAuditDetail
            agent={AGENT}
            provider="claude"
            providers={["claude"]}
            onProvider={() => undefined}
            onOpenAnchors={() => undefined}
            phone={false}
            isKo
            tr={ko}
          />
        </QueryClientProvider>,
      );
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });

    const decisionWrap = container.querySelector<HTMLElement>('[data-testid="audit-decision-table"]');
    const piiWrap = container.querySelector<HTMLElement>('[data-testid="audit-pii-redaction"]');
    expect(decisionWrap).not.toBeNull();
    expect(piiWrap).not.toBeNull();

    // First section (`role_prompt`, canon_file, 0 masked) is matched immediately with pace={0}
    const matchedRowBefore = decisionWrap?.querySelector('tr[data-matched="true"]');
    expect(matchedRowBefore?.textContent).toContain("정본 보호 읽기 전용");

    // PiiRedaction shows server-masked summary without sample copy
    expect(piiWrap?.textContent).toContain("총 가림 2곳");
    expect(piiWrap?.textContent).toContain("env_token=***");
    expect(piiWrap?.textContent).not.toContain("Harbor Ops");

    // Clicking the masked section chip jumps to section 3 and updates DecisionTable immediately to warn rule
    const maskedJumpBtn = Array.from(piiWrap?.querySelectorAll("button") ?? []).find((b) =>
      b.textContent?.includes("런타임 문맥 1 · 가림 2"),
    );
    expect(maskedJumpBtn).toBeTruthy();
    await act(async () => {
      maskedJumpBtn!.click();
    });

    const matchedRowAfter = decisionWrap?.querySelector('tr[data-matched="true"]');
    expect(matchedRowAfter?.textContent).toContain("비밀값 마스킹 적용");

    await act(async () => root.unmount());
  });

  it("drops a finished masking check when the prompt text changes", async () => {
    const audit = {
      agent_id: "adk-audit", provider: "claude", session_id: "s-audit",
      session_started_at: "2026-12-01T00:00:00Z", origin: "current_session", masked_count: 2, sections: SECTIONS,
    };
    getPromptAuditMock.mockResolvedValue(audit);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    const settle = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <PromptAuditDetail agent={AGENT} provider="claude" providers={["claude"]} onProvider={() => undefined} onOpenAnchors={() => undefined} phone={false} isKo tr={ko} />
        </QueryClientProvider>,
      );
    });
    await settle(10);
    const tokens = () => container.querySelectorAll('[data-testid="audit-pii-redaction"] .aui-pii-redaction-token').length;
    const checks = [...container.querySelectorAll<HTMLButtonElement>('[data-testid="audit-pii-redaction"] .aui-pii-redaction-primary')];
    await act(async () => checks[0].click());
    await settle(600);
    expect(tokens()).toBeGreaterThan(0);

    const sections = SECTIONS.map((section) => (section.masked_count > 0 ? { ...section, text: `added line\n${section.text}` } : section));
    await act(async () => client.setQueryData(["audit", "prompt", "adk-audit", "claude"], { ...audit, sections }));
    await settle(10);
    expect(tokens()).toBe(0);
    await act(async () => root.unmount());
  });

  it("omits PiiRedaction and DecisionTable when sections are empty and supports English copy", async () => {
    getPromptAuditMock.mockResolvedValue({
      agent_id: "adk-audit",
      provider: "claude",
      session_id: "s-empty",
      session_started_at: "2026-12-01T00:00:00Z",
      origin: "current_session",
      masked_count: 0,
      sections: [],
    });

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <PromptAuditDetail
            agent={AGENT}
            provider="claude"
            providers={["claude"]}
            onProvider={() => undefined}
            onOpenAnchors={() => undefined}
            phone={false}
            isKo={false}
            tr={en}
          />
        </QueryClientProvider>,
      );
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });

    expect(container.querySelector('[data-testid="audit-decision-table"]')).toBeNull();
    expect(container.querySelector('[data-testid="audit-pii-redaction"]')).toBeNull();

    await act(async () => root.unmount());
  });
});
