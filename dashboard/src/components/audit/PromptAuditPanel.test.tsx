// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PromptSection } from "../../api/promptAudit";
import type { Agent } from "../../types";
import { PromptAuditDetail } from "./PromptAuditPanel";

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

const audit = (patch: Record<string, unknown> = {}) => ({
  agent_id: "adk-audit",
  provider: "claude",
  session_id: "s-audit",
  session_started_at: "2026-12-01T00:00:00Z",
  origin: "current_session",
  masked_count: 2,
  sections: SECTIONS,
  ...patch,
});

describe("PromptAuditDetail", () => {
  let client: QueryClient;
  let container: HTMLDivElement;
  let root: Root;
  const onOpenAnchors = vi.fn();
  const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 10)); });
  const rows = () => Array.from(container.querySelectorAll<HTMLElement>('[data-testid="audit-section"]'));
  const rowButton = (index: number) => rows()[index].querySelector<HTMLButtonElement>("button[aria-expanded]")!;

  async function show(language: "ko" | "en" = "ko") {
    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <PromptAuditDetail
            agent={AGENT} provider="claude" providers={["claude"]} onProvider={() => undefined} onOpenAnchors={onOpenAnchors}
            phone={false} isKo={language === "ko"} tr={language === "ko" ? ko : en}
          />
        </QueryClientProvider>,
      );
    });
    await settle();
  }

  beforeEach(() => {
    Element.prototype.scrollIntoView = () => undefined;
    client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    container = document.body.appendChild(document.createElement("div"));
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    document.body.innerHTML = "";
    getPromptAuditMock.mockReset();
    onOpenAnchors.mockReset();
  });

  it("lists every section closed, marks masked ones and opens the text on press", async () => {
    getPromptAuditMock.mockResolvedValue(audit());
    await show();

    expect(rows()).toHaveLength(SECTIONS.length);
    expect(rows().map((row) => row.textContent?.includes("가림 2"))).toEqual([false, false, false, true, false]);
    expect(rows().every((_, index) => rowButton(index).getAttribute("aria-expanded") === "false")).toBe(true);
    expect(container.textContent).not.toContain("env_token=***");

    await act(async () => rowButton(3).click());
    expect(rowButton(3).getAttribute("aria-expanded")).toBe("true");
    expect(rows()[3].textContent).toContain("env_token=***");
    await act(async () => rowButton(3).click());
    expect(container.textContent).not.toContain("env_token=***");

    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="audit-open-anchors"]')!.click());
    expect(onOpenAnchors).toHaveBeenCalledTimes(1);
  });

  it("opens the section picked in the outline and marks the picked heading line", async () => {
    getPromptAuditMock.mockResolvedValue(audit());
    await show();
    const outline = () => Array.from(container.querySelectorAll<HTMLElement>('[data-testid="audit-prompt-toc"] .aui-tree-view-clean__row'));
    await act(async () => outline()[0].click());
    expect(rowButton(0).getAttribute("aria-expanded")).toBe("true");
    expect(rows()[0].textContent).toContain("Follow canon rules.");

    const heading = outline().find((row) => row.textContent?.includes("L1"))!;
    await act(async () => heading.click());
    expect(rowButton(0).getAttribute("aria-expanded")).toBe("true");
    expect(outline().find((row) => row.textContent?.includes("L1"))!.closest('[role="treeitem"]')!.getAttribute("aria-selected")).toBe("true");
  });

  it("shows new prompt text in an open section", async () => {
    getPromptAuditMock.mockResolvedValue(audit());
    await show();
    await act(async () => rowButton(3).click());
    const sections = SECTIONS.map((section) => (section.masked_count > 0 ? { ...section, text: `added line\n${section.text}` } : section));
    await act(async () => client.setQueryData(["audit", "prompt", "adk-audit", "claude"], audit({ sections })));
    await settle();
    expect(rows()[3].textContent).toContain("added line");
  });

  it("no longer shows the decision table or the masking summary, and keeps English copy free of Korean", async () => {
    getPromptAuditMock.mockResolvedValue(audit());
    await show("en");
    expect(container.querySelector('[data-testid="audit-decision-table"], [data-testid="audit-pii-redaction"]')).toBeNull();
    expect(container.querySelector('[data-testid="audit-summary"]')!.textContent).toContain("masked");
    expect(container.textContent).not.toMatch(/[가-힣]/);
  });

  it("renders an empty prompt without an outline", async () => {
    getPromptAuditMock.mockResolvedValue(audit({ session_id: "s-empty", masked_count: 0, sections: [] }));
    await show();
    expect(rows()).toHaveLength(0);
    expect(container.querySelector('[data-testid="audit-source-summary"]')).toBeNull();
  });
});
