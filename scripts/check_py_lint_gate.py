from __future__ import annotations

import argparse
import ast
import json
import os
import subprocess
import symtable
import tokenize
from collections import Counter, defaultdict
from io import BytesIO
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
BASELINE = "scripts/py_lint_baseline.json"
SCOPES = ("scripts", "tests")
COMPREHENSIONS = (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)


class Imports(ast.NodeVisitor):
    def __init__(self, table):
        self.table = self.root = table
        self.parents = {}
        self.tables = []
        self.qualname = []
        self.bindings = []
        self.used = set()
        self.index(table)
        for scope in self.tables:
            for symbol in scope.get_symbols():
                if symbol.is_referenced():
                    self.use(scope, symbol.get_name())

    def index(self, table):
        self.tables.append(table)
        for child in table.get_children():
            self.parents[child.get_id()] = table
            self.index(child)

    def owner(self, table, name):
        try:
            symbol = table.lookup(name)
        except KeyError:
            symbol = None
        if table.get_id() == self.root.get_id() or (symbol and symbol.is_global()):
            return self.root
        if symbol and symbol.is_local():
            return table
        parent = self.parents.get(table.get_id())
        while parent and parent.get_type() == "class":
            parent = self.parents.get(parent.get_id())
        return self.owner(parent or self.root, name)

    def use(self, table, name):
        self.used.add((self.owner(table, name).get_id(), name))

    def visit_Import(self, node):
        self.record(node, "import ")

    def visit_ImportFrom(self, node):
        if node.module != "__future__":
            self.record(node, f"from {'.' * node.level}{node.module or ''} import ")

    def record(self, node, prefix):
        for alias in node.names:
            if alias.name == "*":
                continue
            binding = alias.asname or alias.name.split(".", 1)[0]
            spelling = f"{prefix}{alias.name}" + (f" as {alias.asname}" if alias.asname else "")
            qualified = ".".join(self.qualname) or "<module>"
            identifier = (self.owner(self.table, binding).get_id(), binding)
            self.bindings.append((identifier, f"{qualified}: {spelling}", alias.lineno))

    def enter(self, node, kind):
        table = self.table
        child = next((scope for scope in table.get_children()
                      if scope.get_type() == kind and scope.get_name() == node.name
                      and scope.get_lineno() == node.lineno), None)
        if child is None:
            raise ValueError(f"{table.get_name()}:{node.lineno}: cannot resolve import scope {node.name}")
        self.table = child
        self.qualname.append(node.name)
        for statement in node.body:
            self.visit(statement)
        self.qualname.pop()
        self.table = table

    def visit_FunctionDef(self, node):
        for expression in (*node.decorator_list, *node.args.defaults, *node.args.kw_defaults):
            if expression is not None:
                self.visit(expression)
        for child in ast.walk(node.args):
            if isinstance(child, ast.arg):
                self.annotation(child.annotation)
        self.annotation(node.returns)
        self.annotation(self.parse_annotation(node.type_comment, "func_type"))
        self.enter(node, "function")

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_ClassDef(self, node):
        for expression in (*node.decorator_list, *node.bases, *(keyword.value for keyword in node.keywords)):
            self.visit(expression)
        self.enter(node, "class")

    def lexical_parent(self, table):
        while table.get_type() == "class":
            table = self.parents[table.get_id()]
        return table

    @staticmethod
    def assignment_expressions(root):
        pending = [root]
        names = set()
        while pending:
            node = pending.pop()
            if isinstance(node, ast.Lambda):
                pending.extend(default for default in
                               (*node.args.defaults, *node.args.kw_defaults) if default is not None)
            else:
                if isinstance(node, ast.NamedExpr):
                    names.add(node.target.id)
                pending.extend(ast.iter_child_nodes(node))
        return names

    def expression(self, node, table, shadow):
        if isinstance(node, ast.Name):
            if isinstance(node.ctx, ast.Load) and node.id not in shadow:
                self.use(table, node.id)
        elif isinstance(node, ast.Lambda):
            args = node.args
            for default in (*args.defaults, *args.kw_defaults):
                if default is not None:
                    self.expression(default, table, shadow)
            names = {arg.arg for arg in (*args.posonlyargs, *args.args, *args.kwonlyargs,
                                        args.vararg, args.kwarg) if arg is not None}
            self.expression(node.body, self.lexical_parent(table),
                            shadow | names | self.assignment_expressions(node.body))
        elif isinstance(node, COMPREHENSIONS):
            first, *rest = node.generators
            self.expression(first.iter, table, shadow)
            table = self.lexical_parent(table)
            shadow = shadow | {target.id for generator in node.generators for target in ast.walk(generator.target)
                               if isinstance(target, ast.Name) and isinstance(target.ctx, ast.Store)}
            for generator in rest:
                self.expression(generator.iter, table, shadow)
            for generator in node.generators:
                self.expression(generator.target, table, shadow)
                for condition in generator.ifs:
                    self.expression(condition, table, shadow)
            body = (node.key, node.value) if isinstance(node, ast.DictComp) else (node.elt,)
            for expression in body:
                self.expression(expression, table, shadow)
        else:
            for child in ast.iter_child_nodes(node):
                self.expression(child, table, shadow)

    def visit_Lambda(self, node):
        self.expression(node, self.table, frozenset())

    visit_ListComp = visit_Lambda
    visit_SetComp = visit_Lambda
    visit_DictComp = visit_Lambda
    visit_GeneratorExp = visit_Lambda

    @staticmethod
    def parse_annotation(text, mode):
        if text:
            try:
                return ast.parse(text, mode=mode, feature_version=11)
            except SyntaxError:
                pass
        return None

    def annotation(self, node):
        if isinstance(node, ast.Name):
            self.use(self.table, node.id)
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            self.annotation(self.parse_annotation(node.value, "eval"))
        elif isinstance(node, ast.Subscript):
            self.annotation(node.value)
            base = node.value
            name = base.id if isinstance(base, ast.Name) else getattr(base, "attr", None)
            if name == "Literal":
                return
            if name == "Annotated" and isinstance(node.slice, ast.Tuple):
                self.annotation(node.slice.elts[0])
            else:
                self.annotation(node.slice)
        elif node is not None:
            for child in ast.iter_child_nodes(node):
                self.annotation(child)

    def exports(self, target, value):
        if self.qualname or not isinstance(target, ast.Name) or target.id != "__all__":
            return
        if value is not None:
            for child in ast.walk(value):
                if isinstance(child, ast.Constant) and isinstance(child.value, str) and child.value.isidentifier():
                    self.use(self.root, child.value)

    def visit_Assign(self, node):
        for target in node.targets:
            self.exports(target, node.value)
        self.annotation(self.parse_annotation(node.type_comment, "eval"))
        self.generic_visit(node)

    def visit_AnnAssign(self, node):
        self.exports(node.target, node.value)
        self.annotation(node.annotation)
        self.generic_visit(node)

    def visit_AugAssign(self, node):
        self.exports(node.target, node.value)
        self.generic_visit(node)

    def visit_Expr(self, node):
        call = node.value
        if (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute)
                and call.func.attr in {"append", "extend"}):
            for arg in call.args:
                self.exports(call.func.value, arg)
        self.generic_visit(node)

    def unused(self):
        return [(key, line) for identifier, key, line in self.bindings if identifier not in self.used]


