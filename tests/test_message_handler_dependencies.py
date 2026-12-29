import re
import unittest
from pathlib import Path

from scripts.rust_production import production_lines


class MessageHandlerDependencies(unittest.TestCase):
    def test_no_root_feature_dependencies(self):
        discord = Path("src/services/chat")
        features = {
            "actions", "admin_host_guard", "terminal",
            "status", "e2e_control", "models",
        }
        root = {
            name
            for _, line, prod in production_lines(discord / "mod.rs") if prod
            for name in re.findall(r"\bmod\s+(\w+)", line)
        }
        handler = discord / "input/start"
        dependency = re.compile(r"(?<=::)\w+|\b\w+(?=\s*::)|(?<=[{,])\s*\w+")
        violations = []
        for path in [handler.with_suffix(".rs"), *sorted(handler.rglob("*.rs"))]:
            if path.name.endswith("_tests.rs") or path.name == "tests.rs":
                continue
            if "tests" in path.parts or "test_support" in path.stem:
                continue
            for number, line, prod in production_lines(path):
                if prod and root & features & {name.strip() for name in dependency.findall(line)}:
                    violations.append(f"{path}:{number} {line.strip()}")
        self.assertEqual(len(violations), 0, "\n".join(violations))
