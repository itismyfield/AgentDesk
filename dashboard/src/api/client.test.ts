import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, sep } from "node:path";
import ts from "typescript";
import { afterEach, describe, expect, it, vi } from "vitest";
import { z } from "zod";

import {
  assignKanbanIssue,
  getDispatchDeliveryEvents,
  getSkillRanking,
  onApiError,
  readCachedGet,
  redispatchKanbanCard,
  request,
  retryKanbanCard,
} from "./client";

const card = {
  id: "card-1",
  title: "Contract card",
  description: null,
  status: "requested",
  github_repo: "itismyfield/AgentDesk",
  owner_agent_id: null,
  requester_agent_id: null,
  assignee_agent_id: "agent-1",
  parent_card_id: null,
  latest_dispatch_id: null,
  sort_order: 0,
  priority: "medium",
  depth: 0,
  blocked_reason: null,
  review_notes: null,
  github_issue_number: 1733,
  github_issue_url: "https://github.com/itismyfield/AgentDesk/issues/1733",
  metadata_json: null,
  pipeline_stage_id: null,
  review_status: null,
  created_at: "2026-07-17T00:00:00Z",
  updated_at: "2026-07-17T00:00:00Z",
  started_at: null,
  requested_at: null,
  completed_at: null,
};

function mockJsonResponse(body: unknown): Response {
  return {
    ok: true,
    status: 200,
    json: vi.fn().mockResolvedValue(body),
  } as unknown as Response;
}

function mockErrorResponse(status: number, body: unknown): Response {
  return {
    ok: false,
    status,
    json: vi.fn().mockResolvedValue(body),
  } as unknown as Response;
}

afterEach(() => {
  onApiError(null);
  vi.unstubAllGlobals();
});

const unparsedRequestBaseline = {
  files: {
    "agentActivity.ts": 15,
    "analytics.ts": 1,
    "clusterNodes.ts": 1,
    "communication.ts": 3,
    "httpClient.ts": 1,
    "kanban.ts": 21,
    "pipelineConfig.ts": 6,
    "providers.ts": 5,
    "routines.ts": 5,
    "sessionOfficeAgents.ts": 8,
    "settingsRuntime.ts": 14,
    "stats.ts": 3,
  },
  total: 83,
};

function isRequestValue(
  checker: ts.TypeChecker,
  target: ts.Symbol,
  callee: ts.Expression,
) {
  const seen = new Set<ts.Symbol>();
  const properties: string[] = [];

  function follow(expression: ts.Expression): boolean {
    if (
      ts.isParenthesizedExpression(expression) ||
      ts.isAsExpression(expression) ||
      ts.isTypeAssertionExpression(expression) ||
      ts.isNonNullExpression(expression) ||
      ts.isExpressionWithTypeArguments(expression) ||
      ts.isSatisfiesExpression(expression)
    ) {
      return follow(expression.expression);
    }
    if (ts.isPropertyAccessExpression(expression)) {
      properties.push(expression.name.text);
      return follow(expression.expression);
    }
    if (
      ts.isElementAccessExpression(expression) &&
      ts.isStringLiteralLike(expression.argumentExpression)
    ) {
      properties.push(expression.argumentExpression.text);
      return follow(expression.expression);
    }
    return resolve(checker.getSymbolAtLocation(expression), expression);
  }

  function resolve(symbol: ts.Symbol | undefined, location: ts.Node): boolean {
    if (symbol && (symbol.flags & ts.SymbolFlags.Alias)) {
      symbol = checker.getAliasedSymbol(symbol);
    }
    if (symbol) {
      if (seen.has(symbol)) return false;
      seen.add(symbol);
      if (symbol === target) return properties.length === 0;
    }
    const declaration = symbol?.valueDeclaration;
    if (declaration && ts.isShorthandPropertyAssignment(declaration)) {
      return resolve(checker.getShorthandAssignmentValueSymbol(declaration), declaration.name);
    }
    if (
      declaration && ts.isBindingElement(declaration) &&
      ts.isObjectBindingPattern(declaration.parent)
    ) {
      const key = declaration.propertyName ?? declaration.name;
      const binding = declaration.parent.parent;
      if (
        ts.isVariableDeclaration(binding) && binding.initializer &&
        (binding.parent.flags & ts.NodeFlags.Const) &&
        (ts.isIdentifier(key) || ts.isStringLiteralLike(key))
      ) {
        properties.push(key.text);
        return follow(binding.initializer);
      }
    }
    if (
      declaration &&
      (ts.isPropertyAssignment(declaration) ||
        ts.isPropertyDeclaration(declaration) ||
        (ts.isVariableDeclaration(declaration) && (declaration.parent.flags & ts.NodeFlags.Const))) &&
      declaration.initializer
    ) {
      return follow(declaration.initializer);
    }
    const key = properties.pop();
    if (key === undefined) return false;
    const member = checker.getTypeAtLocation(location).getProperty(key);
    return !!member && resolve(member, member.valueDeclaration ?? location);
  }

  return follow(callee);
}

