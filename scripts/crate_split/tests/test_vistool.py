"""vistool: recorded rustc diagnostics -> definition + modifier, residue classes, glob safety, probe isolation.

`fixtures/vistool/mini` is a one-crate tree that partition.json splits into LOW (core, services::store) and
HIGH. diags-vis.json holds every visibility diagnostic a shadow run of it produced (paths under `<PROBE>/`);
diags-residue.json holds the residue a variant with a hard cut, a foreign impl and a test-only item produced.
The end-to-end case runs the real tool on a throwaway copy outside the repository (cargo required).
"""

import contextlib
import copy
import io
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import vistool  # noqa: E402
import vistool_real  # noqa: E402
import vistool_testcfg  # noqa: E402
import vis_replay  # noqa: E402

FX = HERE / "fixtures" / "vistool"
MINI = FX / "mini"
UPPER = Path("/nonexistent-vistool-upper")
MINI_HIGH = ["(root)", "app", "services", "services::web"]


def load(name):
    text = (FX / name).read_text("utf-8").replace("<PROBE>/lower", str(MINI)).replace("<PROBE>/upper", str(UPPER))
    diags = json.loads(text)
    for d in diags:
        d["_root"] = str(MINI if d["_side"] == "lower" else UPPER)
    return diags


def line_of(rel, text):
    lines = (MINI / rel).read_text("utf-8").split("\n")
    return next(i for i, l in enumerate(lines, 1) if l.strip() == text)


class Mini:
    layout = None

    @classmethod
    def get(cls):
        if cls.layout is None:
            cls.layout = vistool.Layout(MINI, vistool.load_partition(MINI / "partition.json"), "LOW")
        return cls.layout


