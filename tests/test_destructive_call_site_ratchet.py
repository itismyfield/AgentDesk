"""Contract and discrimination tests for the #5071 T3-A4 ratchet."""

from __future__ import annotations

import importlib.util
import copy
import functools
import io
import json
import shutil
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock
from scripts.ci.script_check_registry import registry_text


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/check_destructive_call_site_ratchet.py"
SPEC = importlib.util.spec_from_file_location("destructive_call_site_ratchet", SCRIPT)
ratchet = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ratchet)


def write(root: Path, rel: str, body: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")


COMMITTED_CLEANUP_CALL = "fn settle() { cleanup::reconcile_already_committed_after_edit_failure(ctx).await; }\n"


def write_committed_cleanup_callers(root: Path) -> None:
    for rel in ratchet.COMMITTED_CLEANUP_CALLERS:
        write(root, rel, COMMITTED_CLEANUP_CALL)


def empty_counts() -> dict[str, dict[str, int]]:
    return {category: {} for category in ratchet.CATEGORIES}


@functools.lru_cache(maxsize=None)
def scan_baseline_listed_files() -> tuple[dict[str, dict[str, int]], dict[str, int]]:
    baseline, _payload = ratchet.load_baseline(ROOT / ratchet.BASELINE_PATH)
    listed = set(ratchet.MANAGED_TMUX_KILL_ALLOWED)
    for category in ("registry_remove", *ratchet.FENCE_PAIR, *ratchet.WARRANT_PAIR):
        listed.update(baseline.get(category, {}))
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for rel in listed:
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / rel, root / rel)
        return ratchet.scan(root)


class SourceContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.actual, cls.registry_subcounts = scan_baseline_listed_files()
        cls.baseline, cls.payload = ratchet.load_baseline(ROOT / ratchet.BASELINE_PATH)

    def test_input_executors_have_no_direct_tmux_primitive_calls(self) -> None:
        paths = [
            "src/services/claude_tui/host_input.rs",
            "src/services/codex_tui/host_input.rs",
            "src/services/tui_input/actor/pane.rs",
            "src/services/tui_input/submission_tmux.rs",
            "src/services/claude_tui/busy_inject.rs",
            "src/services/claude_tui/busy_inject/stash.rs",
            "src/services/codex_tui/busy_inject.rs",
            "src/services/discord/queue_io/input_owner/effect/codex.rs",
        ]
        for path in paths:
            code = ratchet.RUST_LEXER._production_text(ROOT / path)
            for category, pattern in ratchet.TMUX_BOUNDARY_PATTERNS.items():
                with self.subTest(path=path, category=category):
                    self.assertNotRegex(code, pattern)
            self.assertNotRegex(code, r"\b(?:Command\s*::\s*new|runtime_command)\s*\(")

    def test_registry_remeasurement_and_p2_1_classification_are_explicit(self) -> None:
        self.assertEqual(
            self.registry_subcounts,
            {
                "direct_channel_remove": 1,
                "remove_if_current": 3,
                "cancel_and_remove_if_current": 0,
                "remove_locked_helper": 2,
            },
        )
        watcher_backstop = ROOT / "src/services/discord/turn_finalizer/watcher_backstop.rs"
        production = ratchet.RUST_LEXER._production_text(watcher_backstop)
        self.assertNotRegex(production, ratchet.REGISTRY_PATTERNS["direct_channel_remove"])

    def test_fenced_binder_is_the_foreign_recovery_call_site(self) -> None:
        self.assertEqual(
            self.actual["identity_fence_bind"],
            {
                "src/services/discord/tui_direct_pending_start/foreign_recovery.rs": 1,
            },
        )
        # The owner file both defines and re-spells the binder; counting it would
        # make the category track the implementation instead of its callers.
        self.assertNotIn(ratchet.REGISTRY_OWNER, self.actual["identity_fence_bind"])
        owner_production = ratchet.RUST_LEXER._production_text(ROOT / ratchet.REGISTRY_OWNER)
        self.assertRegex(owner_production, ratchet.IDENTITY_FENCE_PATTERN)

    def test_every_fenced_site_binds_both_s4_conjuncts(self) -> None:
        # #5071 relay-tail S4 r2 (P1-2 ①): the delivery conjunct rides on a
        # SECOND binder, and the growth ratchet cannot see it disappear — losing
        # `.with_terminal_delivery_fence(..)` is a decrease, which this ratchet
        # allows by design. The pairing pass is what makes the two move together.
        self.assertEqual(
            self.actual["delivery_fence_bind"],
            {
                "src/services/discord/tui_direct_pending_start/foreign_recovery.rs": 1,
            },
        )
        self.assertEqual(self.actual["delivery_fence_bind"], self.actual["identity_fence_bind"])
        self.assertNotIn(ratchet.REGISTRY_OWNER, self.actual["delivery_fence_bind"])
        owner_production = ratchet.RUST_LEXER._production_text(ROOT / ratchet.REGISTRY_OWNER)
        self.assertRegex(owner_production, ratchet.DELIVERY_FENCE_PATTERN)
        self.assertEqual(ratchet.pairing_errors(self.actual), [])

    def test_ci_wiring_runs_scanner(self) -> None:
        wiring = registry_text(ROOT)
        self.assertIn("check_destructive_call_site_ratchet.py --check", wiring)

    def test_ci_wiring_checks_baseline_against_head(self) -> None:
        wiring = registry_text(ROOT)
        self.assertIn(
            '"$PYTHON" scripts/check_destructive_call_site_ratchet.py --check\n'
            "git diff --exit-code HEAD -- scripts/destructive_call_site_baseline.json\n",
            wiring,
        )

    def test_fs_unlink_ratchet_allows_decreases_and_blocks_growth(self) -> None:
        path = "src/services/probe.rs"
        baseline = {category: {} for category in ratchet.CATEGORIES}
        baseline["fs_unlink"] = {path: 2}

        reduced = {category: {} for category in ratchet.CATEGORIES}
        reduced["fs_unlink"] = {path: 1}
        self.assertEqual(ratchet.growth_errors(reduced, baseline), [])

        snapshot = ratchet._snapshot(
            reduced,
            {
                "direct_channel_remove": 0,
                "remove_if_current": 0,
                "cancel_and_remove_if_current": 0,
                "remove_locked_helper": 0,
            },
            "test-sha",
        )
        regenerated = {
            category: value["files"]
            for category, value in snapshot["categories"].items()
        }
        self.assertEqual(regenerated["fs_unlink"], {path: 1})

        increased = {category: {} for category in ratchet.CATEGORIES}
        increased["fs_unlink"] = {path: 3}
        errors = ratchet.growth_errors(increased, regenerated)
        self.assertEqual(
            errors,
            [f"fs_unlink: GROWTH in {path}: found 3x, baseline 1x"],
        )

    def test_baseline_prose_is_advisory(self) -> None:
        original = self.payload
        self.payload = copy.deepcopy(original)
        for category in self.payload["categories"].values():
            category["comment"] = "Updated explanation."
        try:
            self.test_registry_remeasurement_and_p2_1_classification_are_explicit()
            self.test_fenced_binder_is_the_foreign_recovery_call_site()
            self.test_every_fenced_site_binds_both_s4_conjuncts()
        finally:
            self.payload = original


