"""Identify CI metadata edits and compare the YAML that controls Rust test execution."""

from pathlib import PurePosixPath

import yaml

WORKFLOW_DIR = PurePosixPath(".github/workflows")
TESTS_DIR = PurePosixPath("tests")
# Only the tool preflight and its CI wiring checks qualify for the script exemption.
CI_TOOL_PATHS = {
    "scripts/check-ci-runner-hardening.sh",
    "scripts/ci/pr_nextest_wiring.rb",
    "scripts/ci/preinstalled-tool.sh",
    "scripts/ci/preinstalled_tools_wiring.rb",
}
PROTECTED_JOBS = {"changes", "base_compare", "rust_scope", "rust_tests", "fake_e2e", "test", "pg15_owner_proof", "test_evidence"}
JOB_DEFAULTS = ("env", "defaults", "permissions")


def is_workflow(path):
    file = PurePosixPath(path)
    return file.parent == WORKFLOW_DIR and file.suffix in (".yml", ".yaml")


def is_ci_metadata(path):
    file = PurePosixPath(path)
    return (is_workflow(path) or path in CI_TOOL_PATHS
            or (file.parent == TESTS_DIR and file.name.startswith("test_") and file.suffix in (".py", ".rb"))
            or (file.suffix == ".md" and (len(file.parts) == 1 or file.parts[0] == "docs")))


def mapping(node):
    if not isinstance(node, yaml.MappingNode):
        raise ValueError("expected a YAML mapping")
    entries = {}
    for key, value in node.value:
        if not isinstance(key, yaml.ScalarNode) or key.value in entries:
            raise ValueError("expected unique scalar YAML keys")
        entries[key.value] = (key.tag, value)
    return entries


def signature(node, signed):
    if id(node) not in signed:
        if isinstance(node, yaml.ScalarNode):
            signed[id(node)] = node.tag, node.value
        elif isinstance(node, yaml.SequenceNode):
            signed[id(node)] = node.tag, [signature(item, signed) for item in node.value]
        else:
            entries = mapping(node).items()
            signed[id(node)] = node.tag, {key: (tag, signature(value, signed)) for key, (tag, value) in entries}
    return signed[id(node)]


def test_wiring(raw):
    """Resolved job definitions for Rust test selection, execution and evidence."""
    workflow = mapping(yaml.compose(raw, Loader=yaml.SafeLoader))
    jobs = mapping(workflow["jobs"][1])
    if "<<" in workflow or "<<" in jobs:
        raise ValueError("workflow and jobs must declare their keys explicitly")
    signed = {}
    selected = {f"jobs.{job}": signature(jobs[job][1], signed) for job in PROTECTED_JOBS & jobs.keys()}
    if selected:
        selected.update({key: signature(workflow[key][1], signed) for key in JOB_DEFAULTS if key in workflow})
    return selected