def widener():
    return vistool.Widener(Mini.get(), MINI, UPPER), vistool.Resolver(MINI, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")


def leak(descr, name, rel, text):
    """rustc's E0446 as the KRX shadow run recorded it on `impl FromStr for IntakeOutboxStatus { type Err = .. }`:
    the primary span is the associated type, the labelled one the declaration of the type it leaks."""
    at = text if isinstance(text, int) else line_of(rel, text)
    return {"level": "error", "code": {"code": "E0446"}, "message": f"{descr} type `{name}` in public interface",
            "children": [], "spans": [
                {"is_primary": True, "file_name": rel, "line_start": at + 3, "line_end": at + 3, "label": f"can't leak {descr} type"},
                {"is_primary": False, "file_name": rel, "line_start": at, "line_end": at, "label": f"`{name}` declared as {descr}"}]}


# message -> (file, declaration line as written, widened line)
EXPECTED = {
    "struct `Config` is private": ("src/core.rs", "pub(crate) struct Config {", "pub struct Config {"),
    "module `util` is private": ("src/core.rs", "pub(crate) mod util;", "pub mod util;"),
    "function `helper` is private": ("src/core.rs", "pub(crate) fn helper() -> u32 {", "pub fn helper() -> u32 {"),
    "struct `Thing` is private": ("src/services/store.rs", "pub(super) struct Thing {", "pub struct Thing {"),
    "tuple struct constructor `Shared` is private": ("src/core/util.rs", "pub(crate) struct Shared(pub(crate) u32);",
                                                     "pub(crate) struct Shared(pub u32);"),
    "cannot initialize a tuple struct which contains private fields": (
        "src/core.rs", "pub(crate) struct Id(pub(crate) u32);", "pub(crate) struct Id(pub u32);"),
    "method `limit` is private": ("src/core.rs", "pub(crate) fn limit(&self) -> u32 {", "    pub fn limit(&self) -> u32 {"),
    "associated function `new` is private": ("src/core.rs", "pub(crate) fn new(name: &str) -> Self {",
                                             "    pub fn new(name: &str) -> Self {"),
    "field `limit` of struct `Config` is private": ("src/core.rs", "pub(crate) limit: u32,", "    pub limit: u32,"),
    "field `0` of struct `core::util::Shared` is private": (
        "src/core/util.rs", "pub(crate) struct Shared(pub(crate) u32);", "pub(crate) struct Shared(pub u32);"),
    "field `lo` of struct `Span` is private": ("src/core.rs", "pub(crate) lo: u32,", "    pub lo: u32,"),
    "`Shared` is only public within the crate, and cannot be re-exported outside": (
        "src/core/util.rs", "pub(crate) struct Shared(pub(crate) u32);", "pub struct Shared(pub(crate) u32);"),
    "type `Token` is more private than the item `make_token`": ("src/core.rs", "pub(crate) struct Token;",
                                                               "pub struct Token;"),
}


# The E0364 was recorded once its `pub use` line had been widened; the source here is still the original,
# so resolving it also widens that line.
EXTRA = {"`Shared` is only public within the crate, and cannot be re-exported outside": (
    "src/core.rs", "pub(crate) use self::util::Shared;", "pub use self::util::Shared;")}


def mismatches():
    """Rows of EXPECTED the resolver gets wrong (an empty list is a pass)."""
    w, r = widener()
    by_msg = {d["message"]: d for d in load("diags-vis.json")}
    bad = []
    for msg, (rel, before, after) in sorted(EXPECTED.items()):
        d = by_msg[msg]
        edits, outcome = w.resolve(d, r, Path(d["_root"]))
        got = {k: vistool.apply_op(w.lines(k[0])[k[1]], op) for k, op in edits.items()}
        want = {(rel, line_of(rel, before) - 1): after}
        if msg in EXTRA:
            xrel, xbefore, xafter = EXTRA[msg]
            want[(xrel, line_of(xrel, xbefore) - 1)] = xafter
        if outcome != "edit" or got != want:
            bad.append((msg, outcome, edits))
    return bad


class RecordedDiagnostics(unittest.TestCase):
    def test_every_recorded_code_is_present(self):
        codes = {(d["code"] or {}).get("code") for d in load("diags-vis.json")}
        self.assertLessEqual({"E0603", "E0624", "E0616", "E0451", "E0364", "E0423", "E0532", "private_interfaces"}, codes)

    def test_definition_and_modifier_per_code(self):
        self.assertEqual(mismatches(), [])

    def test_e0616_without_span_needs_a_unique_struct(self):
        w, r = widener()
        d = next(d for d in load("diags-vis.json") if d["message"] == "field `x` of struct `Point` is private")
        self.assertIsNone(vistool.definition_span(d))
        with mock.patch.object(w, "unique_struct", return_value=[("src/core.rs", 1), ("src/core/util.rs", 0)]):
            edits, outcome = w.resolve(d, r, UPPER)
        self.assertEqual(edits, {})
        self.assertEqual(outcome[0], "unresolved")
        self.assertIn("defined 2 times", outcome[1])
        # VIS-KE round 8: of two same-named structs, the one that has the field widens it (SnapshotV2).
        with mock.patch.object(w, "unique_struct", return_value=[("src/core.rs", 21), ("src/core.rs", 26)]):
            self.assertEqual(w.resolve(d, r, UPPER)[1], "edit")

    def test_e0532_pointing_into_upper_is_not_edited(self):
        w, r = widener()
        d = next(d for d in load("diags-vis.json") if (d["code"] or {}).get("code") == "E0532")
        edits, outcome = w.resolve(d, r, UPPER)
        self.assertEqual(edits, {})
        self.assertNotEqual(outcome, "edit")

    def test_same_input_same_patch(self):
        patches = []
        for seed in (1, 2, 3):
            diags = [d for d in load("diags-vis.json") if vistool.is_vis(d) or d["_side"] == "lower"]
            random.Random(seed).shuffle(diags)
            w, r = widener()
            ops = {}
            for d in diags:
                edits, outcome = w.resolve(d, r, Path(d["_root"]))
                if outcome == "edit":
                    for key, op in edits.items():
                        ops.setdefault(key, set()).add(op)
            for (rel, i), group in ops.items():  # Widener.apply would also write the probe copies
                w.lines(rel)[i] = vistool.apply_ops(w.lines(rel)[i], group)
            patches.append(vistool.unified_patch(w.original, w.text))
        self.assertEqual(len(set(patches)), 1)
        self.assertIn("+pub struct Config {", patches[0])
        # Shared gets both the E0364 item widening and the constructor's field widening on one line.
        self.assertIn("+pub struct Shared(pub u32);", patches[0])

    def test_residue_classes(self):
        w, r = widener()
        restricted = vistool.restricted_defs(Mini.get(), w.lines)
        got = {}
        for d in load("diags-residue.json"):
            if vistool.is_vis(d) or (d["code"] or {}).get("code") in vistool.VIS_LINTS:
                got[d["message"][:30]] = w.resolve(d, r, Path(d["_root"]))[1][0]
            else:
                got[d["message"][:30]] = vistool.classify_residue(d, restricted)
        self.assertEqual(got, {
            "mismatched types": "cut_residue",
            "cannot define inherent `impl` ": "impl_residue",
            "cannot find function `fixture_": "test_cfg",
            "type `Widget` is more private ": "cut_residue",
            "method `doubled` is private": "cut_residue",
        })

    def test_glob_hidden_and_macro_paths(self):
        restricted = {"helper": [False], "fixture_value": [True]}
        hidden = {"code": {"code": "E0425"}, "message": "cannot find function `helper` in this scope", "_test": True}
        test_only = {"code": {"code": "E0425"}, "message": "cannot find function `fixture_value` in this scope",
                     "_test": True}
        macro = {"code": None, "message": "cannot find macro `log_queue` in module `crate`"}
        self.assertEqual(vistool.classify_residue(hidden, restricted), "glob_hidden")
        self.assertEqual(vistool.classify_residue(test_only, restricted), "test_cfg")
        self.assertEqual(vistool.classify_residue(macro, restricted), "macro_path")
        exported = {"code": {"code": "E0433"}, "message": "failed to resolve: could not find `log_q` in the crate root"}
        self.assertEqual(vistool.classify_residue(exported, {"log_q": ["macro"]}), "macro_path")
        self.assertEqual(vistool.classify_residue({"code": {"code": "E0408"}, "message": "variable `Modal` is not "
                                                   "bound in all patterns"}, restricted), "glob_hidden")
        self.assertEqual(vistool.classify_residue({"code": {"code": "E0599"}, "message": "x", "_test": False},
                                                  restricted), "unclassified")

    def glob_follow(self, sources, sides=None):
        """resolve() of `struct Deep is private` whose note points at line 1 of src/a/mod.rs."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {}
            for rel, text in sources.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text)
                files[rel] = tuple(Path(rel).with_suffix("").parts[1:])
                if files[rel][-1] == "mod":
                    files[rel] = files[rel][:-1]
            by_module = {m: f for f, m in files.items()}
            layout = SimpleNamespace(
                crate="LOW", x_files=set(files), module_at=lambda rel, line: files[rel],
                side_of=lambda rel, line=None: (sides or {}).get(rel, "x"),
                locate=lambda m: (by_module[m], 1, 10 ** 9) if m in by_module else None)
            w = vistool.Widener(layout, root, UPPER)
            r = vistool.Resolver(root, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")
            diag = {"code": {"code": "E0603"}, "message": "struct `Deep` is private", "spans": [],
                    "children": [{"message": "the struct `Deep` is defined here",
                                  "spans": [{"file_name": str(root / "src/a/mod.rs"), "line_start": 1, "line_end": 1}]}]}
            return w.resolve(diag, r, UPPER)

    def lower_reexport(self, sources, name, line, sides=None):
        """resolve() of lower's E0364 `name is only public within the crate` at src/a/mod.rs:`line`."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {}
            for rel, text in sources.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text)
                files[rel] = tuple(Path(rel).with_suffix("").parts[1:])
                if files[rel][-1] == "mod":
                    files[rel] = files[rel][:-1]
            by_module = {m: f for f, m in files.items()}
            layout = SimpleNamespace(
                crate="LOW", x_files=set(files), module_at=lambda rel, line: files[rel],
                side_of=lambda rel, line=None: (sides or {}).get(rel, "x"),
                locate=lambda m: (by_module[m], 1, 10 ** 9) if m in by_module else None)
            w = vistool.Widener(layout, root, UPPER)
            r = vistool.Resolver(root, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")
            diag = {"level": "error", "code": {"code": "E0364"},
                    "message": f"`{name}` is only public within the crate, and cannot be re-exported outside",
                    "children": [], "spans": [{"is_primary": True, "file_name": str(root / "src/a/mod.rs"),
                                               "line_start": line, "line_end": line}]}
            return w.resolve(diag, r, root, "lower", "probe_lower")

    def test_lower_reexport_through_an_imported_module_name(self):
        # VIS-KE round 2: `use crate::services::dispatches::notify_recovery;` then the widened
        # `pub use notify_recovery::{..};` (reconcile.rs). `notify_recovery` is this module's import, not
        # another crate: the `pub(crate) fn` behind it widens, and lower's E0364 is an edit, not a lower error.
        got = self.lower_reexport({"src/a/mod.rs": "use crate::b::inner;\n\npub use inner::{Deep, Other};\n",
                                   "src/b/mod.rs": "pub(crate) mod inner;\n",
                                   "src/b/inner.rs": "pub(crate) fn Other() {}\npub(crate) async fn Deep() {}\n"},
                                  "Deep", 3)
        self.assertEqual(got, ({("src/b/inner.rs", 1): ("item",)}, "edit"))
        # The imported module in an above file is still cut residue: no `pub use` of an above item.
        above = self.lower_reexport({"src/a/mod.rs": "use crate::b::inner;\npub use inner::Deep;\n",
                                     "src/b/inner.rs": "pub(crate) fn Deep() {}\n"}, "Deep", 2,
                                    sides={"src/b/inner.rs": "above"})
        self.assertEqual((above[0], above[1][0]), ({}, "cut_residue"))

    def test_task_local_statics_behind_a_private_glob_of_their_module(self):
        # VIS-KE round 9: owner_input.rs has a private `use ..::*;`, which the candidate scan takes, so the
        # one-line `tokio::task_local! { pub(crate) static OWNER .. }` behind `use super::{OWNER, ..}` was missed.
        src = {"src/a/mod.rs": "pub use self::b::{OWNER, REJECTION};\nmod b;\n",
               "src/a/b.rs": "use std::cell::*;\ntokio::task_local! { pub(crate) static OWNER: u32; }\n"
                             "tokio::task_local! { pub(crate) static REJECTION: u32; }\n"}
        for name, line in (("OWNER", 1), ("REJECTION", 2)):
            self.assertEqual(self.lower_reexport(src, name, 1), ({("src/a/b.rs", line): ("item",)}, "edit"))

    def test_private_interface_of_an_associated_type_widens_its_trait(self):
        # VIS-KE round 5 iter 3: `associated type TurnStopPort::Shared is more private than ..` points at
        # `type Shared: ..;` inside the trait body. A trait item takes no visibility (E0449): the trait widens.
        src = ("pub(crate) trait Port: Send {\n    type Shared: Send;\n    fn go(&self);\n}\n"
               "pub(crate) struct Real;\nimpl Port for Real {\n    type Shared = u32;\n    fn go(&self) {}\n}\n"
               "impl Real {\n    pub(crate) fn own(&self) -> u32 {\n        0\n    }\n}\n")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src/a").mkdir(parents=True)
            (root / "src/a/mod.rs").write_text(src)
            layout = SimpleNamespace(crate="LOW", x_files={"src/a/mod.rs"}, module_at=lambda rel, line: ("a",),
                                     side_of=lambda rel, line=None: "x",
                                     locate=lambda m: ("src/a/mod.rs", 1, 10 ** 9) if m == ("a",) else None)
            w = vistool.Widener(layout, root, UPPER)
            r = vistool.Resolver(root, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")

            def lint(what, line):
                return {"level": "warning", "code": {"code": "private_interfaces"},
                        "message": f"{what} is more private than the item `run`",
                        "spans": [{"is_primary": True, "file_name": str(root / "src/a/mod.rs"), "line_start": 1,
                                   "line_end": 1, "label": "function `run` is reachable at visibility `pub`"}],
                        "children": [{"message": f"but {what} is only usable at visibility `pub(crate)`",
                                      "spans": [{"file_name": str(root / "src/a/mod.rs"), "line_start": line,
                                                 "line_end": line}]}]}

            got = w.resolve(lint("associated type `Port::Shared`", 2), r, root, "lower", "probe_lower")
            self.assertEqual(got, ({("src/a/mod.rs", 0): ("item",)}, "edit"))
            # The trait's own lint still edits the trait line, and an impl's item line is never edited.
            self.assertEqual(w.resolve(lint("trait `Port`", 1), r, root, "lower", "probe_lower"),
                             ({("src/a/mod.rs", 0): ("item",)}, "edit"))
            impl = w.resolve(lint("associated type `Real::Shared`", 7), r, root, "lower", "probe_lower")
            self.assertEqual((impl[0], impl[1][0]), ({}, "unresolved"))
            # An inherent `impl Real` item carries its own visibility, so it is edited where it stands.
            self.assertEqual(w.resolve(lint("method `Real::own`", 11), r, root, "lower", "probe_lower"),
                             ({("src/a/mod.rs", 10): ("item",)}, "edit"))

    def test_lower_e0446_from_an_above_impl_widens_the_above_type(self):
        # VIS-KE round 6: X's `TurnStopPort` is `pub`; an above `impl TurnStopPort for HealthRegistry
        # { type Shared = SharedData; }` leaks the above `pub(crate) struct SharedData` (E0446 in lower). The
        # type its "declared as crate-private" span names widens; an X interface leaking it stays cut residue.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {"src/a/mod.rs": "pub trait Port {\n    type Shared;\n}\npub fn run() -> crate::up::Data { todo!() }\n",
                     "src/up/mod.rs": "pub(crate) struct Data;\nimpl crate::a::Port for Data {\n    type Shared = Data;\n}\n"}
            for rel, text in files.items():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text(text)
            mods = {"src/a/mod.rs": ("a",), "src/up/mod.rs": ("up",)}
            layout = SimpleNamespace(crate="LOW", x_files={"src/a/mod.rs"}, module_at=lambda rel, line: mods[rel],
                                     side_of=lambda rel, line=None: "x" if rel == "src/a/mod.rs" else "above",
                                     locate=lambda m: next(((f, 1, 10 ** 9) for f, mm in mods.items() if mm == m), None))
            w = vistool.Widener(layout, root, UPPER)
            r = vistool.Resolver(root, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")

            def leak_at(rel, line, code="E0446"):
                return {"level": "error", "code": {"code": code}, "message": "crate-private type `Data` in public interface",
                        "children": [], "spans": [
                            {"is_primary": True, "file_name": str(root / rel), "line_start": line, "line_end": line,
                             "label": "can't leak crate-private type"},
                            {"is_primary": False, "file_name": str(root / "src/up/mod.rs"), "line_start": 1,
                             "line_end": 1, "label": "`Data` declared as crate-private"}]}

            self.assertEqual(w.resolve(leak_at("src/up/mod.rs", 3), r, root, "lower", "probe_lower"),
                             ({("src/up/mod.rs", 0): ("item",)}, "edit"))
            x_leak = w.resolve(leak_at("src/a/mod.rs", 4), r, root, "lower", "probe_lower")
            self.assertEqual((x_leak[0], x_leak[1][0]), ({}, "cut_residue"))
            # Upper reports keep the old rule: an above declaration is never widened for them.
            up = w.resolve(leak_at("src/up/mod.rs", 3), r, root, "upper", "probe_lower")
            self.assertEqual((up[0], up[1][0]), ({}, "cut_residue"))

    def test_resume_keeps_an_above_edit_and_refuses_another_crates(self):
        # VIS-KE round 8: round 7 widened the above `ProviderChannelStop` (an above impl's leak); preload must
        # take that recorded edit back, while a line in a prior crate or outside the partition still stops it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel in ("src/a/mod.rs", "src/up/mod.rs", "src/old/mod.rs"):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text("pub(crate) struct T;\n")
            sides = {"src/a/mod.rs": "x", "src/up/mod.rs": "above", "src/old/mod.rs": "prior"}
            layout = SimpleNamespace(crate="LOW", x_files={"src/a/mod.rs"}, upper_origin={},
                                     module_at=lambda rel, line: (), side_of=lambda rel, line=None: sides[rel],
                                     locate=lambda m: None)
            w = vistool.Widener(layout, root, root)
            edit = lambda rel: {"file": rel, "line": 1, "before": "pub(crate) struct T;", "after": "pub struct T;"}
            self.assertEqual(len(w.preload([edit("src/a/mod.rs"), edit("src/up/mod.rs")])), 2)
            with self.assertRaises(vistool.VisFail) as err:
                w.preload([edit("src/old/mod.rs")])
            self.assertEqual(err.exception.reason, "resume_mismatch")

    def test_through_use_of_an_inline_module(self):
        # VIS-KE round 8: `pub(in crate::services) use super::lease;` where `lease` is an inline
        # `pub(in crate::services) mod lease { .. }` of the parent; module_at gives that line to `lease` itself.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src/a").mkdir(parents=True)
            (root / "src/a/mod.rs").write_text("pub(crate) mod lease {\n    pub struct L;\n}\npub(crate) mod inner;\n")
            (root / "src/a/inner.rs").write_text("pub(crate) use super::lease;\n")
            mods = {"src/a/mod.rs": ("a",), "src/a/inner.rs": ("a", "inner")}
            module_at = lambda rel, line: ("a", "lease") if rel == "src/a/mod.rs" and line in (1, 2, 3) else mods[rel]
            layout = SimpleNamespace(crate="LOW", x_files=set(mods), module_at=module_at,
                                     side_of=lambda rel, line=None: "x",
                                     locate=lambda m: next(((f, 1, 10 ** 9) for f, mm in mods.items() if mm == m), None))
            w = vistool.Widener(layout, root, UPPER)
            r = vistool.Resolver(root, UPPER, "src/probe_lower_lib.rs", "src/lib.rs")
            diag = {"code": {"code": "E0603"}, "message": "module `lease` is private", "spans": [],
                    "children": [{"message": "the module `lease` is defined here",
                                  "spans": [{"file_name": str(root / "src/a/inner.rs"), "line_start": 1, "line_end": 1}]}]}
            self.assertEqual(w.resolve(diag, r, UPPER), ({("src/a/mod.rs", 0): ("item",), ("src/a/inner.rs", 0): ("item",)}, "edit"))

    def test_through_use_of_a_lower_crates_item(self):
        # VIS-DL: X's `use` of a lower crate's item widens alone when that item is plain `pub`, else stays `outside_crate`.
        with tempfile.TemporaryDirectory() as tmp:
            root, mods = Path(tmp), {"src/a.rs": ("a",), "src/old.rs": ("old",)}
            (root / "src").mkdir()
            use = lambda names: f"pub(crate) use crate::old::{names};\n"
            for old, text, want in (
                    ("pub struct T;\n", use("T"), "edit"), ("pub use self::m::{\n    U, T,\n};\n", use("{U, T}"), "edit"),
                    ("pub(crate) struct T;\n", use("T"), "outside_crate"), ("pub use self::m::T as V;\n", use("T"), "outside_crate"),
                    ("#[cfg(test)]\npub struct T;\n#[cfg(not(test))]\npub(crate) struct T;\n", use("T"), "outside_crate"),
                    ("pub struct T;\npub(crate) struct U;\n", use("{U, T}"), "outside_crate"),
                    ("pub use self::m::*;\n", use("T"), "outside_crate"), ("pub mod T {\n}\n", use("T"), "edit"),
                    ("pub use super::low;\n", use("low::T"), "edit"), ("pub(crate) use super::low;\n", use("low::T"), "outside_crate"),
                    ("// above\npub struct T;\n", use("T"), "cut_residue")):
                (root / "src/old.rs").write_text(old + "pub mod low {\n    pub struct T;\n}\n" if "low" in old else old)
                (root / "src/a.rs").write_text(text)
                low_at = old.count("\n") + 1
                at_old = lambda line: ("low",) if line >= low_at else ("old", "T") if "mod T" in old else ("old",)
                module_at = lambda rel, line: at_old(line) if rel == "src/old.rs" else mods[rel]
                where = {("a",): ("src/a.rs", 1, 99), ("old",): ("src/old.rs", 1, low_at), ("low",): ("src/old.rs", low_at, 99)}
                layout = SimpleNamespace(crate="DL", x_files={"src/a.rs"}, upper_origin={}, module_at=module_at,
                                         locate=where.get, side_of=lambda rel, line=None: "x" if rel == "src/a.rs" else
                                         "above" if "above" in old else "prior")
                edits, out = vistool.Widener(layout, root, UPPER)._through_use("src/a.rs", 0, "T")
                self.assertEqual((edits, out if out == "edit" else out[0]),
                                 ({("src/a.rs", 0): ("item",)} if want == "edit" else {}, want), (old, text))

    def test_test_flag_is_an_error_only_one_of_the_two_lib_builds_reports(self):
        # `target.test` is true for every lib and compiler-message has no profile: an error both `--lib --tests`
        # builds report is plain (_test false) in either order; one only the cfg(test) build reports stays true.
        def msg(test):
            return json.dumps({"reason": "compiler-message", "target": {"src_path": "/w/src/lib.rs", "test": True},
                               "profile": {"test": test}, "message": {"level": "error", "code": {"code": "E0425"},
                               "message": "cannot find value `x`", "spans": [{"is_primary": True, "file_name": "src/a.rs",
                               "line_start": 1, "column_start": 1}]}})
        only_test = json.dumps({**json.loads(msg(True)), "message": {**json.loads(msg(True))["message"], "message": "t"}})
        for order in ((False, True), (True, False)):
            out = SimpleNamespace(stdout="\n".join([msg(t) for t in order] + [only_test]), stderr="", returncode=101)
            with mock.patch.object(vistool.subprocess, "run", return_value=out):
                got, _ = vistool.run_check("cargo", Path("/w"), [], Path("/t"), Path("/w"))
            self.assertEqual([(d["message"], d["_test"]) for d in got], [("cannot find value `x`", False), ("t", True)])

    def test_top_defs_line_ranks_definition_sites(self):
        sites = vistool.Counter({"src/m.rs:144 E0603": 3, "src/t.rs:4 E0603": 5, "src/u.rs:1 E0616": 1})
        self.assertEqual(vistool.top_defs_line(sites, 2), "src/t.rs:4×5(E0603) src/m.rs:144×3(E0603)")

    def test_lower_reexport_of_a_task_local_static(self):
        # VIS-KE round 2: `CONTROL_TEST_PAUSE` is declared inside `tokio::task_local! { pub(crate) static .. }`;
        # its visibility token sits in the macro body, which is not item level.
        got = self.lower_reexport({"src/a/mod.rs": "pub use self::inner::{PAUSE, Pause};\nmod inner;\n",
                                   "src/a/inner.rs": "pub enum Pause {}\n\ntokio::task_local! {\n"
                                                     "    pub(crate) static PAUSE: (Pause, u32);\n}\n"},
                                  "PAUSE", 1)
        self.assertEqual(got, ({("src/a/inner.rs", 3): ("item",)}, "edit"))
        one = self.lower_reexport({"src/a/mod.rs": "pub use self::inner::PAUSE;\nmod inner;\n",
                                   "src/a/inner.rs": "tokio::task_local! { pub(crate) static PAUSE: u32; }\n"}, "PAUSE", 1)
        self.assertEqual(one, ({("src/a/inner.rs", 0): ("item",)}, "edit"))  # the one-line form

    def test_already_pub_glob_reexport_is_followed(self):
        # `pub use inner::*;` re-exports only what is visible; the note points at the glob line.
        got = self.glob_follow({"src/a/mod.rs": "pub use inner::*;\nmod inner;\n",
                                "src/a/inner.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 0): ("item",)}, "edit"))

    def test_glob_follow_leaves_private_and_unrelated_globs(self):
        # P1-3: `use super::*;`, an unrelated `pub(crate) use other::*;` and a fn-local `use Shape::*;`
        # stay as written when the module declares the name itself.
        got = self.glob_follow({"src/a/mod.rs": "pub use inner::*;\nmod inner;\n",
                                "src/a/inner.rs": "use super::*;\npub(crate) use other::*;\nfn f() {\n"
                                                  "    use Shape::*;\n}\npub(crate) struct Deep;\n",
                                "src/a/inner/other.rs": "pub(crate) struct Unrelated;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 5): ("item",)}, "edit"))

    def test_glob_follow_widens_only_the_glob_that_holds_the_name(self):
        got = self.glob_follow({"src/a/mod.rs": "pub use inner::*;\nmod inner;\n",
                                "src/a/inner.rs": "use super::*;\npub(crate) use empty::*;\npub(crate) use sub::*;\n",
                                "src/a/inner/empty.rs": "pub(crate) struct Other;\n",
                                "src/a/inner/sub.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 2): ("item",), ("src/a/inner/sub.rs", 0): ("item",)}, "edit"))

    def test_reexport_of_an_above_item_is_not_widened(self):
        # P1-2: X's `pub(crate) use crate::app::AboveSecret;` must stay; `pub use` of an above
        # pub(crate) item breaks lower (E0364) and the single crate alike.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::app::Deep;\n",
                                "src/app.rs": "pub(crate) struct Deep;\n"}, sides={"src/app.rs": "above"})
        self.assertEqual(got[0], {})
        self.assertEqual(got[1][0], "cut_residue")

    def test_through_use_follows_an_alias(self):
        # VT1 fix1 review P2-2: `{orig as Deep}` is looked up as `orig` behind the path.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use self::inner::{Orig as Deep};\nmod inner;\n",
                                "src/a/inner.rs": "pub(crate) struct Orig;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 0): ("item",), ("src/a/mod.rs", 0): ("item",)}, "edit"))

    def test_reexport_error_naming_the_original_of_an_alias(self):
        # KRX round 2: E0364 on `pub use super::{advance_checked as advance_codex_offset_checked};` names
        # `advance_checked` (the original), not the alias.
        got = self.glob_follow({"src/a/mod.rs": "pub use self::inner::{Deep as Alias};\nmod inner;\n",
                                "src/a/inner.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 0): ("item",)}, "edit"))

    def test_through_use_follows_nested_braces(self):
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use self::{Other, inner::{Deep}};\nmod inner;\n"
                                                "pub(crate) struct Other;\n",
                                "src/a/inner.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/inner.rs", 0): ("item",), ("src/a/mod.rs", 0): ("item",)}, "edit"))

    def test_alias_of_an_above_item_is_cut_residue(self):
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::{app::{Secret as Deep}};\n",
                                "src/app.rs": "pub(crate) struct Secret;\n"}, sides={"src/app.rs": "above"})
        self.assertEqual((got[0], got[1][0]), ({}, "cut_residue"))

    def test_through_use_follows_a_module_reexport(self):
        # KRX round 2: `crate::a::moved::Deep` where `a` re-exports `moved` from its child `inner`.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::a::moved::Deep;\nmod inner;\n"
                                                "pub(crate) use self::inner::moved;\n",
                                "src/a/inner.rs": "pub(crate) mod moved;\n",
                                "src/a/inner/moved.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/mod.rs", 0): ("item",), ("src/a/mod.rs", 2): ("item",),
                                ("src/a/inner.rs", 0): ("item",), ("src/a/inner/moved.rs", 0): ("item",)}, "edit"))

    def test_through_use_follows_a_module_behind_a_glob(self):
        # KRX `tui_prompt_dedupe`: `pub use runtime_binding::*;` re-exports `pub(crate) mod pane_registration;`.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::a::moved::Deep;\nmod inner;\n"
                                                "pub use inner::*;\n",
                                "src/a/inner.rs": "pub(crate) mod moved;\n",
                                "src/a/inner/moved.rs": "pub(crate) struct Deep;\n"})
        self.assertEqual(got, ({("src/a/mod.rs", 0): ("item",), ("src/a/inner.rs", 0): ("item",),
                                ("src/a/inner/moved.rs", 0): ("item",)}, "edit"))

    def test_module_reexport_through_an_above_file_is_cut_residue(self):
        # VT2 review P1-6: LOW `crate::app::moved::Deep` where UP `app` re-exports LOW's module: no op on app.rs.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::app::moved::Deep;\npub(crate) mod moved;\n",
                                "src/a/moved.rs": "pub(crate) struct Deep;\n",
                                "src/app.rs": "pub(crate) use crate::a::moved;\n"}, sides={"src/app.rs": "above"})
        self.assertEqual((got[0], got[1][0]), ({}, "cut_residue"))

    def test_through_use_of_a_module_from_another_crate(self):
        # `crate::a::host::Kind` where `a` has `pub(crate) use adk_base::host;` (an extracted member's public item).
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use crate::a::host::Deep;\npub(crate) use adk_base::host;\n"})
        self.assertEqual(got, ({("src/a/mod.rs", 0): ("item",), ("src/a/mod.rs", 1): ("item",)}, "edit"))

    def test_restricted_reexport_of_an_already_pub_chain_is_widened(self):
        # KRX `platform/shell.rs`: `pub(crate) use crate::services::git::{git_branch_name, ..}` whose target is
        # `pub use branch_resolver::{..}` over `pub fn`: only the restricted front line needs `pub`.
        got = self.glob_follow({"src/a/mod.rs": "pub(crate) use self::inner::{Other, Deep};\nmod inner;\n",
                                "src/a/inner.rs": "pub use self::deep::Deep;\npub mod deep;\npub struct Other;\n",
                                "src/a/inner/deep.rs": "pub struct Deep;\n"})
        self.assertEqual(got, ({("src/a/mod.rs", 0): ("item",)}, "edit"))

    def test_use_entries_flatten_the_tree(self):
        self.assertEqual(vistool.use_entries("pub(crate) use crate::a::{b::{C as D, self}, e::*, F};"),
                         [(("crate", "a", "b"), "C", "D"), (("crate", "a"), "b", "b"), (("crate", "a", "e"), "*", "*"),
                          (("crate", "a"), "F", "F")])
        self.assertEqual(vistool.use_entries("use ::std::fmt;"), [(("std",), "fmt", "fmt")])

    def test_use_line_must_bind_the_name(self):
        lines = ["use std::fmt;", "pub(crate) struct Foo;"]
        self.assertEqual(vistool.find_item_line(lines, 0, 1, "Foo", "item"), 1)

    def test_lint_type_path_uses_last_segment(self):
        lint = {"code": {"code": "private_interfaces"}, "message": "type `probe::SessionProbe<T>` is more private"}
        self.assertEqual(vistool.message_target(lint), ("item", "SessionProbe", ""))

    def test_mutant_ignoring_defined_here_is_caught(self):
        with mock.patch.object(vistool, "definition_span", lambda diag, marks=None: None):
            self.assertNotEqual(mismatches(), [])


