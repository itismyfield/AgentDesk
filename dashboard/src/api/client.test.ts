import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, sep } from "node:path";
import ts from "typescript";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { z } from "zod";
import unparsedRequestBaseline from "./unparsedRequestBaseline.json";

import { getAgentConversation, getAgentTurnRecord } from "./agentActivity";
import {
  getAgentDispatchedSessions,
  getAgentTimeline,
  getAgentTranscripts,
  getAuditLogs,
  getSkillRanking,
  onApiError,
  readCachedGet,
  request, requestUnchecked,
} from "./client";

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
      if (flow.size === 0) return;
      if (ts.isPropertyAccessExpression(node.parent) && node.parent.name === node) return;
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

function requestResolver(checker: ts.TypeChecker, target: ts.Symbol, definitionsAt: ReturnType<typeof indexDefinitions>) {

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

function hasResponseParser(checker: ts.TypeChecker, parser: ts.Expression): boolean {
  if (
    ts.isParenthesizedExpression(parser) ||
    ts.isAsExpression(parser) ||
    ts.isTypeAssertionExpression(parser) ||
    ts.isNonNullExpression(parser) ||
    ts.isSatisfiesExpression(parser)
  ) {
    return hasResponseParser(checker, parser.expression);
  }
  const callableParse = (type: ts.Type): boolean => {
    if (type.isUnion()) return type.types.every(callableParse);
    if (type.flags & (ts.TypeFlags.Any | ts.TypeFlags.Unknown | ts.TypeFlags.Never)) return false;
    return type.getCallSignatures().length > 0;
  };
  const hasParse = (type: ts.Type): boolean => {
    if (type.isUnion()) return type.types.every(hasParse);
    const member = type.getProperty("parse");
    return member !== undefined && callableParse(checker.getTypeOfSymbolAtLocation(member, parser));
  };
  return hasParse(checker.getTypeAtLocation(parser));
}

function productionFiles(root: string) {
  return ts.sys
    .readDirectory(
      root,
      [".ts", ".tsx", ".mts", ".cts"],
      ["**/__tests__/**", "**/test/**", "**/tests/**", "**/*.test.*", "**/*.spec.*"],
    )
    .filter((file) => !/\.d\.[cm]?ts$/.test(file));
}

function compileRequestTrees(examples: string[]) {
  const sources = productionFiles(join(import.meta.dirname, ".."));
  const program = ts.createProgram([...sources, ...examples], {
    target: ts.ScriptTarget.ES2022,
    jsx: ts.JsxEmit.ReactJSX,
    lib: ["lib.es2022.d.ts", "lib.dom.d.ts", "lib.dom.iterable.d.ts"],
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    paths: { "@/*": [join(import.meta.dirname, "../*")] },
    types: [],
    strictNullChecks: true,
  });
  const checker = program.getTypeChecker();
  const definitions = indexDefinitions(checker, [...sources, ...examples].map(file => program.getSourceFile(file)!));
  const generated = program.getSourceFile(join(import.meta.dirname, "generated/dashboardResponses.ts"))!;
  const responses = generated.statements.find(
    node => ts.isInterfaceDeclaration(node) && node.name.text === "DashboardResponses",
  )!;
  const responseKeys = new Set(checker.getTypeAtLocation(responses).getProperties().map(key => key.name));
  return { sources, program, checker, definitions, responseKeys };
}

type RequestBaseline = { files: Record<string, number>; total: number };

function unparsedRequests(
  { program, checker, definitions, responseKeys }: ReturnType<typeof compileRequestTrees>,
  root: string,
  files: string[],
  targets: string[],
) {
  const httpClient = program.getSourceFile(join(root, "httpClient.ts"));
  const moduleSymbol = httpClient && checker.getSymbolAtLocation(httpClient);
  const exports = moduleSymbol && checker.getExportsOfModule(moduleSymbol);
  const scans = targets.map(target => {
    const symbol = exports?.find(entry => entry.name === target);
    if (!symbol) throw new Error(`Missing httpClient.ts ${target} export`);
    return { target, resolve: requestResolver(checker, symbol, definitions), calls: new Map<string, number[]>() };
  });

  const sources = files.map((file) => {
    const source = program.getSourceFile(file);
    if (!source) throw new Error(`Cannot read API source ${file}`);
    return source;
  });
  for (const source of sources) {
    const file = relative(root, source.fileName).split(sep).join("/");
    const visit = (node: ts.Node): void => {
      ts.forEachChild(node, visit);
      if (!ts.isCallExpression(node)) return;
      for (const { target, resolve, calls } of scans) {
        const value = resolve(node.expression);
        if (value === "Other") continue;
        const parser = node.arguments[2];
        if (target === "request" && parser) {
          if (ts.isStringLiteralLike(parser) && responseKeys.has(parser.text)) continue;
          if (hasResponseParser(checker, parser)) continue;
        }
        const { line } = source.getLineAndCharacterOfPosition(node.getStart(source));
        if (value === "Unresolved") {
          throw new Error(
            `${file}:${line + 1} unresolved request: external reassignment with unknown call order`,
          );
        }
        const lines = calls.get(file) ?? [];
        lines.push(line + 1);
        calls.set(file, lines);
      }
    };
    visit(source);
  }
  return scans.map(scan => scan.calls);
}

function unparsedRequestChanges(calls: Map<string, number[]>, baseline: RequestBaseline) {
  const total = [...calls.values()].reduce((sum, lines) => sum + lines.length, 0);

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
  let project: ReturnType<typeof compileRequestTrees>;
  let fixtures: { root: string; examples: string[]; invalid: string; capture: string };

  beforeAll(() => {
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
        export function forward(parser: { parse(value: unknown): string }) { changing("/forward", {}, parser); }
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
        function forward(parser: { parse(value: unknown): string }) { return load("/forward", {}, parser); }
        function request(url: string) {}
        request("/local");
        api.requestWithErrorBody();
        const text = 'load("/string")';
        const { send: bound } = api;
        const client = { bound };
        client["bound"]("/bound");
      `);
      const examples = productionFiles(root);
      const invalid = join(root, "invalidParsers.ts");
      const capture = join(root, "capture.ts");
      writeFileSync(invalid, `
        import { request } from "./httpClient";
        declare const loose: any;
        declare const absent: { parse(value: unknown): string } | undefined;
        declare const optional: { parse?(value: unknown): string };
        request("/null", {}, null);
        request("/unsafe", {}, loose);
        request("/possibly-absent", {}, absent);
        request("/not-callable", {}, { parse: 0 });
        request("/optional-method", {}, optional);
        request("/parsed", {}, absent ?? { parse: String });
        request("/lying-cast", {}, undefined as unknown as { parse(value: unknown): string });
        request("/unsafe-cast", {}, undefined as any);
        request("/unknown-key", {}, "MissingResponse");
      `);
      writeFileSync(capture, `
        import { request } from "./httpClient";
        let send = request;
        export function replace() { send = async () => {}; }
        export function call() { send("/unknown"); }
      `);
      fixtures = { root, examples, invalid, capture };
      project = compileRequestTrees([...examples, invalid, capture]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, 30_000);

  it("keeps measured spans, zero values and partial legacy events in agent transcripts", async () => {
    const row = {
      id: 9, turn_id: "current", session_key: null, channel_id: null, agent_id: "a", provider: "claude",
      dispatch_id: null, kanban_card_id: null, dispatch_title: null, card_title: null, github_issue_number: null,
      user_message: "run", assistant_message: "", duration_ms: 70, created_at: "2026-11-20T09:00:00Z",
    };
    const event = { kind: "tool_result", span_id: "s", parent_span_id: "p", offset_ms: 4, exec_ms: 7, tokens: 0, queued_ms: 0, waiting_ms: 3 };
    const meta = { model: "test-model", cost_usd: 0, parent_turn_id: "root", child_turn_ids: ["child"] };
    vi.stubGlobal("fetch", async () => mockJsonResponse({ transcripts: [
      { ...row, ...meta, events: [event] },
      { ...row, id: 3, turn_id: "legacy", events: [{ kind: "assistant", content: "done" }] },
    ] }));
    const [current, legacy] = await getAgentTranscripts("a");
    expect(current).toMatchObject({ ...meta, events: [{ ...event, content: "", is_error: false }] });
    for (const key of Object.keys(meta)) expect(legacy).not.toHaveProperty(key);
    for (const key of ["exec_ms", "tokens", "queued_ms", "waiting_ms"]) expect(legacy.events[0]).not.toHaveProperty(key);
  });

  it("reads a page of a conversation by channel and cursor, with server times as UTC", async () => {
    const urls: string[] = [];
    const row = {
      id: 9, turn_id: "discord:1:2", session_key: null, channel_id: "1", agent_id: "a", provider: "claude",
      dispatch_id: null, kanban_card_id: null, dispatch_title: null, card_title: null, github_issue_number: null,
      user_message: "run", assistant_message: "done", duration_ms: 70, events: [], event_summary: { tools: 3, errors: 0, thinking: 1 },
    };
    vi.stubGlobal("fetch", async (url: string) => {
      urls.push(url);
      return mockJsonResponse(url.includes("?") ? { agent_id: "a", next_before: "c2", channels: [{ channel_id: "1", name: null, parent_channel_id: null, last_at: "2026-12-23T02:28:08Z" }], transcripts: [
        { ...row, created_at: "2026-12-23 02:28:08" }, { ...row, id: 8, created_at: "2026-12-23T11:28:08+09:00" },
      ] } : { ...row, created_at: "2026-12-23 02:28:08" });
    });
    const page = await getAgentConversation("a", { limit: 5, channelId: "1", before: "c1" });
    expect(page.transcripts.map((turn) => Date.parse(turn.created_at))).toEqual([Date.UTC(2026, 11, 23, 2, 28, 8), Date.UTC(2026, 11, 23, 2, 28, 8)]);
    expect(page).toMatchObject({ next_before: "c2", transcripts: [{ event_summary: { tools: 3 } }, {}] });
    await getAgentTurnRecord("a", "discord:1:2");
    expect(urls).toEqual(["/api/agents/a/transcripts?limit=5&events=summary&channel_id=1&before=c1", "/api/agents/a/transcripts/discord%3A1%3A2"]);
  });

  it("preserves dispatch decisions in timeline and audit rows without assigning them to sessions", async () => {
    const preferred = {
      policy_name: "intake_routing", hit_policy: "first_match",
      matched_rule_ids: ["preferred_label_match"],
      inputs: { target_instance_id: "worker-label", eligible_candidates: 2, preferred_labels: ["gpu"], requirements_checked: false },
    };
    const owner = {
      policy_name: "intake_routing", hit_policy: "first_match",
      matched_rule_ids: ["live_session_owner"],
      inputs: { target_instance_id: "worker-owner", requirements_checked: false },
    };
    const legacy = {
      policy_name: "capability_routing", hit_policy: "first_eligible",
      matched_rule_ids: ["eligible_candidate"], inputs: { eligible_candidates: 2 },
    };
    vi.stubGlobal("fetch", async (url: string) => mockJsonResponse(url.includes("/timeline") ? { events: [
      { id: "1", source: "dispatch", type: "routing", title: "Preferred", status: "selected", timestamp: 10, duration_ms: null, detail: { dispatch_id: "intake:1" }, decision_trace: preferred },
      { id: "2", source: "dispatch", type: "routing", title: "Owner", status: "selected", timestamp: 9, duration_ms: null, detail: { dispatch_id: "intake:2" }, decision_trace: owner },
      { id: "3", source: "session", type: "session", title: "Session", status: null, timestamp: null, duration_ms: null },
    ] } : { logs: [preferred, owner, legacy].map((decision_trace, index) => ({
      id: String(index), actor: "system:dispatch-routing-v1", action: "capability_route_selected",
      entity_type: "task_dispatch", entity_id: String(index), summary: "Assigned", created_at: 10, decision_trace,
    })) }));
    const [preferredRouting, ownerRouting, session] = await getAgentTimeline("a");
    expect(preferredRouting).toMatchObject({ source: "dispatch", detail: { dispatch_id: "intake:1" }, decision_trace: preferred });
    expect(ownerRouting).toMatchObject({ source: "dispatch", detail: { dispatch_id: "intake:2" }, decision_trace: owner });
    expect(ownerRouting.decision_trace?.inputs).not.toHaveProperty("eligible_candidates");
    expect(session).not.toHaveProperty("decision_trace");
    expect(await getAuditLogs(3, { entityType: "task_dispatch" })).toMatchObject([preferred, owner, legacy].map(decision_trace => ({ decision_trace })));
  });

  describe("dashboard request contracts", () => {
    let unchecked: Map<string, number[]>;
    let missing: Map<string, number[]>;

    beforeAll(() => {
      [unchecked, missing] = unparsedRequests(project, import.meta.dirname, project.sources, ["requestUnchecked", "request"]);
    }, 30_000);

    it("ratchets requests without response parsers per dashboard file and in total", () => {
      expect(unparsedRequestChanges(unchecked, unparsedRequestBaseline)).toEqual([]);
    });

    it("requires a generated response key or parser for every dashboard request", () => {
      expect(unparsedRequestChanges(missing, { files: {}, total: 0 })).toEqual([]);
    });
  });

  it("tracks aliases, re-exports, parser types and ambiguous request assignments", () => {
    const previous = {
      files: { "httpClient.ts": 1, "old.ts": 2 },
      total: 3,
    };
    const scan = (files: string[], baseline: RequestBaseline = { files: {}, total: 0 }) =>
      unparsedRequestChanges(unparsedRequests(project, fixtures.root, files, ["request"])[0], baseline);
    expect.soft(scan(fixtures.examples, previous)).toEqual([
      "old.ts:- current=0 allowed=2",
      "lazy.ts:4 current=1 allowed=0",
      "mutable.ts:6,10,14,16,18,20,23,29,30,30,39,43,46,48 current=14 allowed=0",
      "namespace.ts:4 current=1 allowed=0",
      "newRaw.ts:4 current=1 allowed=0",
      "spread.ts:7,8 current=2 allowed=0",
      "nested/new.ts:4,8,17 current=3 allowed=0",
      "total current=23 allowed=3",
    ]);
    expect(scan([fixtures.invalid])).toEqual([
      "invalidParsers.ts:6,7,8,9,10,12,13,14 current=8 allowed=0",
      "total current=8 allowed=0",
    ]);
    expect(() => scan([fixtures.capture])).toThrow(
      "capture.ts:5 unresolved request: external reassignment with unknown call order",
    );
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

    await expect(requestUnchecked("/api/failing", { maxRetries: 0 })).rejects.toThrow(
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

it("adapts the per-agent session row ID and heartbeat for the dashboard session model", async () => {
  const heartbeat = "2026-05-06T01:00:00+00:00";
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(mockJsonResponse({
    sessions: [{
      id: 7, session_key: null, agent_id: "agent-1", provider: "claude", status: "working",
      active_dispatch_id: null, model: null, tokens: 0, cwd: null, last_heartbeat: heartbeat,
      thread_channel_id: null, channel_id: null, thread_id: null, guild_id: null,
      channel_web_url: null, channel_deeplink_url: null, deeplink_url: null,
      thread_deeplink_url: null, kanban_card_id: null,
    }],
  })));
  expect(await getAgentDispatchedSessions("agent-1", { shareInflight: false }))
    .toMatchObject([{ id: "7", last_seen_at: Date.parse(heartbeat), status: "working" }]);
});