class RatchetDiscriminationTests(unittest.TestCase):
    def test_registry_consumers_across_src_require_reviewed_counts(self) -> None:
        for rel in (
            "src/services/discord/probe.rs",
            "src/services/discord/health/probe.rs",
            "src/services/other.rs",
            "src/domain/probe.rs",
        ):
            for receiver in ("shared.tmux_watchers", "engine.watcher_registry"):
                with self.subTest(path=rel, receiver=receiver), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    write(root, rel, "fn probe() { " + receiver + ".remove_locked(guard, channel); "
                          + receiver + ".under_identity_fence(identity)"
                          ".with_terminal_delivery_fence(delivery); }")
                    actual, subcounts = ratchet.scan(root)
                    for category in ("registry_remove", "identity_fence_bind", "delivery_fence_bind"):
                        self.assertEqual(actual[category], {rel: 1})
                    self.assertEqual(subcounts["direct_channel_remove"], 1)
                    self.assertEqual(len(ratchet.growth_errors(actual, empty_counts())), 3)
                    self.assertEqual(ratchet.pairing_errors(actual), [])

    def test_registry_owner_exclusions_are_exact_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            body = ("fn probe() { state.remove_tmux_session_locked(guard, name); "
                    "state.under_identity_fence(identity).with_terminal_delivery_fence(delivery); }")
            for owner in (
                "src/services/discord/tmux_watcher_registry.rs",
                "src/services/discord/health/relay_state.rs",
            ):
                write(root, owner, body)
            child = "src/services/discord/health/relay_state/probe.rs"
            write(root, child, body)
            actual, subcounts = ratchet.scan(root)
            for category in ("registry_remove", "identity_fence_bind", "delivery_fence_bind"):
                self.assertEqual(actual[category], {child: 1})
            self.assertEqual(subcounts["remove_locked_helper"], 1)

    DECLARED_CLOSE_SITES = {
        "src/services/discord/fixtures/herdr_termination_rig_socket.rs": 1,
        "src/services/discord/tui_prompt_relay/relay_e2e/herdr_terminate_e2e_tests.rs": 1,
        "src/services/discord/tui_prompt_relay/relay_e2e/herdr_terminate_o_real_tests.rs": 2,
        "src/services/session_host/herdr/launch_host_tests.rs": 1,
        "src/services/session_host/herdr/model.rs": 5,
        "src/services/session_host/herdr_gate.rs": 6,
        "src/services/session_host/herdr_gate_tests.rs": 4,
        "src/services/session_host/herdr_host.rs": 2,
        "src/services/session_host/herdr_terminate_real_tests.rs": 1,
    }

    def test_declared_close_sites_pass_without_baseline_growth(self) -> None:
        actual = empty_counts()
        actual["host_terminate"] = dict(self.DECLARED_CLOSE_SITES)
        self.assertEqual(ratchet.growth_errors(actual, empty_counts()), [])
        self.assertEqual(ratchet.owner_only_errors(actual, empty_counts()), [])

    def test_declared_close_sites_round_trip_without_becoming_baseline_owners(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path, ceiling in self.DECLARED_CLOSE_SITES.items():
                write(root, path, 'let method = "pane.close";\n' * ceiling)
            write(root, ratchet.HOST_TERMINATE_OWNER, 'let method = "pane.close";\n')
            actual, subcounts = ratchet.scan(root)
            self.assertEqual(
                actual["host_terminate"],
                {**self.DECLARED_CLOSE_SITES, ratchet.HOST_TERMINATE_OWNER: 1},
            )
            path = root / "baseline.json"
            ratchet.write_baseline(path, actual, subcounts, "a" * 40)
            baseline, _ = ratchet.load_baseline(path)
        self.assertEqual(ratchet.growth_errors(actual, baseline), [])
        self.assertEqual(ratchet.owner_only_errors(actual, baseline), [])
        self.assertEqual(baseline["host_terminate"], {ratchet.HOST_TERMINATE_OWNER: 1})

    def test_new_close_site_is_red_at_one_spelling(self) -> None:
        outside = "src/services/session_host/herdr/new_close.rs"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, outside, "let close = HerdrRequest::PaneClose;\n")
            actual, _ = ratchet.scan(root)
        self.assertEqual(actual["host_terminate"], {outside: 1})
        growth = ratchet.growth_errors(actual, empty_counts())
        ownership = ratchet.owner_only_errors(actual, empty_counts())
        self.assertEqual(len(growth), 1)
        self.assertEqual(len(ownership), 1)
        self.assertIn("UNLISTED", growth[0])
        self.assertIn(outside, ownership[0])

    def test_declared_close_site_growth_is_red_even_if_baseline_lists_it(self) -> None:
        for path, ceiling in self.DECLARED_CLOSE_SITES.items():
            with self.subTest(path=path):
                actual = empty_counts()
                actual["host_terminate"] = {path: ceiling + 1}
                pinned = empty_counts()
                pinned["host_terminate"] = {path: ceiling + 1}
                errors = ratchet.growth_errors(actual, pinned)
                self.assertEqual(len(errors), 1)
                self.assertIn(f"GROWTH in {path}", errors[0])

    MUTATIONS = {
        "tmux_kill": (
            "src/t3a4_probe.rs",
            'crate::services::platform::tmux::kill_session("probe", "probe");\n',
        ),
        "watcher_cancel": (
            "src/t3a4_probe.rs",
            "cancel.store(true, Ordering::Release);\n",
        ),
        "process_kill": (
            "src/services/discord/t3a4_probe.rs",
            "crate::services::process::kill_pid_tree(42);\n",
        ),
        "registry_remove": (
            "src/services/discord/t3a4_probe.rs",
            "shared.tmux_watchers.remove(&channel);\n",
        ),
        "identity_fence_bind": (
            "src/services/discord/t3a4_probe.rs",
            "shared.tmux_watchers.under_identity_fence(fence);\n",
        ),
        "delivery_fence_bind": (
            "src/services/discord/t3a4_probe.rs",
            "view.with_terminal_delivery_fence(delivery);\n",
        ),
        "inflight_row_clear_call": (
            "src/services/discord/t3a4_probe.rs",
            "inflight::clear_inflight_state(&provider, channel_id);\n",
        ),
        "fs_unlink": (
            "src/services/probe.rs",
            "std::fs::remove_file(path);\n",
        ),
        "structural_candidate_apply": (
            "src/services/discord/t3a4_probe.rs",
            "structural_candidate_apply(candidate);\n",
        ),
        "destructive_warrant_bind": (
            "src/services/discord/t3a4_probe.rs",
            "destructive_warrant_bind(candidate);\n",
        ),
        "host_terminate": (
            "src/services/session_host/herdr/probe.rs",
            'let method = "pane.close";\n',
        ),
    }

    def test_fake_callsite_mutations_are_unlisted(self) -> None:
        for category, (rel, body) in self.MUTATIONS.items():
            with self.subTest(category=category), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                write(root, rel, body)
                actual, _subcounts = ratchet.scan(root)
                errors = ratchet.growth_errors(actual, empty_counts())
                self.assertEqual(len(errors), 1)
                self.assertIn(f"{category}: UNLISTED call site", errors[0])

    def test_dropping_a_delivery_fence_is_red_even_though_growth_allows_it(self) -> None:
        """The whole point of the pairing pass, stated as a discrimination test.

        A site that keeps `under_identity_fence(..)` and loses
        `.with_terminal_delivery_fence(..)` is a silently unfenced destructive
        removal. Its `registry_remove` and `identity_fence_bind` counts are
        unchanged and its `delivery_fence_bind` count DECREASED, so the
        no-growth ratchet is green on it. Only `pairing_errors` is red.
        """
        rel = "src/services/discord/t3a4_pairing_probe.rs"
        both = (
            "shared.tmux_watchers\n"
            "    .under_identity_fence(fence)\n"
            "    .with_terminal_delivery_fence(delivery)\n"
            "    .remove_tmux_session_if_current(tmux, &cancel);\n"
        )
        unfenced = both.replace("    .with_terminal_delivery_fence(delivery)\n", "")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, rel, both)
            paired, _subcounts = ratchet.scan(root)
            self.assertEqual(paired["identity_fence_bind"], {rel: 1})
            self.assertEqual(paired["delivery_fence_bind"], {rel: 1})
            self.assertEqual(ratchet.pairing_errors(paired), [])

            write(root, rel, unfenced)
            dropped, _subcounts = ratchet.scan(root)

        self.assertEqual(dropped["identity_fence_bind"], {rel: 1})
        self.assertEqual(dropped["delivery_fence_bind"], {})
        # The removal is still counted, and nothing grew: the growth ratchet
        # pinned at the PAIRED tree sees no problem at all.
        self.assertEqual(dropped["registry_remove"], paired["registry_remove"])
        self.assertEqual(ratchet.growth_errors(dropped, paired), [])
        errors = ratchet.pairing_errors(dropped)
        self.assertEqual(len(errors), 1)
        self.assertIn("fence_pairing", errors[0])
        self.assertIn(rel, errors[0])
        self.assertIn("must carry both S4 conjuncts", errors[0])

    INFLIGHT_ROW_CLEAR_ENTRY_POINTS = {
        "clear_inflight_state_for_channel": (
            "crate::services::discord::clear_inflight_state_for_channel(&provider, channel);\n"
        ),
        "archive_inflight_state_if_matches_identity_generation": (
            "inflight::archive_inflight_state_if_matches_identity_generation(\n"
            "    &provider, channel, &identity, generation,\n"
            ");\n"
        ),
        "clear_lifecycle_inflight_state_if_matches_identity_after_death_evidence": (
            "inflight::clear_lifecycle_inflight_state_if_matches_identity_after_death_evidence(\n"
            "    &provider, channel, &identity,\n"
            ");\n"
        ),
    }

    def test_inflight_row_clear_catches_the_three_named_entry_points(self) -> None:
        """#5462 S5 r2 (E1.4): the entry points §4.5's enumeration left out.

        Each already has a production consumer, so while they were outside the
        pattern a brand-new file could call them and the ratchet stayed green —
        the opposite of the adoption contract, which is that a new file reaching
        a destruction helper is rejected as UNLISTED.
        """
        rel = "src/services/discord/t3a4_inflight_clear_probe.rs"
        for name, body in self.INFLIGHT_ROW_CLEAR_ENTRY_POINTS.items():
            with self.subTest(entry_point=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                write(root, rel, body)
                actual, _subcounts = ratchet.scan(root)
                self.assertEqual(actual["inflight_row_clear_call"], {rel: 1})
                errors = ratchet.growth_errors(actual, empty_counts())
                self.assertEqual(len(errors), 1)
                self.assertIn("inflight_row_clear_call: UNLISTED call site", errors[0])
                self.assertIn(rel, errors[0])

    def test_inflight_row_clear_excludes_the_owner_module(self) -> None:
        # The category counts CONSUMERS. Definitions and helper-to-helper
        # composition live under the owner prefix; counting them would pin the
        # implementation instead of the call sites it exists to bound.
        owner = ratchet.INFLIGHT_ROW_CLEAR_OWNER_PREFIX + "probe.rs"
        outside = "src/services/discord/t3a4_inflight_clear_probe.rs"
        body = "inflight::clear_inflight_state(&provider, channel);\n"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, owner, body)
            write(root, outside, body)
            actual, _subcounts = ratchet.scan(root)
        self.assertEqual(actual["inflight_row_clear_call"], {outside: 1})

    HOST_TERMINATE_SPELLINGS = {
        "pane_close_literal": ('send("pane.close");\n', 1),
        "server_stop_literal": ('send("server.stop");\n', 1),
        "workspace_close_literal": ('send("workspace.close");\n', 1),
        "tab_close_literal": ('send("tab.close");\n', 1),
        "group_close_literal": ('send("group.close");\n', 1),
        "worktree_group_close_literal": ('send("worktree_group.close");\n', 1),
        "workspace_raw_frame": ('let f = r#"{"method":"workspace.close"}"#;\n', 1),
        "tab_concat": ('const M: &str = concat!("tab", ".close");\n', 1),
        "group_format": ('let m = format!("{}.close", "group");\n', 1),
        "worktree_group_variant": ('#[serde(rename = "worktree_group.close")]\nWorktreeGroupClose {},\n', 2),
        "workspace_wrapper": ("fn close_workspace() {}\n", 1),
        "close_group_alias": ("use api::CloseGroup as Close;\n", 1),
        "worktree_group_acronym": ("RPCWorktreeGroupClose::new();\n", 1),
        "worktree_group_screaming": ("const CLOSE_WORKTREE_GROUP: u8 = 1;\n", 1),
        "raw_json_frame": ('let frame = r#"{"method":"server.stop"}"#;\n', 1),
        "concat_split": ('const M: &str = concat!("pane", ".close");\n', 1),
        "hex_escape": ('send("pane\\x2eclose");\n', 1),
        "line_continuation": ('send("server.\\\n    stop");\n', 1),
        "serde_variant": (
            '#[serde(rename = "pane.close")]\nPaneClose { pane_id: String },\n',
            2,
        ),
        "use_alias": ("use HerdrRequest::ServerStop as Halt;\n", 1),
        "wrapper_definition": ("fn close_pane(pane: &str) {}\n", 1),
        "screaming_constant": ("const PANE_CLOSE: u8 = 1;\n", 1),
        "prefixed_wrapper": ("fn herdr_pane_close() {}\n", 1),
        "camel_affixes": ("HerdrPaneClose::new(); ServerStopRequest {};\n", 2),
        "concat_split_inside_close": ('const M: &str = concat!("pane.cl", "ose");\n', 1),
        "concat_split_inside_stop": ('const M: &str = concat!("server.st", "op");\n', 1),
        "continuation_inside_close": ('const M: &str = "pane.cl\\\n    ose";\n', 1),
        "nested_concat": ('const M: &str = concat!(concat!("pa", "ne"), ".close");\n', 1),
        "char_unicode_in_concat": ("const M: &str = concat!('\\u{0000_70}', \"ane.close\");\n", 1),
        "literal_array": ('const METHODS: [&str; 2] = ["pane.close", "server.stop"];\n', 2),
        "literal_beside_argument": ('send("pane.close", "target");\n', 1),
        "array_concat": ('let m = ["pane", ".close"].concat();\n', 1),
        "string_plus": ('let m = String::from("server") + ".stop";\n', 1),
        "format_positional": ('let m = format!("{}.close", "pane");\n', 1),
        "stringify_tokens": ("let m = stringify!(server.stop);\n", 1),
        "unicode_escape_underscores": ('const M: &str = "\\u{0000_70}ane.close";\n', 1),
        "acronym_prefix_pane": ("use api::RPCPaneClose as Halt;\n", 1),
        "acronym_prefix_server": ("use api::HTTPServerStop as Halt;\n", 1),
        "screaming_suffix": ("const PANE_CLOSE_TIMEOUT: u8 = 1;\n", 1),
    }

    # Each body is scanned alone: one unrelated token can change what another sees.
    HOST_TERMINATE_NON_SPELLINGS = {
        "tuple_of_pieces": 'let labels = ("pane", ".close");\n',
        "call_with_pieces": 'send("pane.cl", "ose");\n',
        "pane_closed_constant": "const PANE_CLOSED: u8 = 1;\n",
        "server_stopped_constant": "const SERVER_STOPPED: u8 = 1;\n",
        "workspace_closed_constant": "const WORKSPACE_CLOSED: u8 = 1;\n",
        "worktree_group_closed": "on_worktree_group_closed();\n",
    }

    def test_host_terminate_catches_close_rpc_spellings_and_aliases(self) -> None:
        rel = "src/services/session_host/herdr/close_probe.rs"
        for name, (body, found) in self.HOST_TERMINATE_SPELLINGS.items():
            with self.subTest(spelling=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                write(root, rel, body)
                actual, _subcounts = ratchet.scan(root)
                self.assertEqual(actual["host_terminate"], {rel: found})
                errors = ratchet.owner_only_errors(actual, empty_counts())
                self.assertEqual(len(errors), 1)
                self.assertIn("close RPC spelled outside", errors[0])
                self.assertIn(rel, errors[0])

    def test_host_terminate_ignores_comments_and_unrelated_close_stop(self) -> None:
        body = (
            "// pane.close is refused here\n"
            "/// server.stop\n"
            "/* PaneClose */\n"
            "// workspace.close and TabClose\n"
            "/* group.close and WorktreeGroupClose */\n"
            'server.stop(); pane.close_all(); let s = "stop"; let c = "close";\n'
            'f("pane"); g(".close");\n'
            "on_pane_closed(); server_stopped = true;\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "src/services/probe.rs", body)
            actual, _subcounts = ratchet.scan(root)
        self.assertEqual(actual["host_terminate"], {})

    def test_host_terminate_ignores_pieces_and_completed_states_one_file_each(self) -> None:
        for name, body in self.HOST_TERMINATE_NON_SPELLINGS.items():
            with self.subTest(source=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                write(root, "src/services/probe.rs", body)
                actual, _subcounts = ratchet.scan(root)
                self.assertEqual(actual["host_terminate"], {})

    def test_host_terminate_is_owner_only_whatever_the_baseline_lists(self) -> None:
        owner = ratchet.HOST_TERMINATE_OWNER
        outside = "src/services/session_host/herdr_registry.rs"
        body = 'fn close(w: HostTerminateWarrant) { send("pane.close"); }\n'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, owner, body)
            write(root, outside, body)
            actual, _subcounts = ratchet.scan(root)
        self.assertEqual(actual["host_terminate"], {owner: 1, outside: 1})
        pinned = empty_counts()
        pinned["host_terminate"] = {owner: 1, outside: 1}
        self.assertEqual(ratchet.growth_errors(actual, pinned), [])
        errors = ratchet.owner_only_errors(actual, pinned)
        self.assertEqual(len(errors), 2)
        self.assertIn(f"outside {owner} in {outside}", errors[0])
        self.assertIn(f"baseline lists non-owner file {outside}", errors[1])

        del actual["host_terminate"][outside]
        owner_pinned = empty_counts()
        owner_pinned["host_terminate"] = {owner: 1}
        self.assertEqual(ratchet.owner_only_errors(actual, owner_pinned), [])
        self.assertEqual(ratchet.growth_errors(actual, owner_pinned), [])
        # The owner still needs a reviewed baseline diff to gain a close call.
        errors = ratchet.growth_errors(actual, empty_counts())
        self.assertEqual(len(errors), 1)
        self.assertIn(f"host_terminate: UNLISTED call site in {owner}", errors[0])

    def test_pairing_is_two_sided(self) -> None:
        actual = empty_counts()
        actual["delivery_fence_bind"] = {"src/services/discord/a.rs": 1}
        errors = ratchet.pairing_errors(actual)
        self.assertEqual(len(errors), 1)
        self.assertIn("under_identity_fence 0x", errors[0])
        actual["identity_fence_bind"] = {"src/services/discord/a.rs": 2}
        self.assertEqual(len(ratchet.pairing_errors(actual)), 1)
        actual["identity_fence_bind"]["src/services/discord/a.rs"] = 1
        self.assertEqual(ratchet.pairing_errors(actual), [])

    def test_warrant_pairing_is_two_sided_and_file_local(self) -> None:
        rel = "src/services/discord/s6a_pairing_probe.rs"
        paired_body = (
            "structural_candidate_apply(candidate);\n"
            "destructive_warrant_bind(candidate);\n"
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, rel, paired_body)
            paired, _subcounts = ratchet.scan(root)
            self.assertEqual(ratchet.pairing_errors(paired), [])

            write(root, rel, "structural_candidate_apply(candidate);\n")
            missing_warrant, _subcounts = ratchet.scan(root)
            self.assertEqual(ratchet.growth_errors(missing_warrant, paired), [])
            errors = ratchet.pairing_errors(missing_warrant)
            self.assertEqual(len(errors), 1)
            self.assertIn("warrant_pairing", errors[0])
            self.assertIn("destructive_warrant_bind 0x", errors[0])

            write(root, rel, "destructive_warrant_bind(candidate);\n")
            missing_structural, _subcounts = ratchet.scan(root)
            self.assertEqual(ratchet.growth_errors(missing_structural, paired), [])
            errors = ratchet.pairing_errors(missing_structural)
            self.assertEqual(len(errors), 1)
            self.assertIn("structural_candidate_apply 0x", errors[0])

    def test_stale_sweep_consumers_are_inside_the_warrant_pairing_gate(self) -> None:
        rel = "src/services/stale_turn_reconciler.rs"
        actual, _subcounts = scan_baseline_listed_files()
        self.assertEqual(actual["structural_candidate_apply"].get(rel), 1)
        self.assertEqual(actual["destructive_warrant_bind"].get(rel), 1)
        production = ratchet.RUST_LEXER._production_text(ROOT / rel)
        dropped = production.replace(
            "                destructive_warrant_bind(\n",
            "                unpaired_warrant(\n",
            1,
        )
        self.assertEqual(
            len(ratchet.STRUCTURAL_CANDIDATE_PATTERN.findall(dropped)),
            1,
        )
        self.assertEqual(
            len(ratchet.DESTRUCTIVE_WARRANT_PATTERN.findall(dropped)),
            0,
        )
        mutated = empty_counts()
        mutated["structural_candidate_apply"] = {rel: 1}
        errors = ratchet.pairing_errors(mutated)
        self.assertEqual(len(errors), 1)
        self.assertIn("warrant_pairing", errors[0])
        self.assertIn(rel, errors[0])

    def test_existing_file_growth_is_red_but_deletion_is_allowed(self) -> None:
        baseline = empty_counts()
        baseline["tmux_kill"] = {"src/a.rs": 2, "src/deleted.rs": 3}
        actual = empty_counts()
        actual["tmux_kill"] = {"src/a.rs": 3}
        errors = ratchet.growth_errors(actual, baseline)
        self.assertEqual(len(errors), 1)
        self.assertIn("GROWTH in src/a.rs", errors[0])
        actual["tmux_kill"]["src/a.rs"] = 1
        self.assertEqual(ratchet.growth_errors(actual, baseline), [])

    def test_comments_strings_and_multiline_spacing_are_normalized(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(
                root,
                "src/services/discord/probe.rs",
                """
// cancel.store(true, Ordering::Release);
const S: &str = "kill_pid_tree(1)";
watcher_cancel
    .store(
        true,
        Ordering::Release,
    );
""",
            )
            actual, _subcounts = ratchet.scan(root)
            self.assertEqual(actual["watcher_cancel"], {"src/services/discord/probe.rs": 1})
            self.assertEqual(actual["process_kill"], {})

    def test_fs_unlinks_count_production_spellings_and_exclude_test_only_sites(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(
                root,
                "src/services/probe.rs",
                """
std::fs::remove_file(path);
fs::remove_dir(path);
fs::remove_dir_all(path);
fs::remove_file::<&Path>(path);
// std::fs::remove_file(comment_only);
const EXAMPLE: &str = "fs::remove_file(string_only)";
#[cfg(test)]
fn test_only_cleanup() { std::fs::remove_file(test_path); }
#[cfg(test)]
fn test_only_turbofish() { std::fs::remove_file::<&Path>(test_path); }
""",
            )
            write(root, "src/services/probe_tests.rs", "std::fs::remove_file(test_path);\n")
            actual, _subcounts = ratchet.scan(root)
        self.assertEqual(actual["fs_unlink"], {"src/services/probe.rs": 4})

    def test_fs_unlink_turbofish_mutation_fails_the_ratchet_cli(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "src/services/probe.rs", "std::fs::remove_file::<&Path>(path);\n")
            baseline = {
                "schema_version": 1,
                "measured_at_sha": "a" * 40,
                "categories": {category: {"files": {}} for category in ratchet.CATEGORIES},
            }
            write(root, ratchet.BASELINE_PATH.as_posix(), json.dumps(baseline))
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                result = ratchet.main(["--check"], repo_root=root)
        self.assertEqual(result, 1)
        self.assertIn("fs_unlink: UNLISTED call site", stderr.getvalue())

    def test_whole_test_fixture_source_is_read_once_per_scan(self) -> None:
        rel = "src/services/session_host/herdr/close_probe_tests.rs"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, rel, 'fn close() { send("pane.close"); }\n')
            fixture = (root / rel).resolve()
            original = Path.read_text
            reads: list[Path] = []

            def counting_read_text(path: Path, *args, **kwargs) -> str:
                if path.resolve() == fixture:
                    reads.append(path)
                return original(path, *args, **kwargs)

            with mock.patch.object(Path, "read_text", counting_read_text):
                actual, _subcounts = ratchet.scan(root)
        self.assertEqual(actual["host_terminate"], {rel: 1})
        self.assertEqual(len(reads), 1)

    def test_cfg_test_is_included_for_map_wide_categories_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(
                root,
                "src/services/discord/probe.rs",
                """
#[cfg(test)]
fn probe() {
    crate::services::platform::tmux::kill_session("x", "y");
    cancel.store(true, Ordering::Release);
    kill_pid_tree(1);
    shared.tmux_watchers.remove(&channel);
    shared.tmux_watchers.under_identity_fence(fence).with_terminal_delivery_fence(d);
}
""",
            )
            actual, _subcounts = ratchet.scan(root)
            self.assertEqual(sum(actual["tmux_kill"].values()), 1)
            self.assertEqual(sum(actual["watcher_cancel"].values()), 1)
            self.assertEqual(actual["process_kill"], {})
            self.assertEqual(actual["registry_remove"], {})
            self.assertEqual(actual["identity_fence_bind"], {})
            self.assertEqual(actual["delivery_fence_bind"], {})
            self.assertEqual(actual["structural_candidate_apply"], {})
            self.assertEqual(actual["destructive_warrant_bind"], {})

    def test_baseline_round_trip_preserves_per_file_counts_and_warning(self) -> None:
        counts = empty_counts()
        counts["registry_remove"] = {"src/services/discord/a.rs": 1}
        subcounts = {
            "direct_channel_remove": 1,
            "remove_if_current": 0,
            "cancel_and_remove_if_current": 0,
            "remove_locked_helper": 0,
        }
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "baseline.json"
            ratchet.write_baseline(path, counts, subcounts, "a" * 40)
            loaded, payload = ratchet.load_baseline(path)
        self.assertEqual(loaded, counts)
        self.assertEqual(payload["measured_at_sha"], "a" * 40)
        self.assertEqual(payload["comment"], ratchet.WARNING)

    def test_repin_preserves_registry_context_without_changing_counts(self) -> None:
        expected = (
            "Measured production external removals are 1/3/0/2 (total 6). "
            "#7651 removed the direct remove_locked call in health/recovery/watchdog_pass.rs "
            "and cancel_and_remove_channel_if_current in health/relay_auto_heal.rs. "
            "The design measured 10/2/3/2 including a test-only removal in turn_finalizer/watcher_backstop.rs. "
            "Channel remove_locked counts as direct removal. remove_tmux_session_locked is a separate helper."
        )
        for values in ((10, 2, 3, 2), (1, 0, 0, 0)):
            with self.subTest(subcounts=values), tempfile.TemporaryDirectory() as tmp:
                counts = empty_counts()
                counts["registry_remove"] = {"src/services/discord/a.rs": sum(values)}
                subcounts = dict(zip(ratchet.REGISTRY_PATTERNS, values))
                path = Path(tmp) / "baseline.json"
                ratchet.write_baseline(path, counts, subcounts, "a" * 40)
                loaded, payload = ratchet.load_baseline(path)
                self.assertEqual(loaded, counts)
                self.assertEqual(payload["categories"]["registry_remove"].get("comment"), expected)

    def _write_baseline_cli(self, root: Path, sha: str) -> str:
        git = mock.Mock(stdout=sha + "\n")
        with mock.patch.object(ratchet.subprocess, "run", return_value=git):
            output = io.StringIO()
            with redirect_stdout(output):
                self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)
        return output.getvalue()

    def test_write_baseline_unchanged_snapshot_preserves_measurement_and_bytes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "src/services/discord/probe.rs", "shared.tmux_watchers.remove(&channel);\n")
            self._write_baseline_cli(root, "a" * 40)
            path = root / ratchet.BASELINE_PATH
            before = path.read_bytes()
            output = self._write_baseline_cli(root, "b" * 40)
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(ratchet.load_baseline(path)[1]["measured_at_sha"], "a" * 40)
            self.assertIn("at " + "a" * 40 + ":", output)

    def test_write_baseline_changed_context_repins_without_changing_counts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "src/services/discord/probe.rs", "shared.tmux_watchers.remove(&channel);\n")
            self._write_baseline_cli(root, "a" * 40)
            path = root / ratchet.BASELINE_PATH
            before, payload = ratchet.load_baseline(path)
            payload["categories"]["registry_remove"]["comment"] = "Outdated context."
            path.write_text(json.dumps(payload), encoding="utf-8")
            self._write_baseline_cli(root, "b" * 40)
            after, payload = ratchet.load_baseline(path)
            self.assertEqual(after, before)
            self.assertEqual(payload["measured_at_sha"], "b" * 40)
            comment = payload["categories"]["registry_remove"].get("comment")
            self.assertIsInstance(comment, str)
            self.assertNotEqual(comment, "Outdated context.")

    def test_write_baseline_changed_counts_repins_only_the_observed_change(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rel = "src/services/discord/probe.rs"
            write(root, rel, "shared.tmux_watchers.remove(&channel);\n")
            self._write_baseline_cli(root, "a" * 40)
            path = root / ratchet.BASELINE_PATH
            before, _ = ratchet.load_baseline(path)
            write(root, rel, "shared.tmux_watchers.remove(&channel);\ncancel.store(true, Ordering::Release);\n")
            self._write_baseline_cli(root, "b" * 40)
            after, payload = ratchet.load_baseline(path)
            self.assertEqual(payload["measured_at_sha"], "b" * 40)
            self.assertEqual(after["watcher_cancel"], {rel: 1})
            self.assertEqual(after["registry_remove"], {rel: 1})
            self.assertEqual(
                {category: counts for category, counts in after.items() if category != "watcher_cancel"},
                {category: counts for category, counts in before.items() if category != "watcher_cancel"},
            )

    def test_baseline_requires_full_lowercase_hex_sha(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "baseline.json"
            payload = copy.deepcopy(json.loads((ROOT / ratchet.BASELINE_PATH).read_text()))
            for invalid in ("", "a" * 39, "a" * 41, "g" * 40, "A" * 40, "a" * 40 + "\n", None, 123):
                with self.subTest(sha=invalid):
                    payload["measured_at_sha"] = invalid
                    path.write_text(json.dumps(payload), encoding="utf-8")
                    with self.assertRaisesRegex(ratchet.RatchetError, "measured_at_sha"):
                        ratchet.load_baseline(path)
            del payload["measured_at_sha"]
            path.write_text(json.dumps(payload), encoding="utf-8")
            with self.assertRaisesRegex(ratchet.RatchetError, "measured_at_sha"):
                ratchet.load_baseline(path)
            payload["measured_at_sha"] = "0123456789abcdef" * 2 + "01234567"
            path.write_text(json.dumps(payload), encoding="utf-8")
            self.assertEqual(ratchet.load_baseline(path)[1]["measured_at_sha"], payload["measured_at_sha"])


    KICKOFF = "src/services/discord/queue_dispatch/kickoff.rs"
    DISCORD_OPS_BODY = """
fn drain(http: &Http, channel: ChannelId, card: MessageId) {
    channel.delete_message(http, card);
    delete_channel_message(http, channel, card);
    delete_rollback_channel_message(http, channel, card);
    channel.edit_message(http, card, edit);
    edit_channel_message(http, channel, card, "x");
    edit_outbound_message(http, shared, channel, card, "x");
    edit_outbound_message_classified(http, shared, channel, card, "x");
    // delete_message(http, card) in prose
    let label = "edit_message(";
    channel.delete_messages(http, ids);
}
#[cfg(test)]
mod tests {
    fn probe() { delete_channel_message(http, channel, card); edit_message(http, card); }
}
"""

    def test_discord_message_ops_count_production_spellings_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, self.KICKOFF, self.DISCORD_OPS_BODY)
            write(root, "src/services/discord/kickoff_tests.rs", self.DISCORD_OPS_BODY)
            write(root, "src/server/routes/probe.rs", "channel.delete_message(http, id);\n")
            actual, _subcounts = ratchet.scan(root)
        self.assertEqual(
            actual["discord_message_delete"],
            {self.KICKOFF: 3, "src/server/routes/probe.rs": 1},
        )
        self.assertEqual(actual["discord_message_edit"], {self.KICKOFF: 4})

    def test_raw_discord_delete_added_to_a_listed_file_fails_the_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, self.KICKOFF, "fn drain() { gate(card); }\n")
            write(root, ratchet.CONTROLLER_PATH, "")
            write_committed_cleanup_callers(root)
            self._write_baseline_cli(root, "a" * 40)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(ratchet.main(["--check"], repo_root=root), 0)
            write(
                root,
                self.KICKOFF,
                "fn drain() { gate(card); delete_channel_message(http, channel, card); }\n",
            )
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                result = ratchet.main(["--check"], repo_root=root)
        self.assertEqual(result, 1)
        self.assertIn(
            f"discord_message_delete: UNLISTED call site in {self.KICKOFF} (1x)",
            stderr.getvalue(),
        )

    def test_controller_detach_by_message_fails_whatever_the_baseline(self) -> None:
        controller = ratchet.CONTROLLER_PATH
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(
                root,
                controller,
                "pub fn detach_by_message(&self) {}\n// .detach_by_message( is gated\n",
            )
            write_committed_cleanup_callers(root)
            self._write_baseline_cli(root, "a" * 40)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(ratchet.main(["--check"], repo_root=root), 0)
            write(root, controller, "fn teardown(c: &C) { c.detach_by_message(channel, card); }\n")
            self._write_baseline_cli(root, "b" * 40)
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                result = ratchet.main(["--check"], repo_root=root)
        self.assertEqual(result, 1)
        self.assertIn(f"{controller} calls .detach_by_message( 1x", stderr.getvalue())


    def test_missing_controller_file_fails_the_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "src/services/discord/placeholder_controller/mod.rs", "c.detach_by_message(a, b);\n")
            self._write_baseline_cli(root, "a" * 40)
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                result = ratchet.main(["--check"], repo_root=root)
        self.assertEqual(result, 1)
        self.assertIn(f"{ratchet.CONTROLLER_PATH} is missing", stderr.getvalue())


