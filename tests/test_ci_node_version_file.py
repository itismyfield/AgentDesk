import json
from pathlib import Path
import re
import unittest


REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = (
    REPO_ROOT / ".github/workflows/ci-main.yml",
    REPO_ROOT / ".github/workflows/ci-nightly.yml",
    REPO_ROOT / ".github/workflows/ci-pr.yml",
)


class CiNodeVersionFileTests(unittest.TestCase):
    def test_dashboard_build_type_checks_src_tests(self) -> None:
        dashboard = REPO_ROOT / "dashboard"
        package = json.loads((dashboard / "package.json").read_text(encoding="utf-8"))
        config = json.loads((dashboard / "tsconfig.json").read_text(encoding="utf-8"))

        scripts = package["scripts"]
        self.assertEqual(scripts["build"], "npm run typecheck && npm run lint && vite build")
        self.assertEqual(scripts["test"], "npm run lint && vitest run")
        self.assertEqual(scripts["typecheck"], "tsc --noEmit -p tsconfig.json")
        self.assertEqual(scripts["lint"], "node scripts/check-hooks.mjs")
        self.assertEqual(config["include"], ["src", "tests", "vite.config.ts", "vitest.config.ts"])
        self.assertTrue(config["compilerOptions"]["strict"])
        self.assertTrue(config["compilerOptions"]["noEmit"])
        self.assertFalse(config.get("exclude"))
        source = (dashboard / "eslint.config.mjs").read_text()
        for rule in ("rules-of-hooks", "exhaustive-deps"):
            self.assertIn(f'"react-hooks/{rule}": "error"', source)
        self.assertIn("noInlineConfig: true", source)
        self.assertNotIn("project", source)
        lock = json.loads((dashboard / "package-lock.json").read_text())["packages"]
        for tool in ("eslint", "eslint-plugin-react-hooks", "@typescript-eslint/parser"):
            self.assertEqual(package["devDependencies"][tool], lock[f"node_modules/{tool}"]["version"])
        for directory, pattern in (("src", "*.test.ts"), ("src", "*.test.tsx"), ("tests", "*.test.tsx")):
            self.assertTrue(list((dashboard / directory).rglob(pattern)))

    def test_setup_node_uses_repository_version_file(self) -> None:
        self.assertRegex((REPO_ROOT / ".nvmrc").read_text(encoding="utf-8"), r"^\d+\.\d+\.\d+\s*$")

        for workflow in WORKFLOWS:
            text = workflow.read_text(encoding="utf-8")
            self.assertNotRegex(text, re.compile(r"^\s+node-version:", re.MULTILINE))
            setup_count = text.count("uses: actions/setup-node@")
            version_file_count = text.count('node-version-file: ".nvmrc"')
            if workflow.name == "ci-main.yml":
                self.assertEqual(setup_count, 0, workflow)
            else:
                self.assertGreater(setup_count, 0, workflow)
            self.assertEqual(version_file_count, setup_count, workflow)


if __name__ == "__main__":
    unittest.main()
