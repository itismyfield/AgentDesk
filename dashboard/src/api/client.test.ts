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
    "agentActivity.ts": 10,
    "analytics.ts": 1,
    "clusterNodes.ts": 1,
    "communication.ts": 3,
    "httpClient.ts": 1,
    "kanban.ts": 21,
    "pipelineConfig.ts": 6,
    "providers.ts": 5,
    "routines.ts": 4,
    "sessionOfficeAgents.ts": 2,
    "settingsRuntime.ts": 14,
    "stats.ts": 3,
  },
  total: 71,
};

type RequestValue = "Request" | "Other" | "Unresolved";
type Path = readonly string[];
type Definition = { value: ts.Expression; path: Path; scope: ts.Node };
type Reaching = readonly (Definition | undefined)[];
type Flow = Map<ts.Symbol, Reaching>;
type Step = { symbol: ts.Symbol; point: ts.Node; path: Path };

function indexDefinitions(checker: ts.TypeChecker, sources: ts.SourceFile[]) {
  const writes = new Map<ts.Symbol, Definition[]>();
  const reads = new Map<ts.Node, Reaching>();

  function symbolAt(name: ts.Node) {
    return ts.isShorthandPropertyAssignment(name.parent) && name.parent.name === name
      ? checker.getShorthandAssignmentValueSymbol(name.parent)
      : checker.getSymbolAtLocation(name);
  }

  function index(node: ts.Node, scope: ts.Node, flow: Flow) {
    function bind(name: ts.Node, value: ts.Expression, path: Path = []) {
      if (ts.isIdentifier(name)) {
        const symbol = symbolAt(name);
        if (!symbol) return;
        const definition = { value, path, scope };
        const definitions = writes.get(symbol) ?? [];
        definitions.push(definition);
        writes.set(symbol, definitions);
        flow.set(symbol, [definition]);
      } else if (ts.isObjectBindingPattern(name) || ts.isObjectLiteralExpression(name)) {
        const fields = ts.isObjectBindingPattern(name) ? name.elements : name.properties;
        for (const field of fields) {
          const key = ts.isBindingElement(field) ? field.propertyName ?? field.name : field.name;
          if (!key || !(ts.isIdentifier(key) || ts.isStringLiteralLike(key))) continue;
          if (ts.isBindingElement(field) || ts.isShorthandPropertyAssignment(field)) {
            bind(field.name, value, [...path, key.text]);
          } else if (ts.isPropertyAssignment(field)) {
            bind(field.initializer, value, [...path, key.text]);
          }
        }
      }
    }

    function branch(yes: ts.Node, no?: ts.Node) {
      const left = new Map(flow);
      index(yes, scope, left);
      if (no) index(no, scope, flow);
      for (const symbol of new Set([...left.keys(), ...flow.keys()])) {
        const a = left.get(symbol);
        const b = flow.get(symbol);
        if (a !== b) {
          flow.set(symbol, [...new Set([...(a ?? [undefined]), ...(b ?? [undefined])])]);
        }
      }
    }

    const visit = (child: ts.Node) => index(child, scope, flow);
    if (ts.isFunctionLike(node)) {
      const local: Flow = new Map();
      ts.forEachChild(node, (child) => index(child, node, local));
    } else if (ts.isIfStatement(node)) {
      visit(node.expression);
      branch(node.thenStatement, node.elseStatement);
    } else if (ts.isConditionalExpression(node)) {
      visit(node.condition);
      branch(node.whenTrue, node.whenFalse);
    } else if (ts.isBinaryExpression(node) && (
      node.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken ||
      node.operatorToken.kind === ts.SyntaxKind.BarBarToken ||
      node.operatorToken.kind === ts.SyntaxKind.QuestionQuestionToken
    )) {
      visit(node.left);
      branch(node.right);
    } else if (ts.isVariableDeclaration(node) && node.initializer) {
      visit(node.initializer);
      bind(node.name, node.initializer);
    } else if (ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
      visit(node.left);
      visit(node.right);
      bind(node.left, node.right);
    } else if (ts.isIdentifier(node)) {
      const symbol = symbolAt(node);
      const definitions = symbol && flow.get(symbol);
      if (definitions) reads.set(node, definitions);
    } else {
      ts.forEachChild(node, visit);
    }
  }
  for (const source of sources) index(source, source, new Map());

  function scopeOf(node: ts.Node | undefined) {
    return ts.findAncestor(node, (parent) => ts.isSourceFile(parent) || ts.isFunctionLike(parent));
  }

  return (symbol: ts.Symbol, location: ts.Node) => {
    const definitions = writes.get(symbol);
    if (!definitions) return;
    const scope = scopeOf(location);
    const local = reads.get(location) ?? [undefined];
    const external = local.includes(undefined) || scopeOf(symbol.valueDeclaration) === scope
      ? definitions.filter((definition) => definition.scope !== scope)
      : [];
    return {
      reaching: [...local.filter((definition) => definition !== undefined), ...external],
      uncertain: external.length > 0,
    };
  };
}