class PluralFieldDiagnostics(unittest.TestCase):
    def round_edits(self, message, source, rel="src/core.rs"):
        w, resolver = widener()
        w.lines(rel).extend(source.splitlines())
        probe = SimpleNamespace(upper=UPPER, lib_name="probe_lower")
        d = {"level": "error", "code": {"code": "E0451"}, "message": message, "spans": []}
        result = vistool.classify_round([], [d], w, resolver, probe, {})
        after = [(path, vistool.apply_ops(w.lines(path)[index], ops))
                 for (path, index), (ops, _, _) in sorted(result.edits.items())]
        return after, result.unresolved

    def test_e0451_two_fields_follow_the_struct_path(self):
        edits, unresolved = self.round_edits(
            "fields `x` and `y` of struct `probe_lower::core::Point` are private",
            "struct Point {\n    x: u32,\n    y: u32,\n}", "src/core/util.rs")
        self.assertEqual(edits, [("src/core.rs", "    pub x: u32,"), ("src/core.rs", "    pub y: u32,")])
        self.assertEqual(unresolved, [])

    def test_e0451_three_fields_merge_on_one_line(self):
        edits, unresolved = self.round_edits(
            "fields `0`, `1` and `2` of struct `Triple` are private",
            "pub struct Triple(u8, pub(crate) u16, u32, u64);")
        self.assertEqual(edits, [("src/core.rs", "pub struct Triple(pub u8, pub u16, pub u32, u64);")])
        self.assertEqual(unresolved, [])

    def test_e0451_missing_field_discards_all_edits(self):
        # The second field name also names an unrelated struct with a `lo` field.
        for owner, source in (
            ("Partial", "struct Partial {\n    lo: u32,\n}"),
            ("probe_lower::absent::Partial", "struct Partial {\n    lo: u32,\n    Span: u32,\n}"),
        ):
            with self.subTest(owner=owner):
                edits, unresolved = self.round_edits(f"fields `lo` and `Span` of struct `{owner}` are private", source)
                self.assertEqual(edits, [])
                self.assertEqual(len(unresolved), 1)

    def test_e0451_abbreviated_fields_stay_unresolved(self):
        source = "struct Many {\n    lo: u32,\n    Span: u32,\n    more: u32,\n    last: u32,\n}"
        for other in ("1 other field", "2 other fields"):
            with self.subTest(other=other):
                edits, unresolved = self.round_edits(
                    f"fields `lo`, `Span` and {other} of struct `Many` are private", source)
                self.assertEqual(edits, [])
                self.assertEqual(len(unresolved), 1)


class Patch(unittest.TestCase):
    def test_patch_applies_at_end_of_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "a.rs").write_text("fn a() {}\npub(crate) fn b() {}\n")
            (root / "b.rs").write_text("pub(crate) fn c() {}")
            original = {"a.rs": ["fn a() {}", "pub(crate) fn b() {}", ""], "b.rs": ["pub(crate) fn c() {}"]}
            final = {"a.rs": ["fn a() {}", "pub fn b() {}", ""], "b.rs": ["pub fn c() {}"]}
            (root / "p.patch").write_text(vistool.unified_patch(original, final))
            subprocess.run(["git", "-C", str(root), "apply", "p.patch"], check=True)
            self.assertEqual((root / "a.rs").read_text(), "fn a() {}\npub fn b() {}\n")
            self.assertEqual((root / "b.rs").read_text(), "pub fn c() {}")