class ManagedTmuxKillTests(unittest.TestCase):
    CATEGORY = "managed_tmux_kill_outside_adapter"
    CALL = 'tmux::kill_session("probe", "fixture");\n'

    def test_both_paths_and_all_kill_wrappers_are_counted(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rel = "src/services/probe.rs"
            body = "\n".join(
                f'{prefix}kill_session{suffix}("probe", "fixture");'
                for prefix in ("tmux::", "crate::services::platform::tmux::")
                for suffix in ("", "_output", "_output_timeout", "_checked")
            )
            body += '\ntmux :: kill_session ("probe", "fixture");\n'
            body += '// tmux::kill_session("comment", "fixture");\n'
            body += 'let label = "tmux::kill_session(";\n'
            body += 'TmuxHost.kill("probe", "fixture");\n'
            write(root, rel, body)
            actual, subcounts = ratchet.scan(root)
        self.assertEqual(actual[self.CATEGORY], {rel: 9})
        self.assertEqual(len(ratchet.managed_tmux_kill_errors(actual)), 1)

    def test_tests_and_only_the_adapter_paths_are_excluded(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel in (
                "src/services/session_host/tmux_host.rs",
                "src/services/platform/tmux.rs",
                "src/services/platform/tmux/cleanup.rs",
                "src/services/probe_tests.rs",
                "src/services/discord/session_relay_sink/fixtures/o_writer.rs",
            ):
                write(root, rel, self.CALL)
            write(root, "src/services/probe.rs", "#[cfg(test)]\nmod tests {\n" + self.CALL + "}\n")
            write(root, "src/services/another.rs", "#[cfg(test)]\nfn test_only() {\n" + self.CALL + "}\n")
            lookalike = "src/services/platform/tmux_extra.rs"
            write(root, lookalike, self.CALL)
            actual, subcounts = ratchet.scan(root)
        self.assertEqual(actual[self.CATEGORY], {lookalike: 1})

    def test_fixed_non_managed_limits_allow_decreases_and_refuse_growth(self) -> None:
        allowed = {
            "src/cli/dcserver.rs": 1,
            "src/server/routes/provider_auth_profiles.rs": 2,
        }
        self.assertEqual(ratchet.MANAGED_TMUX_KILL_ALLOWED, allowed)
        for rel, maximum in allowed.items():
            for found in range(maximum + 2):
                with self.subTest(path=rel, count=found):
                    errors = ratchet.managed_tmux_kill_errors({self.CATEGORY: {rel: found}})
                    self.assertEqual(bool(errors), found > maximum)

    def test_new_managed_call_fails_even_after_baseline_repin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rel = "src/services/probe.rs"
            write(root, ratchet.CONTROLLER_PATH, "")
            write_committed_cleanup_callers(root)
            write(root, rel, "fn clean() {}\n")
            git = mock.Mock(stdout="a" * 40 + "\n")
            with mock.patch.object(ratchet.subprocess, "run", return_value=git):
                with redirect_stdout(io.StringIO()):
                    self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(ratchet.main(["--check"], repo_root=root), 0)
            write(root, rel, self.CALL)
            for repin in (False, True):
                if repin:
                    with mock.patch.object(ratchet.subprocess, "run", return_value=git):
                        with redirect_stdout(io.StringIO()):
                            self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)
                stderr = io.StringIO()
                with redirect_stderr(stderr):
                    self.assertEqual(ratchet.main(["--check"], repo_root=root), 1)
                self.assertIn(f"{self.CATEGORY}: {rel} has 1x", stderr.getvalue())

    def test_current_tree_contains_only_the_three_non_managed_calls(self) -> None:
        actual, _subcounts = scan_baseline_listed_files()
        self.assertEqual(actual[self.CATEGORY], {
            "src/cli/dcserver.rs": 1,
            "src/server/routes/provider_auth_profiles.rs": 2,
        })
        self.assertEqual(ratchet.managed_tmux_kill_errors(actual), [])


class TmuxBoundaryTests(unittest.TestCase):
    CASES = {
        "tmux_bounded_runner_outside_adapter": 'run_with_budget(&mut command, budget);',
        "tmux_create_outside_adapter": 'tmux::create_session("probe", None, "cat");',
        "tmux_input_outside_adapter": 'tmux::send_literal("probe", "payload");',
        "tmux_observe_outside_adapter": 'platform::tmux::has_session("probe");',
        "tmux_command_args_outside_adapter": 'command.args(["send-keys", "-t", name]);',
    }

    def check(self, root: Path) -> tuple[int, str]:
        stderr = io.StringIO()
        with redirect_stderr(stderr), redirect_stdout(io.StringIO()):
            rc = ratchet.main(["--check"], repo_root=root)
        return rc, stderr.getvalue()

    def repin(self, root: Path) -> None:
        with mock.patch.object(ratchet.subprocess, "run", return_value=mock.Mock(stdout="a" * 40)):
            with redirect_stdout(io.StringIO()):
                self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)

    def tree(self, root: Path) -> None:
        write(root, ratchet.CONTROLLER_PATH, "")
        write_committed_cleanup_callers(root)

    def test_tmux_census_reports_production_observations_at_source_coordinates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rel = "src/services/probe.rs"
            body = (
                '#[cfg(test)]\nfn omitted() { tmux::capture_pane("test"); }\n'
                'fn first() {\n  platform::tmux::capture_pane("a");\n}\n'
                'fn second() {\n  tmux::\n    capture_pane("b");\n}\n'
                'fn commands() { let sample = r#"예시\ntmux capture-pane; tmux list-panes"#; }\n'
            )
            write(root, rel, body)
            write(root, "src/services/session_host/tmux_host/probe.rs", body)
            write(root, "src/services/probe_tests.rs", body)
            output = io.StringIO()
            with redirect_stdout(output):
                self.assertEqual(ratchet.main(["--tmux-census"], repo_root=root), 0)
            sites = json.loads(output.getvalue())
            observe = "tmux_observe_outside_adapter"
            command = "tmux_command_args_outside_adapter"
            expected = [
                (rel, 4, 19, observe, "capture_pane"), (rel, 8, 5, observe, "capture_pane"),
                (rel, 11, 6, command, "capture-pane"), (rel, 11, 25, command, "list-panes"),
            ]
            self.assertEqual(
                [(s["path"], s["line"], s["column"], s["category"], s["target"]) for s in sites],
                expected,
            )
            counts, _ = ratchet.scan(root)
            self.assertEqual((counts[observe], counts[command]), ({rel: 2}, {rel: 2}))
            self.assertFalse((root / ratchet.BASELINE_PATH).exists())

    def test_each_boundary_rejects_new_files_and_growth_but_allows_decreases(self) -> None:
        for category, body in self.CASES.items():
            with self.subTest(category=category), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.tree(root)
                rel = "src/services/probe.rs"
                write(root, rel, body)
                self.repin(root)
                self.assertEqual(self.check(root), (0, ""))
                write(root, "src/services/another.rs", body)
                rc, stderr = self.check(root)
                self.assertEqual(rc, 1)
                self.assertIn(f"{category}: UNLISTED", stderr)
                (root / "src/services/another.rs").unlink()
                write(root, rel, body + "\n" + body)
                rc, stderr = self.check(root)
                self.assertEqual(rc, 1)
                self.assertIn(f"{category}: GROWTH", stderr)
                write(root, rel, "")
                self.assertEqual(self.check(root), (0, ""))

    def test_review_has_session_fixture_fails_the_actual_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.tree(root)
            self.repin(root)
            write(root, "src/new_probe.rs", 'fn inspect() { crate::services::platform::tmux::has_session("AgentDesk-probe"); }')
            rc, stderr = self.check(root)
        self.assertEqual(rc, 1)
        self.assertIn("tmux_observe_outside_adapter: UNLISTED call site in src/new_probe.rs", stderr)

    def test_interrupt_calls_cannot_reappear_outside_adapter(self) -> None:
        bodies = [
            'tmux::send_keys("probe", &["Escape"]);',
            'crate::services::platform::tmux::send_keys("probe", &["C-c"]);',
            'macro_rules! stop { () => { tmux::send_keys("probe", &["Escape"]); } }',
        ]
        for body in bodies:
            with self.subTest(body=body), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.tree(root)
                self.repin(root)
                self.assertEqual(self.check(root), (0, ""))
                write(root, "src/reintroduced_stop.rs", body)
                rc, stderr = self.check(root)
                self.assertEqual(rc, 1)
                self.assertIn("tmux_input_outside_adapter: UNLISTED", stderr)
                write(root, "src/reintroduced_stop.rs", "")
                self.assertEqual(self.check(root), (0, ""))

    def test_both_paths_and_argument_forms_exclude_tests_and_adapters(self) -> None:
        body = "\n".join(self.CASES.values())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel in ("src/probe_tests.rs", "src/services/session_host/tmux_host.rs", "src/services/session_host/tmux_host/input.rs", "src/services/platform/tmux.rs", "src/services/platform/tmux/helper.rs"):
                write(root, rel, body)
            write(root, "src/test_only.rs", "#[cfg(test)]\nmod tests {\n" + body + "\n}\n")
            rel = "src/production.rs"
            write(root, rel, "\n".join([
                'tmux::create_session("x", None, "cat");',
                'crate::services::platform::tmux::respawn_dead_pane("x", None, "cat");',
                'tmux::send_keys("x", &keys);',
                'platform::tmux::paste_buffer("x", "buffer", true);',
                'tmux::pane_liveness("x");',
                'platform::tmux::has_session("x");',
                'command.args(["send-keys", "-t", name]);',
                'let args = vec![r#"new-session"#];',
                'let shell = "tmux -u capture-pane -p";',
                'run_with_budget(&mut command, budget);',
                'bounded_tmux::run_bounded_tmux(&mut command);',
                '// command.arg("send-keys");',
            ]))
            actual, subcounts = ratchet.scan(root)
        for category in self.CASES:
            self.assertEqual(actual[category], {rel: 3 if category == "tmux_command_args_outside_adapter" else 2})

    def test_scoped_refresh_preserves_every_other_baseline_category(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.tree(root)
            write(root, "src/services/probe.rs", "cancel.store(true, Ordering::Release);")
            self.repin(root)
            path = root / ratchet.BASELINE_PATH
            before = json.loads(path.read_text())
            write(root, "src/services/probe.rs", self.CASES["tmux_observe_outside_adapter"])
            with mock.patch.object(ratchet.subprocess, "run", return_value=mock.Mock(stdout="b" * 40)):
                with redirect_stdout(io.StringIO()):
                    self.assertEqual(ratchet.main(["--write-tmux-boundary-baseline"], repo_root=root), 0)
            after = json.loads(path.read_text())
        for category in ratchet.CATEGORIES:
            if category not in ratchet.TMUX_BOUNDARY_CATEGORIES:
                self.assertEqual(before["categories"][category], after["categories"][category])
        self.assertEqual(after["categories"]["tmux_observe_outside_adapter"]["files"], {"src/services/probe.rs": 1})


class CommittedCleanupParityTests(unittest.TestCase):
    """Both terminal paths keep calling the shared committed-placeholder helper."""

    # A comment and a cfg(test) call keep the spelling but no longer settle the placeholder.
    UNCALLED = (
        "// reconcile_already_committed_after_edit_failure( used to run here\n"
        "pub(crate) async fn reconcile_already_committed_after_edit_failure(ctx: Ctx) {}\n"
        "#[cfg(test)]\nmod tests {\n    fn t() { reconcile_already_committed_after_edit_failure(ctx); }\n}\n"
    )

    def _tree(self, root: Path) -> None:
        write(root, ratchet.CONTROLLER_PATH, "")
        write_committed_cleanup_callers(root)
        git = mock.Mock(stdout="a" * 40 + "\n")
        with mock.patch.object(ratchet.subprocess, "run", return_value=git):
            with redirect_stdout(io.StringIO()):
                self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)

    def _check(self, root: Path) -> tuple[int, str]:
        stderr = io.StringIO()
        with redirect_stderr(stderr), redirect_stdout(io.StringIO()):
            result = ratchet.main(["--check"], repo_root=root)
        return result, stderr.getvalue()

    def test_both_terminal_paths_calling_the_helper_pass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._tree(root)
            self.assertEqual(self._check(root), (0, ""))

    def test_either_terminal_path_dropping_the_call_fails_alone(self) -> None:
        for dropped in ratchet.COMMITTED_CLEANUP_CALLERS:
            with self.subTest(dropped=dropped), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self._tree(root)
                write(root, dropped, self.UNCALLED)
                result, stderr = self._check(root)
                self.assertEqual(result, 1)
                self.assertIn(f"{dropped} no longer calls", stderr)
                (kept,) = set(ratchet.COMMITTED_CLEANUP_CALLERS) - {dropped}
                self.assertNotIn(kept, stderr)

    def test_a_missing_terminal_path_fails_the_check(self) -> None:
        for missing in ratchet.COMMITTED_CLEANUP_CALLERS:
            with self.subTest(missing=missing), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self._tree(root)
                (root / missing).unlink()
                result, stderr = self._check(root)
                self.assertEqual(result, 1)
                self.assertIn(f"{missing} is missing", stderr)

    def test_a_rewritten_baseline_does_not_relax_a_dropped_call(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._tree(root)
            for rel in ratchet.COMMITTED_CLEANUP_CALLERS:
                write(root, rel, self.UNCALLED)
            git = mock.Mock(stdout="b" * 40 + "\n")
            with mock.patch.object(ratchet.subprocess, "run", return_value=git):
                with redirect_stdout(io.StringIO()):
                    self.assertEqual(ratchet.main(["--write-baseline"], repo_root=root), 0)
            result, stderr = self._check(root)
        self.assertEqual(result, 1)
        for rel in ratchet.COMMITTED_CLEANUP_CALLERS:
            self.assertIn(f"{rel} no longer calls", stderr)


if __name__ == "__main__":
    unittest.main()