def scan(path, data):
    encoding, _ = tokenize.detect_encoding(BytesIO(data).readline)
    code = data.decode(encoding)
    tree = ast.parse(code, filename=path, feature_version=11, type_comments=True)
    compile(tree, path, "exec", dont_inherit=True)
    visitor = Imports(symtable.symtable(code, path, "exec"))
    visitor.visit(tree)
    return visitor.unused()


def git(root, *args, data=None):
    return subprocess.check_output(["git", "-C", str(root), *args], input=data, stderr=subprocess.PIPE)


def regular_sources(records):
    for row in records.split(b"\0"):
        if not row:
            continue
        fields, filename = row.split(b"\t", 1)
        mode, first, second = fields.split()
        if filename.endswith(b".py") and mode in {b"100644", b"100755"}:
            if first != b"blob" and second != b"0":
                raise ValueError(f"unmerged Python source: {filename!r}")
            yield filename.decode("utf-8"), second if first == b"blob" else first


def sources(root, revision=None):
    if revision is None:
        records = git(root, "ls-files", "--stage", "-z", "--", *SCOPES)
        for path, _ in regular_sources(records):
            source = root / path
            if source.is_symlink() or not source.resolve().is_relative_to(root):
                raise ValueError(f"{path}: refusing to read outside the checkout")
            yield path, source.read_bytes()
        return
    records = git(root, "ls-tree", "-r", "-z", revision, "--", *SCOPES)
    entries = list(regular_sources(records))
    batch = BytesIO(git(root, "cat-file", "--batch", data=b"".join(blob + b"\n" for _, blob in entries)))
    for path, blob in entries:
        header = batch.readline().split()
        if len(header) != 3 or header[:2] != [blob, b"blob"]:
            raise ValueError(f"{path}: unreadable source at {revision}")
        yield path, batch.read(int(header[2]))
        if batch.read(1) != b"\n":
            raise ValueError(f"{path}: incomplete source at {revision}")