class Widen(unittest.TestCase):
    def test_modifier_only(self):
        cases = {
            "pub(crate) async fn run() {": "pub async fn run() {",
            "    pub(super) const unsafe fn f() {}": "    pub const unsafe fn f() {}",
            "pub(in crate::a) struct S;": "pub struct S;",
            "fn private() {}": "pub fn private() {}",
            "    pub(crate) use self::x::{A, B};": "    pub use self::x::{A, B};",
            "pub(self) mod inner;": "pub mod inner;",
        }
        for before, after in cases.items():
            self.assertEqual(vistool.widen_line(before), after, before)
        for already in ("pub fn x() {}", "macro_rules! m {", "let x = 1;"):
            self.assertIsNone(vistool.widen_line(already), already)

    def test_tuple_fields(self):
        self.assertEqual(vistool.widen_tuple_fields("struct P(u32, pub(crate) HashMap<K, V>);", "P"),
                         "struct P(pub u32, pub HashMap<K, V>);")
        self.assertEqual(vistool.widen_tuple_fields("pub struct P(u32, u8);", "P", only=1), "pub struct P(u32, pub u8);")
        self.assertIsNone(vistool.widen_tuple_fields("pub struct P(", "P"))

    def test_self_classification(self):
        ok = ("src/a.rs", 1, "pub(crate) fn a() {", "pub fn a() {")
        bad = ("src/a.rs", 2, "pub(crate) fn a() {", "pub fn b() {")
        self.assertEqual(vistool.self_classify([ok]), [])
        self.assertEqual(vistool.self_classify([ok, bad]), [bad])


def glob_layout():
    files = {"src/lib.rs": (), "src/a/mod.rs": ("a",), "src/a/b.rs": ("a", "b"), "src/a/x.rs": ("a", "x"),
             "src/c.rs": ("c",), "src/a/b/tests.rs": ("a", "b", "tests")}
    text = {"src/c.rs": ["use crate::a::b::*;"], "src/a/x.rs": ["use super::b::*;"],
            "src/a/b/tests.rs": ["use super::*;"], "src/lib.rs": [], "src/a/mod.rs": [], "src/a/b.rs": []}
    layout = SimpleNamespace(module_of=files, file_of={m: f for f, m in files.items()})
    layout.module_at = lambda rel, line: layout.module_of[rel]
    layout.locate = lambda module: None
    return layout, lambda rel: text[rel]


def edit(before):
    return {"file": "src/a/b.rs", "line": 1, "before": before, "after": vistool.widen_line(before),
            "bindings": vistool.edit_bindings(before, [before], 0)}


class GlobSafety(unittest.TestCase):
    def risks(self, before):
        layout, read = glob_layout()
        return vistool.glob_check([edit(before)], layout, read)

    def test_prelude_name_fails(self):
        risks = self.risks("struct Error;")
        self.assertTrue(risks and all(r["fail"] for r in risks))
        self.assertEqual({r["importer"] for r in risks}, {"src/c.rs:1", "src/a/x.rs:1"})

    def test_trait_fails(self):
        self.assertTrue(all(r["fail"] for r in self.risks("pub(super) trait Helper {}")))

    def test_plain_name_is_risk_only(self):
        risks = self.risks("pub(super) struct Thing;")
        self.assertEqual([(r["importer"], r["fail"]) for r in risks], [("src/c.rs:1", False)])

    def test_crate_visible_and_descendants_are_silent(self):
        self.assertEqual(self.risks("pub(crate) struct Error;"), [])
        layout, read = glob_layout()
        layout.module_of = {k: v for k, v in layout.module_of.items() if k != "src/c.rs" and k != "src/a/x.rs"}
        self.assertEqual(vistool.glob_check([edit("enum Option {}")], layout, read), [])

    def test_restricted_glob_reexport_widening_fails_closed(self):
        # P1-3: the names a widened `pub(super) use inner::*;` brings are unknown here (a trait, a prelude name).
        risks = self.risks("pub(super) use inner::*;")
        self.assertTrue(risks and all(r["fail"] and r["kind"] == "glob" for r in risks))
        self.assertEqual(self.risks("pub(crate) use inner::*;"), [])

    def test_glob_inside_braces_is_scanned(self):
        # VT1 review P2-4 (4): `use crate::a::{b::*, x::Y};` imports a::b's names too.
        layout, read = glob_layout()
        text = {"src/c.rs": ["use crate::a::{x::Y, b::*};"], "src/a/x.rs": [], "src/a/b/tests.rs": [], "src/lib.rs": [],
                "src/a/mod.rs": [], "src/a/b.rs": []}
        risks = vistool.glob_check([edit("pub(super) struct Thing;")], layout, lambda rel: text[rel])
        self.assertEqual([r["importer"] for r in risks], ["src/c.rs:1"])
        imports = vistool.glob_imports(layout, lambda rel: {"src/c.rs": ["use crate::a::{", "    b::*,", "};"]}.get(rel, []))
        self.assertEqual(imports, [(("c",), "src/c.rs", 1, ("a", "b"))])

    def test_mutant_without_glob_scan_is_caught(self):
        with mock.patch.object(vistool, "glob_imports", lambda layout, read: []):
            self.assertFalse(any(r["fail"] for r in self.risks("struct Error;")))


def split(low, high, path=None, **more):
    crates = {"LOW": low, "HIGH": high, **more}
    with tempfile.TemporaryDirectory() as tmp:
        path = path or Path(tmp) / "p"
        path.write_text(json.dumps(dict(base="", order=list(crates), crates=crates)))
        return vistool.load_partition(path)


class Partition(unittest.TestCase):
    def test_deep_key_wins_over_its_ancestor_group(self):
        keys = {"discord::out", "discord::out::deep", "config::a", "config::a::b"}
        self.assertEqual([vistool.group_path(k) for k in ("discord::o::d", "c::a::b")], [("services", "discord", "o", "d"), ("c", "a", "b")])
        # The longest key wins, by whole segments: a sibling named like the deep key stays where it was.
        of = lambda path: vistool.group_of(tuple(path.split("::")), keys)
        got = [of("config::a::b::c")] + [of("services::discord::" + t) for t in ("out::deep::x", "out::deep_x", "out_x::deep")]
        self.assertEqual(got, ["config::a::b", "discord::out::deep", "discord::out", "discord::out_x"])
        high = MINI_HIGH
        cut = split(["core::util", "services::store"], high + ["core"])
        low, top = vistool.Layout(MINI, cut, "LOW"), vistool.Layout(MINI, cut, "HIGH")
        self.assertEqual((low.crate_of_file["src/core/util.rs"], low.crate_of_file["src/core.rs"]), ("LOW", "HIGH"))
        self.assertEqual((low.side_of("src/core/util.rs", 1), low.leaves), ("x", ["core::util", "services::store"]))
        # Once the ancestor is below too it goes to upper whole, the deep key inside it.
        self.assertEqual(top.leaves, ["app", "core", "services::store", "services::web"])
        both = vistool.Layout(MINI, split(["core", "core::util", "services::store"], high), "LOW")
        self.assertEqual((both.leaves, both.crate_of_file), (Mini.get().leaves, Mini.get().crate_of_file))

    def test_conflicting_keys_are_rejected(self):
        for low, high, why in ((["core::util"], ["core::util"], "bad_partition: core::util in LOW and HIGH"),
                               (["services::discord::outbound"], ["discord::outbound"], "is not a group key"),
                               (["core"], ["core::util"], "under core of the earlier crate LOW")):
            self.assertRaisesRegex(vistool.VisFail, why, split, low, high)

    def test_group_keys(self):
        self.assertEqual(vistool.group_of(("services", "discord")), "discord::(mod.rs)")
        self.assertEqual(vistool.group_of(("services", "discord", "inflight", "x")), "discord::inflight")
        self.assertEqual(vistool.group_of(("services", "tui_o", "a")), "services::tui_o")
        self.assertEqual(vistool.group_of(("config", "x")), "config")
        self.assertEqual(vistool.group_of(()), "(root)")
        for g in ("discord::(mod.rs)", "discord::inflight", "services::tui_o", "config", "services"):
            self.assertEqual(vistool.group_of(vistool.group_path(g)), g)

    def test_repo_partition(self):
        p = vistool.load_partition(HERE.parent / "partition.json")
        self.assertRegex(p["base"], r"^[0-9a-f]{40}$")
        self.assertEqual(p["order"], ["KRX", "KE", "DL", "ROOT"])
        self.assertTrue(all(p["crates"].values()) and len(set().union(*p["crates"].values())) == sum(map(len, p["crates"].values())))
        groups = set().union(*p["crates"].values())
        self.assertFalse(any(group.startswith("services::automation_candidate_") for group in groups))
        for path in ("src/adk_engine_lib.rs", "src/services/mod.rs"):
            self.assertNotRegex(
                (vistool.TOOL_REPO / path).read_text("utf-8"),
                r"(?m)^\s*pub\s+(?:mod\s+|use\s+[^;]*?\b)automation_candidate_\w+\b",
                path,
            )

    def test_manifests(self):
        text = '[package]\nname = "agentdesk"\n\n[workspace]\nmembers = ["crates/x"]\n\n[lib]\npath = "src/lib.rs"\n\n' \
               '[[bin]]\nname = "agentdesk"\npath = "src/main.rs"\n\n[dependencies]\nx = { path = "crates/x" }\n\n' \
               '[dev-dependencies]\nx = { path = "crates/x", features = ["test-support"] }\ntower = "0.5"\n'
        low = vistool.lower_manifest(text, "src/probe_lower_lib.rs")
        self.assertIn('name = "probe_lower"', low)
        self.assertNotIn("[[bin]]", low)
        self.assertIn('path = "src/probe_lower_lib.rs"', low)
        up = vistool.upper_manifest(text)
        self.assertIn('x = { path = "../lower/crates/x" }', up)
        self.assertIn("members = []", up)
        self.assertIn("[[bin]]", up)
        low, up = tomllib.loads(low), tomllib.loads(up)
        self.assertEqual((low["features"], low["dependencies"], "dev-dependencies" in low),
                         ({"test-support": []}, {"x": {"path": "crates/x"}}, False))
        self.assertEqual(low["target"]["cfg(any(unix, not(unix)))"]["dependencies"],
                         {"x": {"path": "crates/x", "features": ["test-support"]}, "tower": "0.5"})
        self.assertEqual(up["dependencies"]["probe_lower"], {"path": "../lower", "features": ["test-support"]})
        kept = vistool.lower_manifest('[package]\nname = "a"\n\n[features]\ntest-support = ["dep:x"]\n', "l.rs")
        self.assertEqual(tomllib.loads(kept)["features"], {"test-support": ["dep:x"]})

    def test_multiline_members_are_emptied(self):
        # VT1 review P2-4 (1): a wrapped `members = [...]` must not keep the members in upper.
        text = '[package]\nname = "agentdesk"\n\n[workspace]\nmembers = [\n    "crates/a",\n    "crates/b",\n]\n' \
               'resolver = "3"\n\n[dependencies]\na = { path = "crates/a" }\n'
        up = vistool.upper_manifest(text)
        self.assertIn("members = []\nresolver", up)
        self.assertNotIn('"crates/b"', up)


def fixture_repo(root):
    repo = root / "mini"
    shutil.copytree(MINI, repo)
    git = ["git", "-C", str(repo), "-c", "user.name=vistool", "-c", "user.email=vistool@example.invalid"]
    subprocess.run(git[:3] + ["init", "-q"], check=True)
    subprocess.run(git[:3] + ["add", "-A"], check=True)
    subprocess.run(git + ["commit", "-qm", "fixture"], check=True)
    return repo, git


