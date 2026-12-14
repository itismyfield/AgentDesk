import ts from "typescript";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const baselinePath = "dashboard/scripts/react-hooks-baseline.json";
const effect = new Map([
  ["useEffect", 0], ["useLayoutEffect", 0], ["useInsertionEffect", 0],
  ["useMemo", 0], ["useCallback", 0], ["useImperativeHandle", 1],
]);
const isHookName = (name) => /^use[A-Z0-9]/.test(name);
const named = (node) => node?.name && ts.isIdentifier(node.name) ? node.name.text : undefined;
const fn = (node) => node && ts.isFunctionLike(node);
const descend = (node, ancestor) => {
  for (let n = node; n; n = n.parent) if (n === ancestor) return true;
  return false;
};
function nearest(node, predicate) {
  for (let n = node?.parent; n; n = n.parent) if (predicate(n)) return n;
}

export function analyze(directory, snapshot) {
  const files = snapshot
    ? [...snapshot.keys()]
    : ts.sys.readDirectory(directory, [".ts", ".tsx"], ["**/node_modules"]);
  const options = { noResolve: true, noLib: true, types: [], jsx: ts.JsxEmit.Preserve };
  const host = ts.createCompilerHost(options, true);
  if (snapshot) {
    host.getSourceFile = (path, languageVersion) => {
      const text = snapshot.get(path.replaceAll("\\", "/"));
      return text === undefined ? undefined : ts.createSourceFile(path, text, languageVersion, true);
    };
  }
  const program = ts.createProgram(files.sort(), options, host);
  const checker = program.getTypeChecker();
  const findings = [];
  const symbol = (n) => ts.isShorthandPropertyAssignment(n.parent) && n.parent.name === n
    ? checker.getShorthandAssignmentValueSymbol(n.parent) : checker.getSymbolAtLocation(n);
  const declarations = (n) => symbol(n)?.declarations ?? [];
  const reactImport = (n) => declarations(n).find(d => {
    const declaration = nearest(d, ts.isImportDeclaration);
    return declaration?.moduleSpecifier.text === "react";
  });
  function hook(call) {
    const expr = call.expression;
    if (ts.isIdentifier(expr)) {
      const imported = reactImport(expr);
      const name = imported && ts.isImportSpecifier(imported)
        ? (imported.propertyName ?? imported.name).text : expr.text;
      if (isHookName(name) || (imported && name === "use")) return [name, !!imported];
    } else if (ts.isPropertyAccessExpression(expr)) {
      const react = !!reactImport(expr.expression);
      const name = expr.name.text;
      if ((react && (isHookName(name) || name === "use")) ||
          (ts.isIdentifier(expr.expression) && /^[A-Z]/.test(expr.expression.text) && isHookName(name)))
        return [name, react];
    }
    return [];
  }
  function ownerName(owner) {
    if (!owner) return "";
    if (named(owner)) return named(owner);
    let n = owner.parent;
    while (n && (ts.isParenthesizedExpression(n) || ts.isAsExpression(n))) n = n.parent;
    if (n && (ts.isVariableDeclaration(n) || ts.isPropertyAssignment(n))) return named(n) ?? "";
    if (n && ts.isExportAssignment(n)) return "Default";
    if (n && ts.isCallExpression(n)) {
      const e = n.expression;
      const wrapper = ts.isIdentifier(e) ? e.text : ts.isPropertyAccessExpression(e) ? e.name.text : "";
      if (wrapper === "memo" || wrapper === "forwardRef") return named(n.parent) ?? "Wrapped";
    }
    return owner.modifiers?.some(m => m.kind === ts.SyntaxKind.DefaultKeyword) ? "Default" : "";
  }
  function exits(node) {
    if (fn(node)) return false;
    if (ts.isReturnStatement(node) || ts.isThrowStatement(node)) return true;
    if (ts.isTryStatement(node) && node.catchClause) {
      return exits(node.catchClause) || (!!node.finallyBlock && exits(node.finallyBlock));
    }
    return !!ts.forEachChild(node, n => exits(n) || undefined);
  }
  function conditional(call, owner, use) {
    for (let n = call; n && n !== owner; n = n.parent) {
      const p = n.parent;
      if (!p) break;
      if (ts.isCatchClause(p) || (ts.isTryStatement(p) && p.tryBlock === n)) return true;
      if (use) continue;
      if (ts.isIterationStatement(p, false) || ts.isCaseClause(p) || ts.isDefaultClause(p)
          || ((ts.isIfStatement(p) || ts.isConditionalExpression(p)) && p.expression !== n && p.condition !== n)
          || (ts.isBinaryExpression(p) && p.right === n && ["&&", "||", "??", "&&=", "||=", "??="].includes(p.operatorToken.getText()))
          || ((ts.isCallExpression(p) || ts.isElementAccessExpression(p)) && ts.isOptionalChain(p) && p.expression !== n)) return true;
      if (ts.isBlock(p)) {
        const index = p.statements.indexOf(n);
        if (index > 0 && p.statements.slice(0, index).some(exits)) return true;
      }
    }
    return false;
  }
  function reference(id) {
    const p = id.parent;
    if ((ts.isPropertyAccessExpression(p) && p.name === id) ||
        (p.name === id && !ts.isShorthandPropertyAssignment(p)) ||
        ((ts.isBindingElement(p) || ts.isImportSpecifier(p)) && p.propertyName === id) ||
        ts.isLabeledStatement(p) || ts.isBreakOrContinueStatement(p)) return false;
    return true;
  }
  const transparent = (n) => n && (ts.isParenthesizedExpression(n) || ts.isAsExpression(n) ||
    ts.isNonNullExpression(n) || ts.isSatisfiesExpression(n) || ts.isTypeAssertionExpression(n) ||
    ts.isExpressionWithTypeArguments(n));
  const unwrap = (n) => {
    while (transparent(n)) n = n.expression;
    return n;
  };
  const outerExpression = (n) => {
    while (transparent(n.parent) && n.parent.expression === n) n = n.parent;
    return n;
  };
  function pathOf(raw) {
    const n = unwrap(raw);
    if (ts.isIdentifier(n)) return { id: n, parts: [n.text] };
    if (ts.isPropertyAccessExpression(n) || ts.isElementAccessExpression(n)) {
      const access = ts.isPropertyAccessExpression(n) ? n.name : n.argumentExpression;
      if (ts.isElementAccessExpression(n) && !ts.isStringLiteralLike(access) && !ts.isNumericLiteral(access)) return;
      const base = pathOf(n.expression);
      if (base) return { id: base.id, parts: [...base.parts, access.text] };
    }
  }
  function reactive(node, owner, checking = new Set()) {
    const reads = [];
    function visit(n) {
      if (ts.isTypeNode(n) && (!ts.isExpressionWithTypeArguments(n) || ts.isHeritageClause(n.parent))) return;
      if (ts.isIdentifier(n) && reference(n)) {
        const sym = symbol(n);
        const ds = sym?.declarations ?? [];
        if (ds.some(d => descend(d, owner)) && ds.every(d => !descend(d, node)) &&
            !stable(sym, owner, checking)) {
          let access = outerExpression(n);
          let next = access.parent;
          while (next && (ts.isPropertyAccessExpression(next) || ts.isElementAccessExpression(next)) &&
                  next.expression === access && pathOf(next)) {
            const member = outerExpression(next);
            if (member.parent && ts.isCallExpression(member.parent) &&
                member.parent.expression === member) break;
            access = member;
            next = member.parent;
          }
          reads.push({ sym, parts: pathOf(access).parts });
        }
      }
      ts.forEachChild(n, visit);
    }
    visit(node);
    return reads;
  }
  function stable(sym, owner, checking) {
    const d = sym?.valueDeclaration;
    if (!d) return false;
    let value = d;
    let tuple;
    if (ts.isBindingElement(d) && ts.isArrayBindingPattern(d.parent)) {
      tuple = d.parent.elements.indexOf(d);
      value = d.parent.parent;
    }
    if (ts.isVariableDeclaration(value) && (value.parent.flags & ts.NodeFlags.Const)) {
      const init = unwrap(value.initializer);
      if (!init) return false;
      if (tuple === undefined && (ts.isStringLiteralLike(init) || ts.isNumericLiteral(init) ||
          [ts.SyntaxKind.TrueKeyword, ts.SyntaxKind.FalseKeyword, ts.SyntaxKind.NullKeyword].includes(init.kind))) return true;
      if (ts.isCallExpression(init)) {
        const [name, react] = hook(init);
        if (react && ((tuple === undefined && ["useRef", "useEffectEvent"].includes(name)) ||
          (tuple === 1 && ["useState", "useReducer", "useTransition", "useActionState"].includes(name)))) return true;
      }
      value = init;
    }
    if (!fn(value) || checking.has(sym)) return false;
    checking.add(sym);
    const result = reactive(value, owner, checking).length === 0;
    checking.delete(sym);
    return result;
  }
  for (const sf of program.getSourceFiles()) {
    if (sf.isDeclarationFile || /(?:\.test|\.spec)\.[jt]sx?$/.test(sf.fileName)) continue;
    const file = relative(directory, sf.fileName).replaceAll("\\", "/");
    function visit(n) {
      if (ts.isCallExpression(n)) {
        const [name, react] = hook(n);
        if (name) {
          const owner = nearest(n, fn);
          const scope = ownerName(owner);
          const report = (rule, detail) => findings.push({
            key: JSON.stringify([file, scope, rule, name, detail]), file, rule, name, detail,
            line: sf.getLineAndCharacterOfPosition(n.getStart(sf)).line + 1,
          });
          if (!owner || (!/^[A-Z]/.test(scope) && !isHookName(scope)) ||
              owner.modifiers?.some(m => m.kind === ts.SyntaxKind.AsyncKeyword) ||
              ts.isMethodDeclaration(owner) || ts.isClassLike(owner.parent) ||
              conditional(n, owner, name === "use"))
            report("rules-of-hooks", "hook outside an unconditional render path");
          if (react && owner && effect.has(name)) {
            const index = effect.get(name);
            const original = unwrap(n.arguments[index]);
            const deps = unwrap(n.arguments[index + 1]);
            if (original && !deps && (name === "useMemo" || name === "useCallback")) {
              report("exhaustive-deps", "dependency list is missing");
            } else if (original && deps) {
              if (!ts.isArrayLiteralExpression(deps) || deps.elements.some(ts.isSpreadElement)) {
                report("exhaustive-deps", "dependency list is not a static array");
              } else {
                const d = ts.isIdentifier(original) ? symbol(original)?.valueDeclaration : undefined;
                const callback = d && ts.isFunctionDeclaration(d) ? d
                  : d && ts.isVariableDeclaration(d) && fn(unwrap(d.initializer)) ? unwrap(d.initializer) : original;
                const listed = deps.elements.map(pathOf).filter(Boolean);
                const missing = new Set();
                for (const {sym, parts} of reactive(callback, owner)) {
                  if (!listed.some(dep => symbol(dep.id) === sym &&
                    dep.parts.length <= parts.length && dep.parts.every((part, i) => part === parts[i])))
                    missing.add(parts.slice(1).reduce((text, part) =>
                      /^[A-Za-z_$][\w$]*$/.test(part) ? text + "." + part : text + "[" + JSON.stringify(part) + "]",
                      parts[0]));
                }
                for (const dep of missing) report("exhaustive-deps", dep);
              }
            }
          }
        }
      }
      ts.forEachChild(n, visit);
    }
    visit(sf);
  }
  return findings;
}