function unparsedRequestChanges(
  root: string,
  baseline: { files: Record<string, number>; total: number },
) {
  const files = ts.sys
    .readDirectory(
      root,
      [".ts", ".tsx", ".mts", ".cts"],
      ["**/__tests__/**", "**/test/**", "**/tests/**", "**/*.test.*", "**/*.spec.*"],
    )
    .filter((file) => !/\.d\.[cm]?ts$/.test(file));
  const program = ts.createProgram(files, {
    target: ts.ScriptTarget.ES2022,
    lib: ["lib.es2022.d.ts", "lib.dom.d.ts", "lib.dom.iterable.d.ts"],
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    paths: { "@/*": [join(root, "../*")] },
    types: [],
    strictNullChecks: true,
  });
  const checker = program.getTypeChecker();
  const httpClient = program.getSourceFile(join(root, "httpClient.ts"));
  const moduleSymbol = httpClient && checker.getSymbolAtLocation(httpClient);
  const requestSymbol = moduleSymbol && checker
    .getExportsOfModule(moduleSymbol)
    .find((symbol) => symbol.name === "request");
  if (!requestSymbol) throw new Error("Missing httpClient.ts request export");

  const calls = new Map<string, number[]>();
  let total = 0;
  for (const file of files) {
    const source = program.getSourceFile(file);
    if (!source) throw new Error(`Cannot read API source ${file}`);
    const lines: number[] = [];
    const visit = (node: ts.Node) => {
      if (ts.isCallExpression(node) && isRequestValue(checker, requestSymbol, node.expression)) {
        const parser = node.arguments[2];
        if (
          !parser ||
          checker.getTypeAtLocation(parser).flags === ts.TypeFlags.Undefined
        ) {
          const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
          lines.push(line + 1);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
    calls.set(relative(root, file).split(sep).join("/"), lines);
    total += lines.length;
  }

  const changes: string[] = [];
  for (const file of new Set([...Object.keys(baseline.files), ...calls.keys()])) {
    const lines = calls.get(file) ?? [];
    const allowed = baseline.files[file] ?? 0;
    if (lines.length !== allowed) {
      changes.push(
        `${file}:${lines.join(",") || "-"} current=${lines.length} allowed=${allowed}`,
      );
    }
  }
  if (total !== baseline.total) {
    changes.push(`total current=${total} allowed=${baseline.total}`);
  }
  return changes;
}

describe("runtime response parsing", () => {
  it("ratchets requests without response parsers per API file and in total", () => {
    const changes = unparsedRequestChanges(import.meta.dirname, unparsedRequestBaseline);
    expect(changes).toEqual([]);

    const root = mkdtempSync(join(tmpdir(), "api-parsers-"));
    try {
      mkdirSync(join(root, "nested"));
      writeFileSync(join(root, "httpClient.ts"), `
        export async function request<T>(url: string, opts?: unknown, parser?: unknown) {}
        export function requestWithErrorBody() { return request("/error"); }
      `);
      writeFileSync(join(root, "client.ts"), `
        export { request as send, requestWithErrorBody } from "./httpClient";
      `);
      writeFileSync(join(root, "newRaw.ts"), `
        import { request } from "./httpClient";
        const send: (url: string) => Promise<unknown> = request;
        export const raw = () => send("/api/raw");
        const other: typeof request = async () => {};
        other("/local");
      `);
      writeFileSync(join(root, "lazy.ts"), `
        export async function load() {
          const api = await import("./httpClient");
          return api.request("/api/raw");
        }
      `);
      writeFileSync(join(root, "nested/new.ts"), `
        import { send as load } from "../client";
        import * as api from "../client";
        load<{ value: string }>(
          "/raw",
          {},
        );
        api.send("/explicit", {}, undefined);
        api.send("/parsed", undefined, { parse: String });
        function forward(parser: unknown) { return load("/forward", {}, parser); }
        function request(url: string) {}
        request("/local");
        api.requestWithErrorBody();
        const text = 'load("/string")';
        const { send: bound } = api;
        const client = { bound };
        client["bound"]("/bound");
      `);
      const previous = {
        files: { "httpClient.ts": 1, "old.ts": 2 },
        total: 3,
      };
      expect(unparsedRequestChanges(root, previous)).toEqual([
        "old.ts:- current=0 allowed=2",
        "lazy.ts:4 current=1 allowed=0",
        "newRaw.ts:4 current=1 allowed=0",
        "nested/new.ts:4,8,17 current=3 allowed=0",
        "total current=6 allowed=3",
      ]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("returns and caches the parser output instead of the raw GET payload", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(mockJsonResponse({ value: "42" })),
    );
    const endpoint = "/api/parser-output";
    const schema = z.object({ value: z.coerce.number() });

    const result = await request(endpoint, undefined, schema);

    expect(result).toEqual({ value: 42 });
    expect(readCachedGet(endpoint)?.data).toEqual({ value: 42 });
  });

  it("rejects invalid GET payloads before they reach the response cache", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(mockJsonResponse({ value: "invalid" })),
    );
    const endpoint = "/api/parser-rejection";
    const schema = z.object({ value: z.number() });

    await expect(request(endpoint, undefined, schema)).rejects.toThrow();
    expect(readCachedGet(endpoint)).toBeNull();
  });
});

describe("global API error reporting", () => {
  it("reports unsuppressed API errors to the toast listener", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(mockErrorResponse(500, { error: "boom" })),
    );
    const listener = vi.fn();
    onApiError(listener);

    await expect(request("/api/failing", { maxRetries: 0 })).rejects.toThrow(
      "boom",
    );

    expect(listener).toHaveBeenCalledWith(
      "/api/failing",
      expect.objectContaining({ message: "boom" }),
    );
  });

  it("keeps auxiliary skill analytics errors out of global toasts", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(mockErrorResponse(503, { error: "slow" })),
    );
    const listener = vi.fn();
    onApiError(listener);

    await expect(
      getSkillRanking("7d", 16, { maxRetries: 0 }),
    ).rejects.toThrow("slow");

    expect(listener).not.toHaveBeenCalled();
  });
});