class Probe(unittest.TestCase):
    def test_transform_stays_in_probe(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            layout = vistool.Layout(repo, vistool.load_partition(repo / "partition.json"), "LOW")
            probe = repo / "target" / "crate_split_probe" / "LOW"
            vistool.extract_head(repo, probe / "lower")
            vistool.extract_head(repo, probe / "upper")
            lib = vistool.transform_lower(probe / "lower", layout)
            rewired = vistool.transform_upper(probe / "upper", layout)
            lower_lib = (probe / "lower" / lib).read_text("utf-8")
            self.assertIn("pub mod core;", lower_lib)
            self.assertIn("pub mod services;", lower_lib)
            self.assertIn("pub mod store;", (probe / "lower/src/services/mod.rs").read_text("utf-8"))
            self.assertIn('name = "probe_lower"', (probe / "lower/Cargo.toml").read_text("utf-8"))
            self.assertIn("pub use probe_lower::core;", (probe / "upper/src/lib.rs").read_text("utf-8"))
            self.assertIn("pub use probe_lower::services::store;",
                          (probe / "upper/src/services/mod.rs").read_text("utf-8"))
            self.assertEqual(rewired, ["src/lib.rs:core", "src/services/mod.rs:store"])
            self.assertIn("[features]\ntest-support = []", (probe / "lower/Cargo.toml").read_text("utf-8"))
            deep = vistool.Layout(repo, split(["core::util"], ["(root)", "app", "core", "services"]), "LOW")
            for side in ("lower", "upper"):
                vistool.extract_head(repo, probe / "deep" / side)
            vistool.transform_lower(probe / "deep/lower", deep)
            self.assertEqual(vistool.transform_upper(probe / "deep/upper", deep), ["src/core.rs:util"])
            self.assertIn("pub mod util;", (probe / "deep/lower/src/core.rs").read_text("utf-8"))
            self.assertIn("pub use probe_lower::core::util;", (probe / "deep/upper/src/core.rs").read_text("utf-8"))
            # A key naming a module its group already owns: lower keeps the group's files as HEAD has them.
            same = vistool.Layout(repo, split(["core", "core::util", "services::store"], MINI_HIGH), "LOW")
            vistool.extract_head(repo, probe / "same")
            vistool.transform_lower(probe / "same", same)
            self.assertEqual((probe / "same/src/core.rs").read_text("utf-8"), (repo / "src/core.rs").read_text("utf-8"))
            status = subprocess.run(git[:3] + ["status", "--porcelain", "--ignored=no", "--", "src", "Cargo.toml"],
                                    capture_output=True, text=True, check=True).stdout
            self.assertEqual(status, "")
            self.assertEqual((repo / "src/lib.rs").read_text("utf-8"), (MINI / "src/lib.rs").read_text("utf-8"))

    def test_group_a_member_crate_already_owns_is_skipped(self):
        # After a real cut (M-KRX) a below group lives in a workspace member: the root tree keeps only
        # `use side::core;`, the member's lib root (its Cargo.toml `[lib] path`) declares `pub mod core;`.
        # Its crate boundary already enforces visibility: lower opens no `mod` chain for it and upper re-exports
        # nothing for it, while `services::store`, still in the root tree, goes through as before.
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            manifest = repo / "Cargo.toml"
            manifest.write_text(manifest.read_text().replace("[workspace]\n", '[workspace]\nmembers = ["crates/side"]\n'))
            (repo / "crates/side").mkdir(parents=True)
            (repo / "crates/side/Cargo.toml").write_text(
                '[package]\nname = "side"\nversion = "0.1.0"\nedition = "2024"\n\n[lib]\npath = "../../src/side_lib.rs"\n')
            (repo / "src/side_lib.rs").write_text("pub mod core;\n")
            lib = repo / "src/lib.rs"
            lib.write_text(lib.read_text().replace("mod core;", "use side::core;"))
            subprocess.run(git[:3] + ["add", "-A"], check=True)
            subprocess.run(git + ["commit", "-qm", "cut core"], check=True)
            layout = vistool.Layout(repo, vistool.load_partition(repo / "partition.json"), "LOW")
            self.assertEqual((layout.moved, layout.leaves), ({"core": "side"}, ["services::store"]))
            probe = repo / "target" / "crate_split_probe" / "LOW"
            vistool.extract_head(repo, probe / "lower")
            vistool.extract_head(repo, probe / "upper")
            lower_lib = (probe / "lower" / vistool.transform_lower(probe / "lower", layout)).read_text("utf-8")
            self.assertEqual(vistool.transform_upper(probe / "upper", layout), ["src/services/mod.rs:store"])
            self.assertIn("use side::core;", lower_lib)
            self.assertIn("pub mod services;", lower_lib)
            self.assertIn("pub mod store;", (probe / "lower/src/services/mod.rs").read_text("utf-8"))
            upper_lib = (probe / "upper/src/lib.rs").read_text("utf-8")
            self.assertIn("use side::core;", upper_lib)
            self.assertNotIn("probe_lower::core", upper_lib)
            self.assertEqual((probe / "lower/src/side_lib.rs").read_text("utf-8"), "pub mod core;\n")
            # A below group in neither the root tree nor any member is a stale partition key: still a failure.
            stale = vistool.Layout(repo, split(["core", "gone", "services::store"], MINI_HIGH), "LOW")
            self.assertEqual(stale.moved, {"core": "side"})
            vistool.extract_head(repo, probe / "stale")
            with self.assertRaises(vistool.VisFail) as err:
                vistool.transform_lower(probe / "stale", stale)
            self.assertEqual((err.exception.reason, err.exception.detail), ("lower_probe_broken", "no `mod gone` in src/lib.rs"))

    def test_deep_key_goes_alone_and_its_ancestor_goes_whole(self):
        # The repo shape: an early crate owns one module inside a later crate's group.
        bridge = "src/services/discord/turn_bridge"
        tree = {"Cargo.toml": '[package]\nname = "t"\nversion = "0.1.0"\nedition = "2024"\n',
                "src/lib.rs": "mod app;\nmod services;\n", "src/app.rs": "", "src/services/mod.rs": "mod discord;\n",
                "src/services/discord/mod.rs": "mod turn_bridge;\n", f"{bridge}/tap.rs": "",
                f"{bridge}/mod.rs": "pub(in crate::services::discord) mod stale_resume;\nmod tap;\n",
                f"{bridge}/stale_resume.rs": ""}
        with tempfile.TemporaryDirectory() as tmp:
            for rel, text in tree.items():
                for side in ("repo", "LOW/lower", "LOW/upper", "HIGH/lower", "HIGH/upper"):
                    (Path(tmp) / side / rel).parent.mkdir(parents=True, exist_ok=True)
                    (Path(tmp) / side / rel).write_text(text)
            cut = split(["discord::turn_bridge::stale_resume"], ["discord::(mod.rs)", "discord::turn_bridge", "services"],
                        ROOT=["(root)", "app"])
            got = {}
            for crate in ("LOW", "HIGH"):
                layout = vistool.Layout(Path(tmp) / "repo", cut, crate)
                root = Path(tmp) / crate
                vistool.transform_lower(root / "lower", layout)
                got[crate] = (sorted(Path(f).name for f in layout.x_files), layout.leaves,
                              vistool.transform_upper(root / "upper", layout),
                              (root / "lower" / bridge / "mod.rs").read_text().split("\n")[0])
            path = "probe_lower::services::discord::turn_bridge"
            self.assertEqual(got["LOW"], (["stale_resume.rs"], ["discord::turn_bridge::stale_resume"],
                                          [f"{bridge}/mod.rs:stale_resume"], "pub mod stale_resume;"))
            self.assertEqual((Path(tmp) / "LOW/upper" / bridge / "mod.rs").read_text(),
                             f"pub use {path}::stale_resume;\nmod tap;\n")
            # Later the whole group goes, the deep key inside it, and its files stay as HEAD has them.
            self.assertEqual(got["HIGH"], (["mod.rs", "mod.rs", "mod.rs", "tap.rs"], ["discord::turn_bridge"],
                                           ["src/services/discord/mod.rs:turn_bridge"], tree[f"{bridge}/mod.rs"].split("\n")[0]))
            self.assertEqual((Path(tmp) / "HIGH/upper/src/services/discord/mod.rs").read_text(), f"pub use {path};\n")
            self.assertEqual((Path(tmp) / "HIGH/lower/src/services/discord/mod.rs").read_text(), "pub mod turn_bridge;\n")

    def test_test_gated_and_path_mods(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "Cargo.toml").write_text('[package]\nname = "t"\n')
            gated = '#[cfg(any(test, feature = "test-support"))]\n'
            other = '#[cfg(any(test, feature = "optional"))]\n'
            (root / "src/lib.rs").write_text(other + "mod low_opt;\n" + gated + 'mod low_gated;\n'
                                             '#[cfg(test)]\nmod low_tests;\n#[path = "w/x.rs"]\nmod low;\nmod high;\n'
                                             '#[allow(dead_code)]\npub(crate) mod block {\n    mod low;\n    pub(crate) mod a;\n}\n')
            layout = SimpleNamespace(leaves=["block", "low", "low_gated", "low_opt", "low_tests"],
                                     file_of={(): "src/lib.rs"}, module_of={"src/lib.rs": ()})
            vistool.transform_upper(root, layout)
            # Lower builds without `test` and without `optional`: the re-export stays only where lower has the module.
            lower_has = 'any(any(), feature = "optional")'
            self.assertEqual((root / "src/lib.rs").read_text(),
                             other + f"#[cfg({lower_has})]\npub use probe_lower::low_opt;\n"
                             + other + f"#[cfg(not({lower_has}))]\nmod low_opt {{}}\n"
                             + gated + "pub use probe_lower::low_gated;\n"
                             "#[cfg(test)]\nmod low_tests {}\npub use probe_lower::low;\nmod high;\n"
                             "#[allow(dead_code)]\npub use probe_lower::block;\n")

    def test_inline_block_lines_belong_to_the_block(self):
        text = "mod a;\npub(crate) mod tui_o {\n    pub(crate) mod alarm;\n    #[cfg(test)]\n    mod t {\n        fn x() {}\n    }\n}\n"
        blocks = vistool.inline_blocks(text)
        self.assertEqual(vistool.block_at(blocks, 1)[2], ())
        self.assertEqual(vistool.block_at(blocks, 3)[2], ("tui_o",))
        self.assertEqual(vistool.block_at(blocks, 6)[2], ("tui_o", "t"))
        lines = text.split("\n")
        self.assertEqual(vistool.decl_hits(lines, "alarm", ("services", "tui_o"), ("services",)), [2])
        self.assertEqual(vistool.decl_hits(lines, "alarm", ("services",), ("services",)), [])
        self.assertEqual(vistool.decl_hits(lines, "tui_o", ("services",), ("services",)), [1])


class LoopGuard(unittest.TestCase):
    def scripted(self, rounds, setup=None):
        """The tool on the mini fixture (after `setup(repo)`), cargo replaced by one (lower, upper) diagnostic
        list per round; a callable entry is asked with the root of the probe copy being checked."""
        calls = []

        def fake(cargo, cwd, args, target_dir, own_root, manifest=None):
            calls.append(cwd.name)
            got = rounds[calls.count("lower") - 1][cwd.name == "upper"]
            return [{"_test": False, **d, "_root": str(cwd)} for d in (got(cwd) if callable(got) else got)], 0.1

        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            if setup:
                setup(repo)
                subprocess.run(git + ["commit", "-qam", "setup"], check=True)
            with mock.patch.object(vistool, "run_check", fake):
                ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=Path(tmp) / "out",
                                                     apply=True, log=lambda *a, **k: None)
            status = subprocess.run(git[:3] + ["status", "--porcelain"], capture_output=True, text=True).stdout
            listed = (manifest.get("test_cfg_list") or {}).get("file")
            if listed:
                manifest["test_cfg_items"] = json.loads((Path(tmp) / "out" / listed).read_text())["items"]
            return ok, line, calls, status, (Path(tmp) / "out" / "vistool-LOW.patch").exists(), manifest

    def test_unrepaired_lower_visibility_error_fails_closed(self):
        # VT1 fix1 review P2-1: a lower visibility error that resolves to no edit keeps upper from running,
        # so the run must stop as lower_probe_broken (not no_progress, never VISTOOL_OK).
        broken = {"level": "error", "code": {"code": "E0603"}, "message": "struct `Gone` is private", "spans": [],
                  "children": []}
        ok, line, calls, status, patched, _ = self.scripted([([broken], [])])
        self.assertFalse(ok)
        self.assertTrue(line.startswith("VISTOOL_FAIL lower_probe_broken "), line)
        self.assertEqual((calls, patched, status), (["lower"], False, ""))

    def test_unresolved_generated_reexport_fails_closed(self):
        # As test residue it would pass and, standing as an error, hide the field-privacy pass behind it.
        gone = {"level": "error", "code": {"code": "E0432"}, "message": "unresolved import `probe_lower::core`",
                "children": [], "_test": True,
                "spans": [{"is_primary": True, "file_name": "src/lib.rs", "line_start": 3, "line_end": 3,
                           "text": [{"text": "pub use probe_lower::core;"}]}]}
        ok, line, *_ = self.scripted([([], [gone])])
        self.assertEqual((ok, line.split(" crate=")[0]), (False, "VISTOOL_FAIL upper_probe_broken"))

    def test_resume_filter_keeps_head_lines_drops_wider_and_stops_on_others(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            e = lambda line, before, after: {"file": "src/core.rs", "line": line, "before": before, "after": after}
            rec = Path(tmp) / "rec.json"
            keep = e(1, "pub(crate) mod util;", "pub mod util;")
            wider = e(1, "mod util;", "pub(crate) mod util;")
            rec.write_text(json.dumps({"crate": "LOW", "head": "x", "final_edits": [keep, wider]}))
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(vis_replay.resume_filter(repo, rec, Path(tmp) / "out.json"), 0)
            self.assertEqual(json.loads((Path(tmp) / "out.json").read_text())["final_edits"], [keep])
            rec.write_text(json.dumps({"crate": "LOW", "final_edits": [e(1, "pub(crate) mod gone;", "pub mod gone;")]}))
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(vis_replay.resume_filter(repo, rec, Path(tmp) / "out2.json"), 1)
            self.assertIn("MISMATCH src/core.rs:1", out.getvalue())

    def test_patch_and_apply_start_from_head_not_the_probe_text(self):
        # VIS-KE: transform_lower opens `pub(crate) mod store;` in lower's services/mod.rs. An edit in that same
        # file must not carry the probe's `pub mod store;` into the patch or trip --apply's dirty check.
        def leaked(repo):
            mod = repo / "src/services/mod.rs"
            mod.write_text(mod.read_text() + "\npub(crate) struct Leaked;\n")
            split(["core", "services", "services::store"], ["(root)", "app", "services::web"], path=repo / "partition.json")

        ok, line, calls, status, patched, manifest = self.scripted(
            [([leak("crate-private", "Leaked", "src/services/mod.rs", 8)], []), ([], [])], leaked)
        self.assertTrue(ok, (line, manifest.get("fail")))
        self.assertEqual((status, patched), (" M src/services/mod.rs\n", True))
        self.assertEqual([e["after"] for e in manifest["final_edits"]], ["pub struct Leaked;"])

    def test_resume_starts_from_a_previous_runs_edits(self):
        # --resume: the edits a stopped run found go into both copies before round 1; a stale manifest stops.
        leaked = leak("crate-private", "Leaked", "src/services/mod.rs", 8)
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            mod = repo / "src/services/mod.rs"
            mod.write_text(mod.read_text() + "\npub(crate) struct Leaked;\n")
            split(["core", "services", "services::store"], ["(root)", "app", "services::web"], path=repo / "partition.json")
            subprocess.run(git + ["commit", "-qam", "leak"], check=True)
            calls = []

            def fake(rounds):
                def run(cargo, cwd, args, target_dir, own_root, manifest=None):
                    calls.append(cwd.name)
                    got = rounds[calls.count("lower") - 1][cwd.name == "upper"]
                    return [{"_test": False, **d, "_root": str(cwd)} for d in got], 0.1
                return run

            def run(rounds, out, **more):
                calls.clear()
                with mock.patch.object(vistool, "run_check", fake(rounds)):
                    return vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=Path(tmp) / out,
                                           log=lambda *a, **k: None, **more)

            # The first run stops after round 1 (max_iters=1) with its edit in the manifest only.
            ok, line, first = run([([leaked], []), ([], [])], "one", max_iters=1)
            self.assertEqual((ok, line.split(" crate=")[0], len(first["final_edits"])), (False, "VISTOOL_FAIL max_iters", 1))
            saved = Path(tmp) / "one" / "vistool-LOW-manifest.json"
            ok, line, second = run([([], [])], "two", apply=True, resume=saved)
            self.assertTrue(ok, (line, second.get("fail")))
            self.assertEqual((calls, second["resumed"]["edits"]), (["lower", "upper"], 1))
            self.assertIn("pub struct Leaked;", mod.read_text())
            self.assertIn("pub(crate) mod store;", mod.read_text())
            subprocess.run(git[:3] + ["checkout", "-q", "--", "."], check=True)
            stale = json.loads(saved.read_text())
            stale["final_edits"][0]["before"] = "pub(crate) struct Other;"
            saved.write_text(json.dumps(stale))
            ok, line, third = run([([], [])], "three", apply=True, resume=saved)
            self.assertEqual((ok, third["fail"]["reason"]), (False, "resume_mismatch"))

    def test_lower_edit_leaves_the_upper_reexport_in_place(self):
        # LOW's services/mod.rs holds a leaked type next to `mod store;`, which upper replaced by a re-export
        # (dropping `#[path]`). Lower's text written over it builds `store` inside upper, where the field is
        # private to nobody, so its edit is lost and the run still passes.
        def chain(repo):
            mod = repo / "src/services/mod.rs"
            mod.write_text('#[path = "store.rs"]\n' + mod.read_text().replace("pub(crate) mod store;", "pub mod store;")
                           + "\npub(crate) struct Leaked;\n")
            split(["core", "services", "services::store"], ["(root)", "app", "services::web"], path=repo / "partition.json")

        field = {"level": "error", "code": {"code": "E0451"}, "message": "field `size` of struct `Thing` is private",
                 "children": [], "spans": []}
        seen = []

        def upper(cwd):
            seen.append((cwd / "src/services/mod.rs").read_text().split("\n"))
            return [field] if "pub use probe_lower::services::store;" in seen[-1] else []

        leaked = leak("crate-private", "Leaked", "src/services/mod.rs", 9)
        ok, line, *_, manifest = self.scripted([([leaked], []), ([], upper), ([], [])], chain)
        self.assertTrue(ok, (line, manifest.get("fail")))
        self.assertEqual((seen[0][:2] + seen[0][-2:], [e["after"] for e in manifest["final_edits"]]),
                         (["pub use probe_lower::services::store;", "mod web;", "pub struct Leaked;", ""],
                          ["pub struct Leaked;", "    pub size: u32,"]))

    def test_upper_interface_leak_is_never_macro_residue(self):
        # Once LOW's type is `pub`, an upper `impl FromStr for <it> { type Err = macro_error; }` leaks a private
        # type. The message has "macro" in it; as macro_path residue the run would pass and apply its patch.
        token = leak("crate-private", "Token", "src/core.rs", "pub(crate) struct Token;")
        leaked = {"level": "error", "code": {"code": "E0446"}, "message": "private type `macro_error` in public interface",
                  "children": [], "spans": [{"is_primary": True, "file_name": "src/app.rs", "line_start": 9, "line_end": 9}]}
        ok, line, _, status, patched, manifest = self.scripted([([token], []), ([], [leaked])])
        self.assertEqual((line, patched, status), ("VISTOOL_FAIL upper_probe_broken crate=LOW iters=2", False, ""))
        self.assertIn("macro_error", manifest["fail"]["detail"])

    def test_edit_without_the_same_upper_line_fails_closed(self):
        def drifted(cwd):
            core = cwd.parent / "upper/src/core.rs"
            core.write_text("// drift\n" + core.read_text())
            return [leak("crate-private", "Token", "src/core.rs", "pub(crate) struct Token;")]

        ok, line, _, status, patched, manifest = self.scripted([(drifted, []), ([], [])])
        self.assertEqual((line.split(" crate=")[0], patched, status), ("VISTOOL_FAIL upper_probe_broken", False, ""))
        self.assertIn("src/core.rs:", manifest["fail"]["detail"])

    def test_leaked_type_goes_as_far_as_the_interface_and_no_further(self):
        token = leak("crate-private", "Token", "src/core.rs", "pub(crate) struct Token;")
        thing = lambda descr: leak(descr, "Thing", "src/services/store.rs", "pub(super) struct Thing {")
        ok, line, *_, manifest = self.scripted([([token, thing("restricted")], []), ([thing("crate-private")], []), ([], [])])
        self.assertTrue(ok, (line, manifest.get("fail")))
        self.assertEqual([(e["iter"], e["after"]) for e in manifest["edits"]],
                         [(1, "pub struct Token;"), (1, "pub(crate) struct Thing {"), (2, "pub struct Thing {")])
        # A crate-wide interface: rustc stops reporting, and the type stays at `pub(crate)`.
        ok, line, *_, manifest = self.scripted([([thing("restricted")], []), ([], [])])
        self.assertEqual((ok, [e["after"] for e in manifest["final_edits"]]), (True, ["pub(crate) struct Thing {"]))

    def test_e0616_path_is_read_by_the_side_that_reported_it(self):
        # Lower names its own `core::core::Point`; upper names the outer one `probe_lower::core::Point`.
        def nested(repo):
            with open(repo / "src/core.rs", "a") as f:
                f.write("\npub(crate) mod core {\n    pub(crate) struct Point {\n        pub(crate) x: u32,\n    }\n}\n")

        field = lambda path: {"level": "error", "code": {"code": "E0616"}, "children": [], "spans": [],
                              "message": f"field `x` of struct `{path}` is private"}
        for local, path, after in ((True, "core::core::Point", "        pub x: u32,"),
                                   (False, "probe_lower::core::Point", "    pub x: u32,")):
            first = ([field(path)], []) if local else ([], [field(path)])
            ok, line, *_, manifest = self.scripted([first, ([], [])], nested)
            self.assertEqual((ok, [e["after"] for e in manifest["final_edits"]]), (True, [after]), line)

    def test_upper_test_use_of_a_gated_lower_item_is_test_cfg(self):
        # A method in a `#[cfg(test)] impl` (one shares its name with an ungated method) and a fn under
        # `cfg(all(test, unix))`: lower builds none of them, so the shadow line and the list must count them.
        def gated(repo):
            core = repo / "src/core.rs"
            core.write_text(core.read_text() + "\n#[cfg(test)]\nimpl Point {\n    pub(crate) fn probes_mut(&mut self) "
                            "{}\n\n    pub(crate) fn limit(&self) {}\n}\n\n#[cfg(all(test, unix))]\npub(crate) fn fixture_unix() {}\n")

        def use(code, msg):
            return {"level": "error", "code": {"code": code}, "message": msg, "children": [], "_test": True,
                    "spans": [{"is_primary": True, "file_name": "src/app.rs", "line_start": 30, "line_end": 30}]}

        uses = [use("E0599", f"no method named `{n}` found for mutable reference `&mut Point` in the current scope")
                for n in ("probes_mut", "limit")] + [use("E0425", "cannot find function `fixture_unix` in module `crate::core`")]
        ok, line, *_, manifest = self.scripted([([], uses)], gated)
        self.assertTrue(ok and " test_cfg=3 " in line, (line, manifest["residue"]))
        self.assertEqual(manifest["test_cfg_list"]["count"], 3)
        # No declaration to widen: the lower error stands, it is never residue.
        gone = leak("crate-private", "Gone", "src/core.rs", "pub(crate) struct Token;")
        ok, line, *_ = self.scripted([([gone], [])])
        self.assertEqual((ok, line.split(" crate=")[0]), (False, "VISTOOL_FAIL lower_probe_broken"))

    def test_free_fn_in_a_nested_gated_mod_inherits_the_parent_gate(self):
        # mkrxcfg-1 review P2-2: the fn has no gate of its own, only the `#[cfg(test)] mod` around it. Without
        # restricted_defs' block-range check it would be a gate-free restricted namesake and go glob_hidden.
        at = []

        def gated(repo):
            core = repo / "src/core.rs"
            text = core.read_text() + "\n#[cfg(test)]\npub(crate) mod fixtures {\n    pub(crate) mod deep {\n" \
                                      "        pub(crate) fn seeded() {}\n    }\n}\n"
            core.write_text(text)
            at.append(text.split("\n").index("        pub(crate) fn seeded() {}") + 1)

        use = {"level": "error", "code": {"code": "E0425"}, "_test": True, "children": [],
               "message": "cannot find function `seeded` in module `crate::core::fixtures::deep`",
               "spans": [{"is_primary": True, "file_name": "src/app.rs", "line_start": 30, "line_end": 30}]}
        ok, line, *_, manifest = self.scripted([([], [use])], gated)
        self.assertTrue(ok and " test_cfg=1 " in line, (line, manifest["residue"]))
        self.assertEqual([(e["name"], e["definition"]) for e in manifest["test_cfg_items"]],
                         [("seeded", f"src/core.rs:{at[0]}")])

    def test_parent_gate_kinds_decide_test_cfg_or_glob_hidden(self):
        # Only a gate that holds under `test` alone hides the nested fn from a dependency build.
        cases = [("#[cfg(test)]", "test_cfg"), ("#[cfg(all(test, unix))]", "test_cfg"),
                 ("#[cfg(any(test, all(unix, test)))]", "test_cfg"), ("#[cfg(any(test, unix))]", "glob_hidden"),
                 ("#[cfg(not(test))]", "glob_hidden"), ("#[cfg(any(not(test), unix))]", "glob_hidden"),
                 ('#[cfg(any(test, feature = "test-support"))]', "glob_hidden"),
                 ('#[cfg(all(any(test, feature = "test-support"), unix))]', "glob_hidden")]
        layout = SimpleNamespace(x_files={"src/a.rs"}, test_only=set())
        use = {"level": "error", "code": {"code": "E0425"}, "_test": True, "children": [], "spans": [],
               "message": "cannot find function `seeded` in module `crate::a::fixtures`"}
        for gate, want in cases:
            src = [gate, "pub(crate) mod fixtures {", "    pub(crate) fn seeded() {}", "}"]
            got = vistool.classify_residue(use, vistool.restricted_defs(layout, lambda rel: src))
            self.assertEqual(got, want, gate)