export function counts(findings) {
  const count = new Map();
  for (const {key} of findings) count.set(key, (count.get(key) ?? 0) + 1);
  return Object.fromEntries([...count].sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0));
}

export function check(findings, baseline) {
  const seen = new Map();
  return findings.filter(({key}) => {
    const count = (seen.get(key) ?? 0) + 1;
    seen.set(key, count);
    return count > (Object.hasOwn(baseline, key) ? baseline[key] : 0);
  });
}

function git(args, input) {
  return execFileSync("git", args, {cwd: root, input, maxBuffer: 64 * 1024 * 1024});
}

export function measureBase(ref) {
  const sha = git(["rev-parse", "--verify", "--end-of-options", ref + "^{commit}"]).toString().trim();
  if (git(["ls-tree", "--name-only", "--full-tree", sha, "--", baselinePath]).length) {
    return parseBaseline(git(["show", sha + ":" + baselinePath]).toString());
  }
  const folder = "dashboard/src";
  const entries = git(["ls-tree", "-r", "-z", "--full-tree", sha, "--", folder]).toString()
    .split("\0").filter(Boolean).flatMap(entry => {
      const [, mode, oid, path] = /^([0-9]+) blob ([0-9a-f]+)\t(.+)$/s.exec(entry) ?? [];
      return (mode === "100644" || mode === "100755") && /\.tsx?$/.test(path)
        ? [[resolve(root, path.slice("dashboard/".length)).replaceAll("\\", "/"), oid]] : [];
    });
  if (entries.length === 0) throw new Error("Dashboard baseline source tree is missing");
  const batch = git(["cat-file", "--batch"], entries.map(([, oid]) => oid + "\n").join(""));
  let offset = 0;
  const snapshot = new Map();
  for (const [path, oid] of entries) {
    const end = batch.indexOf(10, offset);
    const [id, type, size] = batch.toString("ascii", offset, end).split(" ");
    const limit = end + 1 + Number(size);
    if (end < 0 || id !== oid || type !== "blob" || batch[limit] !== 10)
      throw new Error("Invalid dashboard baseline source: " + path);
    snapshot.set(path, batch.toString("utf8", end + 1, limit));
    offset = limit + 1;
  }
  return counts(analyze(resolve(root, "src"), snapshot));
}

