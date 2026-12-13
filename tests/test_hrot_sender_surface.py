import importlib.util
import io
import sys
import unittest
from unittest import mock
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
spec = importlib.util.spec_from_file_location("hrot_sender", ROOT / "scripts/check_hrot_sender_surface.py")
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)

OTHER = "src/services/discord/other.rs"
ACTOR = "src/services/tui_o/writer/actor/transition.rs"
AUTOMATIC = "src/services/discord/health/o_transition/automatic.rs"
SURFACE = {
    guard.PORT: "pub struct TransitionPort;\n"
                "impl TransitionPort {\n"
                "    pub async fn request(&self, o: Operation, c: C) -> R { self.request_as(self, o, c).await }\n"
                "    async fn request_as(&self, a: &A, o: Operation, c: C) -> R { send(a, o, c).await }\n"
                "}\n",
    guard.HOST: "fn open(g: G, w: W) { let (port, rx) = TransitionPort::new(1, g, w); }\n",
    ACTOR: "fn apply(o: Operation) { match o { Operation::Apply(r, d) => run(r, d), _ => () } }\n",
    AUTOMATIC: "use crate::services::tui_o::writer::transition_port::Operation;\n"
               "async fn sweep(p: P, r: R, d: D) {\n"
               "    let q = p.request(Operation::Apply(job(), d), c).await;\n"
               "    r.with_transition_reply(1, &p, q, |_| ());\n"
               "}\n",
}


class SenderSurfaceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sources = dict(SURFACE)

    def with_source(self, path, text):
        sources = dict(self.sources)
        sources[path] = sources.get(path, "") + text
        return guard.errors(sources)

    def test_fixture_surface_passes(self):
        self.assertEqual(guard.errors(self.sources), [])

    def test_cli_checks_candidates_before_reading_the_last_source(self):
        sources = {
            ACTOR: "fn f(p: P) { p.request(o, c); }",
            guard.RETIRED_ROUTE: "",
            AUTOMATIC: "",
            "src/tests/ignored.rs": "fn f() { Operation::Apply(job()); }",
            OTHER: "fn f(p: P) { p.request_as(o, c); }",
        }
        expected = guard.errors(sources)
        self.assertEqual(expected, [
            f"{OTHER}: calls request_as outside the port",
            f"{ACTOR}: sends on a transition port outside the automatic sweep",
            f"{guard.RETIRED_ROUTE}: retired operator route must remain absent",
        ])
        events = []
        check = guard.file_errors

        def read_text(path):
            name = str(path.relative_to(ROOT))
            events.append(("read", name))
            return sources[name]

        def file_errors(path, code):
            events.append(("check", path))
            return check(path, code)

        with (
            mock.patch.object(Path, "rglob", return_value=[ROOT / path for path in sources]),
            mock.patch.object(Path, "read_text", read_text),
            mock.patch.object(guard, "file_errors", file_errors),
            mock.patch("sys.stdout", new_callable=io.StringIO) as output,
        ):
            self.assertTrue(guard.main())
        self.assertEqual(output.getvalue().splitlines(), expected)
        self.assertLess(events.index(("check", OTHER)), events.index(("read", max(sources))))
        self.assertEqual([path for event, path in events if event == "read"], sorted(sources))

    def test_another_sender_is_red(self):
        for path, text in (
            (OTHER, "use crate::services::tui_o::writer::transition_port::Operation;\n"
                    "fn f(p: P) { p.request(Operation::Inspect(r), c); }\n"),
            (ACTOR, "\nfn f(p: P) { p.request(Operation::Inspect(r), c); }\n"),
            (ACTOR, "\nfn f(p: P) { p.request_as(&p, o, c); }\n"),
            (OTHER, "use crate::services::tui_o::writer::host::process_readiness;\n"
                    "fn f() { process_readiness().transition(1); }\n"),
            (OTHER, "fn f(r: R) { r.with_transition_reply(1, &p, reply, |_| ()); }\n"),
            (ACTOR, "\nfn f() { let (p, r) = TransitionPort::new(1, g, w); }\n"),
            (ACTOR, "\nuse super::transition_port::Operation as Op;\n"),
            (ACTOR, "\nasync fn f(p: P, o: O, c: C) { p.request(o, c).await; }\n"),
            (ACTOR, "\nasync fn f(p: P) { TransitionPort::request_as(&p, &p, o, c).await; }\n"),
            (OTHER, "async fn f(p: P) { <Port>::request_as(&p, &p, o, c).await; }\n"),
        ):
            with self.subTest(text=text[-60:]):
                self.assertTrue(self.with_source(path, text))

    def test_retired_route_sender_is_red(self):
        text = "\nasync fn f(p: P) { p.request(o, c).await; }\n"
        self.assertTrue(self.with_source("src/server/routes/o_transition.rs", text))

    def test_apply_is_built_only_in_automatic(self):
        built = "\nfn f(r: R, d: D) -> Operation { Operation::Apply(make(r), d) }\n"
        self.assertEqual(self.with_source(AUTOMATIC, built), [])
        for path in (ACTOR, OTHER, "src/server/routes/o_transition.rs"):
            with self.subTest(path=path):
                self.assertTrue(self.with_source(path, built))
        arm = "\nfn f(o: Operation) { match o { Operation::Apply(r, (d)) => (), _ => () } }\n"
        self.assertEqual(self.with_source(ACTOR, arm), [])

    def test_automatic_apply_is_built_only_in_automatic(self):
        built = "\nfn f(r: R, d: D, i: I) -> Operation { Operation::AutomaticApply(r, d, i) }\n"
        self.assertEqual(self.with_source(AUTOMATIC, built), [])
        self.assertTrue(self.with_source(ACTOR, built))
        self.assertTrue(self.with_source(OTHER, built))

    def test_automatic_sweep_may_send_and_consume_its_own_reply(self):
        sent = ("\nuse crate::services::tui_o::writer::transition_port::Operation;\n"
                "async fn f(p: P, r: R) { let q = p.request(o, c).await; "
                "r.with_transition_reply(1, &p, q, |_| ()); }\n")
        self.assertEqual(self.with_source(AUTOMATIC, sent), [])

    def test_missing_automatic_sweep_is_red(self):
        sources = dict(self.sources)
        sources.pop(AUTOMATIC, None)
        self.assertTrue(guard.errors(sources))

    def test_test_gated_and_comment_mentions_pass(self):
        gated = ("\n#[cfg(test)]\nfn f(p: P) { p.request(Operation::Inspect(r), c); }\n"
                 "// p.request_as(&p, Operation::Apply(r), c)\n")
        self.assertEqual(self.with_source(ACTOR, gated), [])

    def test_test_support_gate_keeps_production_sends_visible(self):
        send = "\nfn f(p: P) { p.request(Operation::Inspect(r), c); }\n"
        fixture = '\n#[cfg(any(test, feature = "test-support"))]' + send
        self.assertEqual(self.with_source(ACTOR, fixture), [])
        for predicate in ('any(test, feature = "production")', 'feature = "test-support"'):
            with self.subTest(predicate=predicate):
                self.assertTrue(self.with_source(ACTOR, f"\n#[cfg({predicate})]" + send))

    def test_unrelated_files_skip_lexing_but_port_free_request_as_stays_red(self):
        unrelated = "fn unrelated() { http.request(url); }\n"
        send = "async fn f(p: P) { <Port>::request_as(&p, &p, o, c).await; }\n"
        with mock.patch.object(guard, "production", wraps=guard.production) as spy:
            found = guard.errors({AUTOMATIC: "", "src/services/x.rs": unrelated, OTHER: send})
        self.assertEqual(([call.args[0] for call in spy.call_args_list], found),
                         ([send], [f"{OTHER}: calls request_as outside the port"]))


if __name__ == "__main__":
    unittest.main()