class TestCfgList(unittest.TestCase):
    def test_recorded_test_cfg_diagnostic_becomes_a_row(self):
        w, r = widener()
        diag = next(d for d in load("diags-residue.json") if "fixture_value" in d["message"])
        self.assertEqual(vistool.classify_residue(diag, vistool.restricted_defs(Mini.get(), w.lines)), "test_cfg")
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "list.json"
            summary = vistool_testcfg.write_list(out, [diag], r, Mini.get(), w.lines, {"crate": "LOW"})
            doc = json.loads(out.read_text())
        self.assertEqual(summary, {"file": "list.json", "count": 1, "resolved": 1})
        self.assertEqual(doc["by_code"], {"E0425": 1})
        self.assertEqual(doc["items"], [{
            "use_site": "src/app.rs:41", "use_source": "", "item": "crate::core::fixture_value",
            "name": "fixture_value", "definition": "src/core.rs:52", "definition_from": "rustc",
            "definition_candidates": 0, "code": "E0425",
            "message": "cannot find function `fixture_value` in module `crate::core`"}])

    def test_item_paths_per_code(self):
        cases = [("E0432", "unresolved import `crate::a::helper`", ("helper", "crate::a::helper")),
                 ("E0433", "failed to resolve: could not find `fixtures` in `support`", ("fixtures", "support::fixtures")),
                 ("E0412", "cannot find type `Rig` in module `crate::a`", ("Rig", "crate::a::Rig")),
                 ("E0599", "no function or associated item named `for_test` found for struct `Store` in the current "
                           "scope", ("for_test", "Store::for_test")),
                 ("E0425", "cannot find function `h` in this scope", ("h", "h"))]
        for code, msg, want in cases:
            self.assertEqual(vistool_testcfg.item_path({"code": {"code": code}, "message": msg}), want, msg)

    def test_gated_declarations_by_scan(self):
        src = ["pub(crate) fn plain() {}", "#[cfg(all(test, unix))]", "mod tests {", "    pub(crate) fn h() {}", "}",
               "#[cfg(test)]", "impl Store {", "    pub(crate) fn for_test() {}", "}", "#[cfg(any(test, feature = \"test-support\"))]",
               "pub(crate) fn either() {}", "#[cfg(test)]", "pub(crate) fn h() {}"]
        layout = SimpleNamespace(x_files={"src/a.rs"}, test_only=set(), module_at=lambda rel, line: ("a",))
        defs = vistool_testcfg.gated_defs(layout, lambda rel: src)
        self.assertEqual({k: [x[1] for x in v] for k, v in defs.items()},
                         {"tests": [3], "h": [4, 13], "for_test": [8]})
        self.assertEqual(vistool_testcfg.definition("for_test", "Store::for_test", defs)[0][1], 8)
        self.assertEqual(vistool_testcfg.definition("h", "h", defs), (None, 2))
        # An inline `mod test_support {` line belongs to the block it opens; the path names its parent.
        mods = {"test_support": [("src/a.rs", 3, ("a", "test_support")), ("src/b.rs", 9, ("b", "test_support"))]}
        self.assertEqual(vistool_testcfg.definition("test_support", "crate::b::test_support", mods)[0][1], 9)