function parseBaseline(text) {
  const baseline = JSON.parse(text);
  if (!baseline || typeof baseline !== "object" || Array.isArray(baseline) ||
      Object.values(baseline).some(n => !Number.isSafeInteger(n) || n < 1))
    throw new Error("Invalid React hooks baseline");
  return baseline;
}

export function baselineErrors(baseline, measured, previous) {
  const errors = [];
  for (const [key, count] of Object.entries(baseline)) {
    if ((measured[key] ?? 0) < count) errors.push("Stale React hooks baseline: " + key);
    if (previous && count > (previous[key] ?? 0)) errors.push("React hooks baseline increased: " + key);
  }
  return errors;
}

function main() {
  const baseline = parseBaseline(readFileSync(resolve(root, "scripts/react-hooks-baseline.json"), "utf8"));
  const findings = analyze(resolve(root, "src"));
  const ref = process.env.TEST_LANE_BASELINE_REF;
  const failures = check(findings, baseline);
  const invalid = baselineErrors(baseline, counts(findings), ref ? measureBase(ref) : undefined);
  for (const f of failures) console.error(`src/${f.file}:${f.line}: react-hooks/${f.rule} (${f.name}): ${f.detail}`);
  for (const error of invalid) console.error(error);
  if (failures.length || invalid.length) process.exitCode = 1;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