describe("kanban dispatch mutation responses", () => {
  it("rejects assign issue responses missing stable transition fields", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        mockJsonResponse({
          card,
          assignment: { ok: true, agent_id: "agent-1" },
          transition: {
            attempted: true,
            ok: true,
            target_status: "requested",
            next_action: "none_required",
          },
        }),
      ),
    );

    await expect(
      assignKanbanIssue({
        github_repo: "itismyfield/AgentDesk",
        github_issue_number: 1733,
        title: "Contract card",
        assignee_agent_id: "agent-1",
      }),
    ).rejects.toThrow(/transition[\s\S]*error/);
  });

  it("returns the full retry contract without changing server timestamps", async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      mockJsonResponse({
        card,
        new_dispatch_id: "dispatch-new",
        cancelled_dispatch_id: null,
        next_action: "none_required",
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const result = await retryKanbanCard("card-1", { request_now: true });

    expect(result.card.id).toBe("card-1");
    expect(result.card.created_at).toBe(card.created_at);
    expect(typeof result.card.created_at).toBe("string");
    expect(result.new_dispatch_id).toBe("dispatch-new");
    expect(result.cancelled_dispatch_id).toBeNull();
    expect(result.next_action).toBe("none_required");
  });

  it.each(["failed", "cancelled"])(
    "accepts the %s server status and preserves PostgreSQL timestamps",
    async (status) => {
      const postgresTimestamp = "2026-07-17 00:00:00.123456+00";
      vi.stubGlobal(
        "fetch",
        vi.fn().mockResolvedValue(
          mockJsonResponse({
            card: {
              ...card,
              status,
              created_at: postgresTimestamp,
              updated_at: postgresTimestamp,
            },
            new_dispatch_id: null,
            cancelled_dispatch_id: "dispatch-old",
            next_action: "none_required",
          }),
        ),
      );

      const result = await retryKanbanCard("card-1");

      expect(result.card.status).toBe(status);
      expect(result.card.created_at).toBe(postgresTimestamp);
      expect(typeof result.card.created_at).toBe("string");
    },
  );

  it.each([
    { label: "custom", priority: "critical_path" },
    { label: "empty", priority: "" },
    { label: "whitespace-only", priority: "   " },
  ])("accepts and preserves $label server priority strings", async ({ priority }) => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        mockJsonResponse({
          card: { ...card, priority },
          new_dispatch_id: null,
          cancelled_dispatch_id: null,
          next_action: "none_required",
        }),
      ),
    );

    const result = await retryKanbanCard("card-1");

    expect(result.card.priority).toBe(priority);
  });

  it("rejects retry responses with malformed Kanban cards", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        mockJsonResponse({
          card: { ...card, status: "Unexpected status" },
          new_dispatch_id: "dispatch-new",
          cancelled_dispatch_id: null,
          next_action: "none_required",
        }),
      ),
    );

    await expect(retryKanbanCard("card-1")).rejects.toThrow(/card[\s\S]*status/);
  });

  it("rejects redispatch responses that omit required contract fields", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        mockJsonResponse({
          card,
          new_dispatch_id: "dispatch-new",
          cancelled_dispatch_id: "dispatch-old",
        }),
      ),
    );

    await expect(redispatchKanbanCard("card-1")).rejects.toThrow(
      /next_action/,
    );
  });
});

describe("dispatch delivery events", () => {
  it("requests the read-only dispatch events endpoint", async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      mockJsonResponse({
        dispatch_id: "dispatch-1",
        events: [
          {
            id: 1,
            dispatch_id: "dispatch-1",
            correlation_id: "dispatch:dispatch-1",
            semantic_event_id: "dispatch:dispatch-1:notify",
            operation: "send",
            target_kind: "channel",
            target_channel_id: "1500000000000000000",
            target_thread_id: null,
            status: "sent",
            attempt: 1,
            message_id: "1500000000000000001",
            messages_json: [],
            fallback_kind: null,
            error: null,
            result_json: { status: "success" },
            reserved_until: null,
            created_at: "2026-05-06T08:00:00Z",
            updated_at: "2026-05-06T08:00:01Z",
          },
        ],
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const result = await getDispatchDeliveryEvents("dispatch/needs encode");

    expect(fetchMock).toHaveBeenCalledWith(
      "/api/dispatches/dispatch%2Fneeds%20encode/events",
      expect.objectContaining({ credentials: "include" }),
    );
    expect(result.events[0].status).toBe("sent");
  });
});