def real_repo(root, extra=None):
    repo = root / "realws"
    shutil.copytree(FX / "realws", repo)
    for rel, text in (extra or {}).items():
        (repo / rel).parent.mkdir(parents=True, exist_ok=True)
        (repo / rel).write_text(text)
    git = ["git", "-C", str(repo), "-c", "user.name=vistool", "-c", "user.email=vistool@example.invalid"]
    subprocess.run(git[:3] + ["init", "-q"], check=True)
    subprocess.run(git[:3] + ["add", "-A"], check=True)
    subprocess.run(git + ["commit", "-qm", "fixture"], check=True)
    return repo, git


class RealMode(unittest.TestCase):
    def run_real(self, lower, upper=".", extra=None):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = real_repo(Path(tmp), extra)
            with mock.patch.object(vistool, "run_check", side_effect=AssertionError("cargo must not run")):
                return vistool_real.real(repo, lower, upper, out_dir=Path(tmp) / "out", log=lambda *a, **k: None)

    def test_missing_member_fails_without_falling_back_to_shadow(self):
        for lower, upper, extra in (("crates/nope", "upper", None), ("upper", "upper", None),
                                    ("stray", "upper", {"stray/Cargo.toml": '[package]\nname = "stray"\n',
                                                        "stray/src/lib.rs": ""})):
            ok, line, manifest = self.run_real(lower, upper, extra)
            self.assertFalse(ok)
            self.assertTrue(line.startswith("VISTOOL_FAIL no_member mode=real "), line)
            self.assertEqual(manifest["rounds"], [])

    def test_cli_real_mode_needs_a_member(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = real_repo(Path(tmp))
            for argv in (["--real", str(repo), "--out-dir", tmp],
                         ["--real", str(repo), "--lower", "crates/adk-krx", "--out-dir", tmp]):
                buf = io.StringIO()
                with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(io.StringIO()), \
                        mock.patch.object(vistool, "run_check", side_effect=AssertionError("cargo must not run")):
                    self.assertEqual(vistool.main(argv), 2)
                self.assertTrue(buf.getvalue().startswith("VISTOOL_FAIL no_member mode=real "), buf.getvalue())

    def test_symlinked_workspace_path(self):
        # VT2 fix1 review P1-5: macOS temp dirs are symlinks (/var -> /private/var); a symlinked repo path
        # must resolve like the real one.
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = real_repo(Path(tmp))
            link = Path(tmp) / "ws_link"
            link.symlink_to(repo, target_is_directory=True)
            self.assertEqual(sorted(vistool_real.workspace_members(link)), ["lower", "upper"])
            members = vistool_real.workspace_members(link)
            layout = vistool_real.RealLayout(link, members, "lower", "upper", "lower")
            self.assertEqual(layout.side_of("lower/src/core.rs", 3), "x")
            res = vistool_real.RealResolver(link, members, "lower", "upper")
            self.assertEqual(res.rel("lower/src/core.rs", link), ("lower", "lower/src/core.rs"))

    def test_layout_and_resolver_split_by_member(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = real_repo(Path(tmp))
            members = vistool_real.workspace_members(repo)
            self.assertEqual(sorted(members), ["lower", "upper"])
            layout = vistool_real.RealLayout(repo, members, "lower", "upper", "lower")
            self.assertEqual(layout.x_files, {"lower/src/lib.rs", "lower/src/core.rs"})
            self.assertEqual(layout.module_of["lower/src/core.rs"], ("core",))
            self.assertEqual(layout.side_of("lower/src/core.rs", 3), "x")
            self.assertEqual(layout.side_of("upper/src/lib.rs", 3), "above")
            self.assertIsNone(layout.side_of("Cargo.toml"))
            res = vistool_real.RealResolver(repo, members, "lower", "upper")
            self.assertEqual(res.rel("lower/src/core.rs", repo), ("lower", "lower/src/core.rs"))
            self.assertEqual(res.rel("upper/src/lib.rs", repo), ("upper", "upper/src/lib.rs"))
            self.assertEqual(res.rel("/rustc/x/lib.rs", repo)[0], None)

    def test_residue_left_after_convergence_fails(self):
        probe = vistool_real.RealProbe(Path("/nonexistent"), "lower", "upper")
        probe.accept({"residue": {k: {"count": 0} for k in vistool.RESIDUES}})
        with self.assertRaises(vistool.VisFail) as caught:
            probe.accept({"residue": dict({k: {"count": 0} for k in vistool.RESIDUES}, test_cfg={"count": 2})})
        self.assertEqual((caught.exception.reason, caught.exception.detail), ("residue", "test_cfg=2"))


# cargo stand-in: per `-p` package, print each spec diagnostic until its file holds the widened text.
FAKE_CARGO = """import json, sys
from pathlib import Path
ws, spec = Path.cwd(), json.loads(Path(sys.argv[0]).with_suffix(".json").read_text())
member, lib = spec["libs"][sys.argv[sys.argv.index("-p") + 1]]
out = [d for rel, done, d in spec["diags"].get(member, []) if done not in (ws / rel).read_text()]
for d in out:
    print(json.dumps({"reason": "compiler-message", "manifest_path": str(ws / member / "Cargo.toml"),
                      "target": {"src_path": str(ws / lib)}, "message": d}))
sys.exit(101 if out else 0)
"""
STRUCT = "pub(crate) struct {} {{\n    pub(crate) id: u32,\n}}\n"
# The lower lib path leaves its member dir (`../upper/src/low/lib.rs`), like adk-runtime's `../../src`.
OUTSIDE = {"lower/Cargo.toml": '[package]\nname = "lower"\nversion = "0.1.0"\nedition = "2024"\n\n'
                               '[lib]\npath = "../upper/src/low/lib.rs"\n',
           "upper/src/low/lib.rs": "pub(crate) mod a;\npub(crate) mod b;\npub(crate) mod lower;\n",
           # A module named like the crate: `lower::b::Context` from upper is b.rs, not this one.
           "upper/src/low/lower.rs": "pub(crate) mod b {\n    pub(crate) struct Context(pub(crate) u32, u16,);\n}\n",
           "upper/src/low/a.rs": STRUCT.format("Context") + STRUCT.format("Config"),
           "upper/src/low/b.rs": STRUCT.format("Context")}


def diag(code, message, at=None):
    note = [{"message": "defined here", "spans": [{"file_name": at, "line_start": 4, "line_end": 4}]}] if at else []
    return {"level": "error", "code": {"code": code}, "message": message, "children": note,
            "spans": [{"is_primary": True, "file_name": "upper/src/lib.rs", "line_start": 3, "line_end": 3,
                       "column_start": 5}]}


class RealOutsideMember(unittest.TestCase):
    def test_lower_lib_outside_its_member_dir(self):
        a, b, inner = "upper/src/low/a.rs", "upper/src/low/b.rs", "upper/src/low/lower.rs"
        cases = [
            # RED before: the resolver sided a.rs by member dir (upper), so it was cut_residue with 0 edits.
            ("upper", a, "pub struct Config", diag("E0603", "struct `Config` is private", a),
             "VISTOOL_OK", [(a, "pub struct Config {")]),
            # RED before: its src_path is outside lower/, so run_check dropped it and the run was cargo_failed.
            ("lower", a, "never", diag("E0425", "cannot find value `gone` in this scope", a),
             "VISTOOL_FAIL lower_probe_broken", []),
            # RED before: same-named `Context` structs left this E0616 (no definition span) unresolved, and
            # read as module path `lower::b` it picked lower.rs's struct.
            ("upper", b, "pub id", diag("E0616", "field `id` of struct `lower::b::Context<u8>` is private"),
             "VISTOOL_OK", [(b, "    pub id: u32,")]),
            # RED before: rewriting the tuple fields dropped the trailing comma (non_vis_edit).
            ("upper", inner, "pub u32", diag("E0616", "field `0` of struct `lower::lower::b::Context` is private"),
             "VISTOOL_OK", [(inner, "    pub(crate) struct Context(pub u32, u16,);")]),
        ]
        for member, rel, done, d, want_line, want_edits in cases:
            with self.subTest(d["message"]), tempfile.TemporaryDirectory() as tmp:
                repo, _ = real_repo(Path(tmp), OUTSIDE)
                # Keep the diagnostic stub distinct from the runner cargo shim.
                cargo = Path(tmp) / "fake-cargo"
                cargo.write_text(f"#!{sys.executable}\n{FAKE_CARGO}")
                cargo.chmod(0o755)
                cargo.with_suffix(".json").write_text(json.dumps({"diags": {member: [[rel, done, d]]}, "libs": {
                    "lower": ["lower", "upper/src/low/lib.rs"], "upper": ["upper", "upper/src/lib.rs"]}}))
                ok, line, manifest = vistool_real.real(repo, "lower", "upper", out_dir=Path(tmp) / "out",
                                                       cargo=str(cargo), log=lambda *a, **k: None)
                self.assertTrue(line.startswith(want_line + " "), (line, manifest.get("fail")))
                self.assertEqual([(e["file"], e["after"]) for e in manifest["final_edits"]], want_edits)


# Wrappers and incremental settings of the caller (CI's global RUSTC_WRAPPER=sccache, cargo-shim's
# CARGO_INCREMENTAL=1, a ~/.cargo/config.toml rustc-wrapper) must not reach the throwaway fixture build.
CLEAN_CARGO_ENV = {"RUSTC_WRAPPER": "", "CARGO_BUILD_RUSTC_WRAPPER": "", "RUSTC_WORKSPACE_WRAPPER": "",
                   "CARGO_INCREMENTAL": "0", "CARGO_TARGET_DIR": ""}


# Opt-in: the Script checks guards shard runs without a Rust toolchain contract; lanes and the cargo
# shard set AGENTDESK_VISTOOL_E2E=1.
@unittest.skipUnless(os.environ.get("AGENTDESK_VISTOOL_E2E") == "1" and shutil.which("cargo") and shutil.which("git"),
                     "set AGENTDESK_VISTOOL_E2E=1 (cargo and git required)")
@mock.patch.dict(os.environ, CLEAN_CARGO_ENV)
class EndToEnd(unittest.TestCase):
    def test_upward_reexport_stays_and_the_run_completes(self):
        # P1-2: an X re-export of an above pub(crate) item is cut residue; every other widening still lands.
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            with open(repo / "src/app.rs", "a") as f:
                f.write("\npub(crate) struct AboveSecret;\n")
            with open(repo / "src/core.rs", "a") as f:
                f.write("\npub(crate) use crate::app::AboveSecret;\n")
            web = (repo / "src/services/web.rs").read_text()
            (repo / "src/services/web.rs").write_text(
                web.replace("    made.size\n", "    let _secret = crate::core::AboveSecret;\n    made.size\n"))
            subprocess.run(git + ["commit", "-qam", "upward re-export"], check=True)
            out = Path(tmp) / "out"
            ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=out, apply=True,
                                                 log=lambda *a, **k: None)
            self.assertTrue(ok, (line, manifest.get("fail"), manifest.get("unresolved")))
            # The upper residue (E0603 on AboveSecret) masks rustc's field-privacy pass, so `Span.lo` (E0451)
            # is the one widening of the clean run that cannot show up here; the manifest says so.
            self.assertRegex(line, r" edits=21 cut_residue=1 ")
            self.assertTrue(manifest["privacy_pass_masked"])
            self.assertNotIn("pub lo: u32", (repo / "src/core.rs").read_text())
            self.assertIn("pub(crate) use crate::app::AboveSecret;", (repo / "src/core.rs").read_text())
            check = subprocess.run(["cargo", "check", "--all-targets", "--quiet"], cwd=repo, capture_output=True,
                                   text=True, env=dict(os.environ, CARGO_TARGET_DIR=str(Path(tmp) / "t")))
            self.assertEqual(check.returncode, 0, check.stderr[-2000:])

    def test_real_workspace_converges_and_is_idempotent(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = real_repo(Path(tmp))
            out = Path(tmp) / "out"
            ok, line, manifest = vistool_real.real(repo, "lower", "upper", out_dir=out, apply=True,
                                                   log=lambda *a, **k: None)
            self.assertTrue(ok, (line, manifest.get("fail"), manifest.get("unresolved"), manifest.get("residue")))
            self.assertRegex(line, r"^VISTOOL_OK mode=real crate=lower upper=upper base=[0-9a-f]{40} iters=\d+ "
                                   r"files=2 edits=5 residue=0 glob_risk=0$")
            self.assertTrue(manifest["equiv"].startswith("class=vis"), manifest["equiv"])
            core = (repo / "lower/src/core.rs").read_text()
            for widened in ("pub struct Config {", "    pub limit: u32,", "    pub fn new() -> Self {",
                            "pub fn helper() -> u32 {", "#[cfg(test)]\npub(crate) fn fixture_value"):
                self.assertIn(widened, core)
            self.assertIn("pub mod core;", (repo / "lower/src/lib.rs").read_text())
            diff = subprocess.run(git[:3] + ["diff", "--stat", "--", "upper", "Cargo.toml"], capture_output=True, text=True)
            self.assertEqual(diff.stdout, "")
            self.assertEqual(json.loads((out / "vistool-real-lower-test-cfg.json").read_text())["count"], 0)
            self.assertFalse((repo / "target" / "crate_split_probe").exists())
            check = subprocess.run(["cargo", "check", "--workspace", "--all-targets", "--quiet"], cwd=repo,
                                   capture_output=True, text=True, env=dict(os.environ, CARGO_TARGET_DIR=str(Path(tmp) / "t")))
            self.assertEqual(check.returncode, 0, check.stderr[-2000:])
            subprocess.run(git + ["commit", "-qam", "widened"], check=True)
            ok, line, _ = vistool_real.real(repo, "lower", "upper", out_dir=out, log=lambda *a, **k: None)
            self.assertTrue(ok, line)
            self.assertIn(" iters=1 files=0 edits=0 residue=0 ", line)

    def test_real_test_cfg_residue_fails_with_the_list(self):
        upper = (FX / "realws/upper/src/lib.rs").read_text().replace(
            "assert_eq!(super::total(), 5);", "assert_eq!(super::total() + lower::core::fixture_value(), 12);")
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = real_repo(Path(tmp), {"upper/src/lib.rs": upper})
            out = Path(tmp) / "out"
            ok, line, manifest = vistool_real.real(repo, "lower", "upper", out_dir=out, apply=True,
                                                   log=lambda *a, **k: None)
            self.assertFalse(ok)
            self.assertTrue(line.startswith("VISTOOL_FAIL residue mode=real crate=lower "), line)
            self.assertEqual(manifest["fail"]["detail"], "test_cfg=1")
            doc = json.loads((out / "vistool-real-lower-test-cfg.json").read_text())
            self.assertEqual([(i["use_site"], i["item"], i["definition"], i["definition_from"], i["code"])
                              for i in doc["items"]],
                             [("upper/src/lib.rs:11", "lower::core::fixture_value", "lower/src/core.rs:16", "rustc",
                               "E0425")])
            self.assertIn("| test_cfg | 1 | T/M test-support |", "\n".join(vistool_real.residue_table(manifest)))
            status = subprocess.run(git[:3] + ["status", "--porcelain"], capture_output=True, text=True).stdout
            self.assertEqual(status, "")
            self.assertTrue((out / "vistool-real-lower-partial.patch").read_text())

    def test_reexport_through_an_above_module_leaves_upper_untouched(self):
        # VT2 review P1-6: LOW -> UP module re-export -> LOW definition; --apply must not edit the UP file.
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            with open(repo / "src/app.rs", "a") as f:
                f.write("\npub(crate) use crate::core::util;\n")
            with open(repo / "src/core.rs", "a") as f:
                f.write("\npub(crate) use crate::app::util::tidy as app_tidy;\n")
            web = (repo / "src/services/web.rs").read_text()
            (repo / "src/services/web.rs").write_text(
                web.replace("    made.size\n", "    made.size + crate::core::app_tidy(1)\n"))
            subprocess.run(git + ["commit", "-qam", "re-export through app"], check=True)
            app = (repo / "src/app.rs").read_text()
            ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=Path(tmp) / "out",
                                                 apply=True, log=lambda *a, **k: None)
            self.assertTrue(ok, (line, manifest.get("fail"), manifest.get("unresolved")))
            self.assertEqual((repo / "src/app.rs").read_text(), app)
            self.assertNotIn("src/app.rs", {e["file"] for e in manifest["final_edits"]})
            self.assertEqual(manifest["residue"]["cut_residue"]["count"], 1, line)

    def test_gated_item_behind_a_dev_dependency_is_widened(self):
        # Lower builds with `test-support` on, so a gated item an upper test reads is a visibility edit.
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            for rel, text in (("dd/Cargo.toml", '[package]\nname = "dd"\nversion = "0.1.0"\nedition = "2024"\n'),
                              ("dd/src/lib.rs", "pub const SEVEN: u32 = 7;\n"),
                              ("Cargo.toml", '\n[dev-dependencies]\ndd = { path = "dd" }\n'),
                              ("src/core.rs", '\n#[cfg(any(test, feature = "test-support"))]\n'
                                              "pub(crate) fn gated() -> u32 {\n    dd::SEVEN\n}\n"
                                              '\n#[cfg(any(test, feature = "test-support"))]\n'
                                              "pub(crate) struct Hidden;\n"
                                              '\n#[cfg(any(test, feature = "test-support"))]\n'
                                              "pub fn exposes() -> Hidden {\n    Hidden\n}\n"),
                              ("src/app.rs", "\n#[cfg(test)]\nmod gated_tests {\n    #[test]\n    fn reads_gated() {\n"
                                             "        assert_eq!(crate::core::gated(), 7);\n    }\n}\n")):
                (repo / rel).parent.mkdir(parents=True, exist_ok=True)
                with open(repo / rel, "a") as f:
                    f.write(text)
            subprocess.run(git[:3] + ["add", "-A"], check=True)
            subprocess.run(git + ["commit", "-qm", "gated"], check=True)
            ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=Path(tmp) / "out",
                                                 apply=True, log=lambda *a, **k: None)
            self.assertTrue(ok and " test_cfg=0 " in line, (line, manifest.get("fail")))
            self.assertIn("pub fn gated() -> u32 {", (repo / "src/core.rs").read_text())
            # Upper never names `Hidden`: only lower's own check, built with the feature, reports it.
            self.assertIn("pub struct Hidden;", (repo / "src/core.rs").read_text())

    def test_nested_deep_key_and_feature_gated_deep_leaf(self):
        gated = (("src/core.rs", '\n#[cfg(any(test, feature = "test-support"))]\npub(crate) mod gated;\n'),
                 ("src/core/gated.rs", "pub(crate) fn hidden() -> u32 {\n    7\n}\n"),
                 ("src/app.rs", "\n#[cfg(test)]\nmod gated_tests {\n    #[test]\n    fn reads_gated() {\n"
                                "        assert_eq!(crate::core::gated::hidden(), 7);\n    }\n}\n"))
        # A group only another feature (or `test`) opens: lower has no such module, and a test-only field use
        # behind it must still be found. `sup` is the control `test-support` opens in lower.
        other = (("src/lib.rs", '\n#[cfg(any(test, feature = "optional"))]\nmod opt;\n'
                                '#[cfg(any(test, feature = "test-support"))]\nmod sup;\n'),
                 ("src/opt.rs", ""), ("src/sup.rs", "pub fn one() -> u32 {\n    1\n}\n"),
                 ("src/core.rs", "\npub struct Probe {\n    pub(crate) depth: u32,\n}\n"),
                 ("src/app.rs", "\n#[cfg(test)]\nmod sup_tests {\n    #[test]\n    fn reads_sup() {\n"
                                "        let _probe = crate::core::Probe { depth: 2 };\n"
                                "        assert_eq!(crate::sup::one(), 1);\n    }\n}\n"))
        # HIGH names LOW's `Status`; once that is `pub`, the error type its `FromStr` impl names leaks (E0446).
        leaked = (("src/services/store.rs", "\npub(super) enum Status {\n    On,\n}\n\npub(super) struct BadStatus;\n\n"
                                            "impl std::str::FromStr for Status {\n    type Err = BadStatus;\n\n"
                                            "    fn from_str(_: &str) -> Result<Self, Self::Err> {\n"
                                            "        Ok(Status::On)\n    }\n}\n"),
                  ("src/services/web.rs", "\npub(super) fn parses() -> bool {\n"
                                          "    \"on\".parse::<super::store::Status>().is_ok()\n}\n"))
        # (LOW, HIGH, files appended to the fixture, (summary part, file, widened line)) of a run that applies.
        for low, high, extra, want in (
                (["core", "core::util", "services::store"], MINI_HIGH, (), None),
                (["core::gated"], MINI_HIGH + ["core", "services::store"], gated,
                 (" edits=1 cut_residue=0 test_cfg=0 ", "src/core/gated.rs", "pub fn hidden() -> u32 {")),
                (["core", "opt", "services::store", "sup"], MINI_HIGH, other,
                 (" cut_residue=0 test_cfg=0 ", "src/core.rs", "    pub depth: u32,")),
                (["core", "services::store"], MINI_HIGH, leaked,
                 (" cut_residue=0 test_cfg=0 ", "src/services/store.rs", "pub struct BadStatus;"))):
            with self.subTest(low=low), tempfile.TemporaryDirectory() as tmp:
                repo, git = fixture_repo(Path(tmp))
                for rel, text in extra:
                    with open(repo / rel, "a") as f:
                        f.write(text)
                subprocess.run(git[:3] + ["add", "-A"], check=True)
                subprocess.run(git + ["commit", "-qm", "deep", "--allow-empty"], check=True)
                split(low, high, path=Path(tmp) / "partition.json")
                out = Path(tmp) / "out"
                ok, line, manifest = vistool.vistool(repo, Path(tmp) / "partition.json", "LOW", out_dir=out,
                                                     apply=True, log=lambda *a, **k: None)
                self.assertTrue(ok, (line, manifest.get("fail"), manifest.get("unresolved")))
                if not extra:
                    # A key naming a module the group already owns changes nothing.
                    self.assertEqual((out / "vistool-LOW.patch").read_text("utf-8"),
                                     (FX / "mini.expected.patch").read_text("utf-8"))
                    continue
                # A leaf `test-support` opens is re-exported from lower, so its item is a visibility edit.
                self.assertIn(want[0], line)
                self.assertIn(want[2], (repo / want[1]).read_text())

    def test_fixture_shadow_run(self):
        # Outside the repository on purpose: a throwaway fixture crate, not an agentdesk build.
        with tempfile.TemporaryDirectory() as tmp:
            repo, git = fixture_repo(Path(tmp))
            out = Path(tmp) / "out"
            ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=out, apply=True,
                                                 log=lambda *a, **k: None)
            self.assertTrue(ok, (line, manifest.get("fail"), manifest.get("unresolved")))
            self.assertRegex(line, r"^VISTOOL_OK crate=LOW base=[0-9a-f]{40} iters=\d+ files=3 edits=22 "
                                   r"cut_residue=0 test_cfg=0 impl_residue=0 glob_risk=2$")
            expected = (FX / "mini.expected.patch").read_text("utf-8")
            check = subprocess.run(git[:3] + ["apply", "--check", "-R", str(out / "vistool-LOW.patch")],
                                   capture_output=True, text=True)
            self.assertEqual(check.returncode, 0, check.stderr)  # applied already, so it must reverse cleanly
            self.assertEqual((out / "vistool-LOW.patch").read_text("utf-8"), expected)
            self.assertFalse((repo / "target" / "crate_split_probe").exists())
            self.assertFalse(manifest["privacy_pass_masked"])
            subprocess.run(git + ["commit", "-qam", "widened"], check=True)
            ok, line, manifest = vistool.vistool(repo, repo / "partition.json", "LOW", out_dir=out,
                                                 log=lambda *a, **k: None)
            self.assertTrue(ok, line)
            self.assertIn(" iters=1 files=0 edits=0 ", line)


if __name__ == "__main__":
    unittest.main()
