"""Unit tests for scripts/check_api_docs_coverage.py."""

from __future__ import annotations

import importlib.util
import io
import json
import sys
import textwrap
import unittest
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from datetime import date
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check_api_docs_coverage.py"

_SPEC = importlib.util.spec_from_file_location("check_api_docs_coverage", SCRIPT_PATH)
CHECKER = importlib.util.module_from_spec(_SPEC)
assert _SPEC.loader is not None
sys.modules[_SPEC.name] = CHECKER
_SPEC.loader.exec_module(CHECKER)


def pair(method: str, path: str) -> CHECKER.EndpointPair:
    return CHECKER.EndpointPair(method, path)


class ApiDocsCoverageTest(unittest.TestCase):
    @contextmanager
    def root_surface_fixture(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src" / "server").mkdir(parents=True)
            (root / "src" / "services" / "claude_tui").mkdir(parents=True)
            web_surface_path = root / "src" / "server" / "web_surface.rs"
            web_surface = textwrap.dedent(
                """
                fn ws_handler() {}
                fn router() {
                    Router::new()
                        .route("/ws", get(ws_handler))
                        .merge(crate::services::claude_tui::tui_relay::router());
                    // hook_receiver_router() is mentioned here only as history.
                    let note = "hook_receiver_router()";
                }
                """
            )
            web_surface_path.write_text(web_surface, encoding="utf-8")

            def mount_hook() -> None:
                mounted = web_surface.replace(
                    ".merge(crate::services::claude_tui::tui_relay::router());",
                    ".merge(crate::services::claude_tui::tui_relay::router())\n"
                    ".merge(crate::services::claude_tui::hook_server::hook_receiver_router());",
                )
                web_surface_path.write_text(mounted, encoding="utf-8")

            (root / "src" / "services" / "claude_tui" / "tui_relay.rs").write_text(
                textwrap.dedent(
                    """
                    fn handle_send() {}
                    fn handle_wait() {}
                    fn router() {
                        Router::new()
                            .route("/tui/send", post(handle_send))
                            .route("/tui/wait", post(handle_wait));
                    }
                    """
                ),
                encoding="utf-8",
            )
            (root / "src" / "services" / "claude_tui" / "hook_server.rs").write_text(
                textwrap.dedent(
                    """
                    fn receive_hook() {}
                    fn hook_receiver_router() {
                        Router::new().route("/hooks/{provider}/{event}", post(receive_hook));
                    }
                    """
                ),
                encoding="utf-8",
            )

            docs = [
                pair("GET", "/ws"),
                pair("POST", "/tui/send"),
                pair("POST", "/tui/wait"),
                pair("POST", "/hooks/{provider}/{event}"),
            ]
            with patch.object(CHECKER.inventory, "REPO_ROOT", root):
                yield root, docs, mount_hook

    def test_mounted_root_surfaces_pass_and_unmounted_docs_are_stale(self) -> None:
        with self.root_surface_fixture() as (_, docs, mount_hook):
            mounted_without_hook = CHECKER.collect_mounted_root_surface_endpoints()

            report_without_hook = CHECKER.build_coverage_report(
                mounted=mounted_without_hook,
                docs=[entry for entry in docs if entry.path != "/tui/wait"],
                allowlist={},
            )
            self.assertEqual(
                report_without_hook.missing,
                (pair("POST", "/tui/wait"),),
            )
            self.assertEqual(
                report_without_hook.stale,
                (pair("POST", "/hooks/{provider}/{event}"),),
            )

            mount_hook()
            mounted_with_hook = CHECKER.collect_mounted_root_surface_endpoints()

        report_with_hook = CHECKER.build_coverage_report(
            mounted=mounted_with_hook, docs=docs, allowlist={}
        )
        self.assertTrue(report_with_hook.is_clean(), CHECKER.format_report(report_with_hook))

    def test_mounted_api_and_root_routes_index_server_sources_once(self) -> None:
        inventory = CHECKER.inventory
        with self.root_surface_fixture() as (root, docs, mount_hook):
            mount_hook()
            server = root / "src" / "server"
            routes = server / "routes"
            routes.mkdir()
            (routes / "mod.rs").write_text(
                "fn compose_api_router(state: AppState) -> ApiRouter {\n"
                "    Router::new().merge(items::router(state))\n"
                "}\n",
                encoding="utf-8",
            )
            (routes / "items.rs").write_text(
                "fn router(state: AppState) -> ApiRouter {\n"
                '    Router::new().route("/items", get(list_items))\n'
                "}\n",
                encoding="utf-8",
            )
            (server / "handlers.rs").write_text("fn list_items() {}\n", encoding="utf-8")
            (root / "src" / "services" / "items.rs").write_text(
                "fn list_items() {}\n", encoding="utf-8"
            )

            with patch.object(
                inventory, "build_function_index", wraps=inventory.build_function_index
            ) as build_index:
                mounted = CHECKER.collect_mounted_api_endpoints()

            self.assertCountEqual(mounted, [pair("GET", "/api/items"), *docs])
            indexed = [
                path
                for call in build_index.call_args_list
                for path in call.args[0]
                if path.is_relative_to(server)
            ]
            self.assertCountEqual(indexed, server.rglob("*.rs"))

    def test_reports_missing_and_stale_pairs(self) -> None:
        report = CHECKER.build_coverage_report(
            mounted=[pair("GET", "/api/mounted")],
            docs=[pair("POST", "/api/stale")],
            allowlist={},
        )

        self.assertEqual(report.missing, (pair("GET", "/api/mounted"),))
        self.assertEqual(report.stale, (pair("POST", "/api/stale"),))

    def test_path_parameter_names_compare_by_shape(self) -> None:
        mounted = pair("GET", "/api/items/{id}")
        documented = pair("GET", "/api/items/{segment}")
        for _ in range(2):
            with patch.object(CHECKER, "normalize_path", wraps=CHECKER.normalize_path) as normalize:
                report = CHECKER.build_coverage_report(
                    mounted=[mounted], docs=[documented], allowlist={}
                )

            self.assertTrue(report.is_clean(), CHECKER.format_report(report))
            self.assertEqual(normalize.call_count, 2)
            self.assertCountEqual(
                [call.args[0] for call in normalize.call_args_list],
                [mounted.path, documented.path],
            )

    def test_allowlist_requires_non_empty_reason(self) -> None:
        report = CHECKER.build_coverage_report(
            mounted=[pair("GET", "/api/internal")],
            docs=[],
            allowlist={("GET", "/api/internal"): "   "},
        )

        self.assertIn(
            "GET /api/internal: allowlist reason must be non-empty",
            report.allowlist_errors,
        )

    def test_allowlist_is_exact_and_rejects_globs(self) -> None:
        report = CHECKER.build_coverage_report(
            mounted=[pair("GET", "/api/items/{id}")],
            docs=[],
            allowlist={
                ("GET", "/api/items/{segment}"): "wrong parameter name",
                ("GET", "/api/admin/*"): "too broad",
            },
        )

        self.assertEqual(report.missing, (pair("GET", "/api/items/{id}"),))
        self.assertIn(pair("GET", "/api/items/{segment}"), report.unused_allowlist)
        self.assertIn(pair("GET", "/api/admin/*"), report.unused_allowlist)
        self.assertIn(
            "GET /api/admin/*: allowlist entries must be exact, not globs",
            report.allowlist_errors,
        )

    def test_allowlist_entry_becomes_unused_when_docs_cover_route(self) -> None:
        report = CHECKER.build_coverage_report(
            mounted=[pair("GET", "/api/internal")],
            docs=[pair("GET", "/api/internal")],
            allowlist={("GET", "/api/internal"): "internal-only"},
        )

        self.assertEqual(report.unused_allowlist, (pair("GET", "/api/internal"),))

    def test_loads_endpoint_pairs_from_json_in_order(self) -> None:
        with TemporaryDirectory() as tmp:
            catalog = Path(tmp) / "api-endpoints.json"
            catalog.write_text(
                json.dumps([
                    {"method": "GET", "path": "/api/items/{id}"},
                    {"method": "POST", "path": "/api/other", "description": "/api/example-only"},
                ]),
                encoding="utf-8",
            )
            self.assertEqual(
                CHECKER.load_docs_endpoints(catalog),
                [pair("GET", "/api/items/{id}"), pair("POST", "/api/other")],
            )

    def test_generated_route_inventory_includes_browser_entry_routes(self) -> None:
        route_inventory = CHECKER.inventory.generated_route_inventory()
        for path in ("/", "/settings", "/ws"):
            self.assertIn(f"| `GET` | `{path}` |", route_inventory)

    def test_route_inventory_is_isolated_idempotent_and_renders_collector_output(self) -> None:
        inventory = CHECKER.inventory
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            routes_root = root / "src" / "server" / "routes"
            domains_root = routes_root / "domains"
            domains_root.mkdir(parents=True)
            (routes_root / "mod.rs").write_text(
                "fn compose_api_router(state: AppState) -> ApiRouter {\n"
                "    Router::new().merge(domains::synthetic::router(state))\n"
                "}\n",
                encoding="utf-8",
            )
            (domains_root / "synthetic.rs").write_text(
                "async fn route_fixture_r6_unique_handler() {}\n"
                "fn router(state: AppState) -> ApiRouter {\n"
                "    Router::new().route(\n"
                '        "/route-fixture-r6-unique",\n'
                "        get(route_fixture_r6_unique_handler),\n"
                "    )\n"
                "}\n",
                encoding="utf-8",
            )
            (root / "src" / "server" / "web_surface.rs").write_text(
                "fn server_fixture_marker() {}\n", encoding="utf-8"
            )

            def forbidden_giant_path(*_args: object, **_kwargs: object) -> None:
                raise AssertionError("route-only generation entered giant-file validation")

            with patch.object(inventory, "REPO_ROOT", root), patch.object(
                inventory, "collect_modules", forbidden_giant_path
            ), patch.object(
                inventory, "build_giant_registrations", forbidden_giant_path
            ):
                first = inventory.generated_route_inventory()
                second = inventory.generated_route_inventory()

        self.assertEqual(first, second)
        self.assertIn("| `GET` | `/api/route-fixture-r6-unique` |", first)
        self.assertIn("`route_fixture_r6_unique_handler`", first)

    def test_full_generation_delegates_route_inventory_after_valid_giant_check(self) -> None:
        inventory = CHECKER.inventory
        calls: list[str] = []

        def valid_giant_check(
            _modules: list[object], *, allow_overdue: bool = False
        ) -> list[object]:
            self.assertFalse(allow_overdue)
            calls.append("giant")
            return []

        def route_inventory_spy() -> str:
            calls.append("route")
            return "route-delegation-sentinel\n"

        with patch.object(
            inventory, "build_giant_registrations", valid_giant_check
        ), patch.object(inventory, "generated_route_inventory", route_inventory_spy):
            documents = inventory.generated_documents()

        self.assertEqual(calls, ["giant", "route"])
        self.assertEqual(
            documents[inventory.GENERATED_DOCS_DIR / "route-inventory.md"],
            "route-delegation-sentinel\n",
        )

    def test_giant_parse_failure_precedes_route_generation(self) -> None:
        inventory = CHECKER.inventory
        calls: list[str] = []

        def malformed_giant_check(
            _modules: list[object], *, allow_overdue: bool = False
        ) -> list[object]:
            self.assertFalse(allow_overdue)
            calls.append("giant")
            raise inventory.ParseError("synthetic malformed giant metadata")

        def forbidden_route_generation() -> str:
            calls.append("route")
            raise AssertionError("route generation ran after a giant parse failure")

        with patch.object(inventory, "collect_modules", return_value=[]), patch.object(
            inventory, "build_giant_registrations", malformed_giant_check
        ), patch.object(
            inventory, "generated_route_inventory", forbidden_route_generation
        ):
            with self.assertRaisesRegex(inventory.ParseError, "malformed giant metadata"):
                inventory.generated_documents()

        self.assertEqual(calls, ["giant"])

    def test_overdue_giant_warning_allows_route_generation(self) -> None:
        inventory = CHECKER.inventory
        path = "src/config.rs"
        module = inventory.ModuleEntry("config", path, 1200, 1200, 0, ("giant-file",))
        entry = {"file": path, "owner": "team", "decision": "shrink",
                 "deadline": "2026-01-01", "decompose_issue": "#1"}
        err = io.StringIO()
        with patch.object(inventory, "collect_modules", return_value=[module]), \
                patch.object(inventory, "load_giant_file_registry", return_value=([], [entry], [])), \
                patch.object(inventory, "load_giant_file_issue_metadata", return_value={
                    1: {"state": "open", "owners": ["team"], "files": [path]}}), \
                patch.object(inventory, "load_giant_file_closed_issue_transition_list", return_value=set()), \
                patch.object(inventory, "load_giant_file_issue_ratchets", return_value={
                    "closed_deadline_entries": 0, "transition_list_entries": 0}), \
                patch.object(inventory, "today_utc", return_value=date(2026, 10, 26)), \
                patch.object(inventory, "collect_workers", return_value=[]), \
                patch.object(inventory, "render_architecture_doc", return_value="architecture\n"), \
                patch.object(inventory, "generated_route_inventory", return_value="route-sentinel\n") as route, \
                redirect_stderr(err):
            documents = inventory.generated_documents()
        route.assert_called_once_with()
        self.assertEqual(documents[inventory.GENERATED_DOCS_DIR / "route-inventory.md"], "route-sentinel\n")
        self.assertIn("WARNING: giant-file overdue: src/config.rs; deadline 2026-01-01; decompose_issue #1",
                      err.getvalue())

    def test_mounted_route_source_paths_follow_compose_api_router(self) -> None:
        with TemporaryDirectory() as tmp:
            routes_root = Path(tmp) / "src" / "server" / "routes"
            domains_root = routes_root / "domains"
            domains_root.mkdir(parents=True)
            (domains_root / "mounted.rs").write_text("", encoding="utf-8")
            (domains_root / "unmounted.rs").write_text("", encoding="utf-8")
            (routes_root / "v1.rs").write_text("", encoding="utf-8")
            routes_mod = routes_root / "mod.rs"
            routes_mod.write_text(
                textwrap.dedent(
                    """
                    fn compose_api_router(state: AppState) -> ApiRouter {
                        Router::new()
                            .merge(domains::mounted::router(state.clone()))
                            .merge(v1::router(state))
                    }
                    """
                ).lstrip("\n"),
                encoding="utf-8",
            )

            source_paths = CHECKER.inventory.mounted_api_route_source_paths(
                routes_mod, routes_root
            )

            self.assertEqual(
                [path.relative_to(routes_root).as_posix() for path in source_paths],
                ["domains/mounted.rs", "v1.rs"],
            )

    def test_current_repo_api_docs_coverage_passes(self) -> None:
        build_report = CHECKER.build_coverage_report
        reports = []

        def record_report() -> CHECKER.CoverageReport:
            report = build_report()
            reports.append(report)
            return report

        with (
            patch.object(CHECKER, "build_coverage_report", record_report),
            patch.object(CHECKER, "format_report", wraps=CHECKER.format_report) as formatter,
            redirect_stdout(io.StringIO()) as stdout,
        ):
            status = CHECKER.main()

        output = stdout.getvalue()
        sys.stdout.write(output)
        self.assertEqual(status, 0)
        self.assertEqual(len(reports), 1)
        report = reports[0]
        formatter.assert_called_once()
        self.assertIs(formatter.call_args.args[0], report)
        self.assertEqual(output, CHECKER.format_report(report) + "\n")
        self.assertTrue(report.is_clean(), output)


class CliSeverityTest(unittest.TestCase):
    def test_catalog_drift_is_a_warning(self) -> None:
        report = CHECKER.build_coverage_report(mounted=[pair("GET", "/api/new")], docs=[], allowlist={})
        with patch.object(CHECKER, "build_coverage_report", return_value=report), patch("sys.stdout") as stdout:
            self.assertEqual(CHECKER.main(), 0)
        self.assertIn("warning", str(stdout.write.call_args_list))

    def test_scanner_exception_cannot_pass(self) -> None:
        with patch.object(CHECKER, "build_coverage_report", side_effect=RuntimeError("scanner failed")):
            with self.assertRaisesRegex(RuntimeError, "scanner failed"):
                CHECKER.main()


if __name__ == "__main__":
    unittest.main()