def collect(files):
    unused = defaultdict(list)
    failures = []
    for path, data in files:
        try:
            for key, line in scan(path, data):
                unused[path, key].append(line)
        except (SyntaxError, UnicodeError) as error:
            line = getattr(error, "lineno", None) or 1
            detail = error.msg if isinstance(error, SyntaxError) else str(error)
            failures.append(f"{path}:{line}: syntax-error: {detail}")
        except ValueError as error:
            failures.append(f"{path}: {error}")
    return unused, failures


def counts(unused):
    return Counter({key: len(lines) for key, lines in unused.items()})


def baseline_text(unused):
    by_path = defaultdict(dict)
    for (path, key), number in counts(unused).items():
        by_path[path][key] = number
    return json.dumps(by_path, indent=2, sort_keys=True) + "\n"


def parse_baseline(text):
    data = json.loads(text)
    if (not isinstance(data, dict)
            or any(not path.startswith(("scripts/", "tests/")) or not path.endswith(".py")
                   or not isinstance(row, dict) or not row
                   or any(not key or type(n) is not int or n < 1 for key, n in row.items())
                   for path, row in data.items())):
        raise ValueError(f"invalid counts in {BASELINE}")
    return Counter({(path, key): n for path, row in data.items() for key, n in row.items()})


def resolve_base(root, configured):
    if configured:
        return git(root, "rev-parse", "--verify", "--end-of-options", f"{configured}^{{commit}}").decode().strip()
    try:
        return git(root, "merge-base", "HEAD", "refs/remotes/origin/main").decode().strip()
    except subprocess.CalledProcessError:
        return None


def prior_counts(root, base):
    if git(root, "ls-tree", "--name-only", base, "--", BASELINE):
        return parse_baseline(git(root, "show", f"{base}:{BASELINE}").decode())
    old, failures = collect(sources(root, base))
    if failures:
        raise ValueError("baseline source has syntax errors:\n" + "\n".join(failures))
    return counts(old)


def check(unused, baseline, prior):
    failures = []
    actual = counts(unused)
    for path, key in sorted(actual.keys() | baseline.keys()):
        item = path, key
        if actual[item] > baseline[item]:
            lines = ",".join(map(str, unused[item]))
            failures.append(f"{path}:{lines}: unused-import: {key} ({actual[item]} > {baseline[item]})")
        elif actual[item] < baseline[item]:
            failures.append(f"{path}: stale baseline: {key} ({actual[item]} < {baseline[item]})")
    if prior is not None:
        for path, key in sorted(baseline - prior):
            item = path, key
            failures.append(f"{path}: baseline increase: {key} ({prior[item]} -> {baseline[item]})")
    return failures


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--base-ref", default=os.environ.get("TEST_LANE_BASELINE_REF"))
    parser.add_argument("--measure", action="store_true")
    args = parser.parse_args()
    root = args.repo.resolve()
    try:
        base = resolve_base(root, args.base_ref)
        unused, failures = collect(sources(root, base if args.measure and args.base_ref else None))
        if args.measure and not failures:
            print(baseline_text(unused), end="")
            return 0
        if not args.measure:
            baseline = parse_baseline((root / BASELINE).read_text(encoding="utf-8"))
            failures += check(unused, baseline, prior_counts(root, base) if base else None)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        failures = [f"Python lint gate: {error}"]
    if failures:
        print(*failures, sep="\n")
        return 1
    print(f"Python lint PASS: {counts(unused).total()} baselined unused imports")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