function requestResolver(checker: ts.TypeChecker, target: ts.Symbol, sources: ts.SourceFile[]) {
  const definitionsAt = indexDefinitions(checker, sources);

  function combine(values: RequestValue[], uncertain = false): RequestValue {
    if (values.includes("Request")) {
      return uncertain && values.some((value) => value !== "Request") ? "Unresolved" : "Request";
    }
    return values.includes("Unresolved") ? "Unresolved" : "Other";
  }

  function follow(expression: ts.Expression, path: Path, active: readonly Step[]): RequestValue {
    if (
      ts.isParenthesizedExpression(expression) ||
      ts.isAsExpression(expression) ||
      ts.isTypeAssertionExpression(expression) ||
      ts.isNonNullExpression(expression) ||
      ts.isExpressionWithTypeArguments(expression) ||
      ts.isSatisfiesExpression(expression)
    ) {
      return follow(expression.expression, path, active);
    }
    if (ts.isPropertyAccessExpression(expression)) {
      return follow(expression.expression, [expression.name.text, ...path], active);
    }
    if (
      ts.isElementAccessExpression(expression) &&
      ts.isStringLiteralLike(expression.argumentExpression)
    ) {
      return follow(expression.expression, [expression.argumentExpression.text, ...path], active);
    }
    if (ts.isConditionalExpression(expression)) {
      return combine([
        follow(expression.whenTrue, path, active),
        follow(expression.whenFalse, path, active),
      ]);
    }
    if (ts.isBinaryExpression(expression) && expression.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
      return follow(expression.right, path, active);
    }
    const symbol = ts.isAwaitExpression(expression)
      ? undefined
      : checker.getSymbolAtLocation(expression);
    return resolve(symbol, expression, path, active);
  }

  function resolve(
    candidate: ts.Symbol | undefined,
    location: ts.Node,
    path: Path,
    active: readonly Step[],
  ): RequestValue {
    const symbol = candidate && (candidate.flags & ts.SymbolFlags.Alias)
      ? checker.getAliasedSymbol(candidate) : candidate;
    if (symbol === target) return path.length ? "Other" : "Request";
    const declaration = symbol?.valueDeclaration;
    if (symbol) {
      const descend = (
        point: ts.Node,
        next: (steps: readonly Step[]) => RequestValue,
      ): RequestValue => {
        const cycle = active.some((step) =>
          step.symbol === symbol && step.point === point &&
          step.path.length === path.length && step.path.every((key, i) => key === path[i])
        );
        return cycle ? "Other" : next([...active, { symbol, point, path }]);
      };
      const definitions = definitionsAt(symbol, location);
      if (definitions) {
        const values = definitions.reaching.map(({ value, path: prefix }) =>
          descend(value, (steps) => follow(value, [...prefix, ...path], steps))
        );
        return combine(values, definitions.uncertain);
      }
      if (!declaration) {
        const roots = checker.getRootSymbols(symbol).filter((root) => root !== symbol);
        if (roots.length) {
          return descend(location, (steps) =>
            combine(roots.map((root) => resolve(root, location, path, steps)))
          );
        }
      }
      if (declaration && ts.isShorthandPropertyAssignment(declaration)) {
        const value = checker.getShorthandAssignmentValueSymbol(declaration);
        return descend(declaration, (steps) => resolve(value, declaration.name, path, steps));
      }
      if (declaration && (ts.isPropertyAssignment(declaration) || ts.isPropertyDeclaration(declaration))) {
        const value = declaration.initializer;
        if (value) return descend(value, (steps) => follow(value, path, steps));
      }
    }
    if (!path.length) return "Other";
    const type = symbol
      ? checker.getTypeOfSymbolAtLocation(symbol, location)
      : checker.getTypeAtLocation(location);
    const member = type.getProperty(path[0]);
    return member ? resolve(member, location, path.slice(1), active) : "Other";
  }

  return (callee: ts.Expression) => follow(callee, [], []);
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

  const sources = files.map((file) => {
    const source = program.getSourceFile(file);
    if (!source) throw new Error(`Cannot read API source ${file}`);
    return source;
  });
  const requestValue = requestResolver(checker, requestSymbol, sources);
  const calls = new Map<string, number[]>();
  let total = 0;
  for (const source of sources) {
    const file = relative(root, source.fileName).split(sep).join("/");
    const lines: number[] = [];
    const visit = (node: ts.Node) => {
      if (ts.isCallExpression(node)) {
        const parser = node.arguments[2];
        if (
          !parser ||
          checker.getTypeAtLocation(parser).flags === ts.TypeFlags.Undefined
        ) {
          const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
          const value = requestValue(node.expression);
          if (value === "Unresolved") {
            throw new Error(
              `${file}:${line + 1} unresolved request: external reassignment with unknown call order`,
            );
          }
          if (value === "Request") lines.push(line + 1);
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(source);
    calls.set(file, lines);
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
        export * as inner from "./httpClient";
      `);
      writeFileSync(join(root, "local.ts"), `
        export async function request(url: string) {}
      `);
      writeFileSync(join(root, "outer.ts"), `
        export { request } from "./httpClient";
        export * as inner from "./local";
      `);
      writeFileSync(join(root, "namespace.ts"), `
        import * as client from "./client";
        import * as outer from "./outer";
        client.inner.request("/raw");
        outer.inner.request("/local");
      `);
      writeFileSync(join(root, "spread.ts"), `
        import { request } from "./httpClient";
        const other: typeof request = async () => {};
        const raw = { request, send: request } as const;
        const local = { request: other } as const;
        const copy = { ...raw };
        copy.request("/raw");
        copy.send("/send");
        ({ ...local }).request("/local");
        ({ ...raw, request: other }).request("/overwritten");
      `);
      writeFileSync(join(root, "mutable.ts"), `
        import * as api from "./httpClient";
        import { request } from "./httpClient";
        const other: typeof request = async () => {};
        let send = request;
        send("/before");
        const saved = send;
        send = other;
        send("/after");
        saved("/snapshot");
        var load = other;
        load("/local");
        load = request;
        load("/raw");
        let { request: bound } = api;
        bound("/bound");
        let short: (url: string) => Promise<unknown> = request;
        export const captured = () => short("/captured");
        var stable = request;
        stable("/stable");
        declare const flag: boolean;
        if (flag) send = request;
        send("/maybe");
        if (flag) send = other;
        else send = async () => {};
        send("/neither");
        if (flag) send = request;
        else send = saved;
        send("/once");
        send("/first"); send("/second");
        let unrelated = other;
        export function change() { unrelated = async () => {}; }
        export function call() { unrelated("/unrelated"); }
        let changing = request;
        export function replace() { changing = other; }
        export function parsed() { changing("/parsed", {}, { parse: String }); }
        export function forward(parser: unknown) { changing("/forward", {}, parser); }
        let plain = request;
        plain("/plain");
        const handlers = { other, request };
        if (flag) send = handlers.other;
        else send = handlers.request;
        send("/shared-object");
        load = send;
        send = other;
        load("/stored-rhs");
        ({ request: send } = api);
        send("/destructured");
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
      expect.soft(unparsedRequestChanges(root, previous)).toEqual([
        "old.ts:- current=0 allowed=2",
        "lazy.ts:4 current=1 allowed=0",
        "mutable.ts:6,10,14,16,18,20,23,29,30,30,39,43,46,48 current=14 allowed=0",
        "namespace.ts:4 current=1 allowed=0",
        "newRaw.ts:4 current=1 allowed=0",
        "spread.ts:7,8 current=2 allowed=0",
        "nested/new.ts:4,8,17 current=3 allowed=0",
        "total current=23 allowed=3",
      ]);
      writeFileSync(join(root, "capture.ts"), `
        import { request } from "./httpClient";
        let send = request;
        export function replace() { send = async () => {}; }
        export function call() { send("/unknown"); }
      `);
      expect(() => unparsedRequestChanges(root, previous)).toThrow(
        "capture.ts:5 unresolved request: external reassignment with unknown call order",
      );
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
