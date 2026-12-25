"""Offline contract checks for the unexecuted continuous E2E plan."""
import copy
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import unittest

import yaml

from scripts.e2e.continuous.plan import AGY_CELLS, AGY_SCENARIO
from scripts.e2e.generate_continuous_catalog import build_catalog

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / 'docs/e2e-continuous/bundles.schema1.json'
REGENERATE = 'python3 scripts/e2e/generate_continuous_catalog.py --write'


def read_sources(root):
    sources = {}
    for path in (root / 'tests/e2e/tui_relay/scenarios').glob('*.yaml'):
        raw = path.read_bytes()
        scenario = yaml.safe_load(raw)
        sources[scenario['id']] = (path, scenario, hashlib.sha256(raw).hexdigest())
    return sources


def validate(plan, root=ROOT, sources=None):
    def require(condition, reason):
        if not condition:
            raise ValueError(reason)

    require(plan['schema_version'] == 1, 'unknown manifest schema')
    require(plan['kind'] == 'continuous_e2e_planning_manifest', 'not a planning manifest')
    require(plan['evidence_status'] == 'NOT_RUN', 'plan is not execution evidence')
    require(plan['activation']['enabled'] is False, 'measurement required before activation')
    require(plan['activation']['deployment_hold'] is False, 'deployment policy is alerts only')
    for key, value in plan['activation'].items():
        if key not in ('enabled', 'deployment_hold'):
            require(value is None, 'unmeasured budget or period must remain unknown')
    for bundle in plan['bundles'].values():
        require(bundle['enabled'] is False, 'unmeasured bundle enabled')
        require(bundle['measured'] == dict(runs=0, elapsed_s=None, native_turns=None, tokens=None),
                'zero samples cannot imply zero cost or a measured run')
    catalog = plan['scenario_catalog']
    if sources is None:
        sources = read_sources(root)
    require(set(catalog) == set(sources), f'catalog differs from active YAML inventory; run {REGENERATE}')
    for key, (path, scenario, digest) in sources.items():
        entry = catalog[key]
        require(entry['path'] == str(path.relative_to(root)), f'wrong scenario path; run {REGENERATE}')
        require(entry['sha256'] == digest, f'YAML drift; run {REGENERATE}')
        require(entry['cells'] == scenario['cells'], f'unsupported cell declared; run {REGENERATE}')
        require(entry['coverage_class'] == scenario['coverage_class'], f'coverage reclassified; run {REGENERATE}')
    live = {key for key, value in catalog.items() if value['coverage_class'] == 'live'}
    manual = {key for key, (_, scenario, _) in sources.items() if scenario.get('explicit_only') is True}
    planned_manual = {key for key, invocation in plan['special_invocations'].items()
                      if invocation.get('manual_only') is True}
    agy = {key for key in live if catalog[key]['cells'] == list(AGY_CELLS)}
    require(agy == {key for key, invocation in plan['special_invocations'].items() if invocation.get('runner')},
            'agy live inventory drift')
    require(manual <= live and manual == planned_manual, 'manual-only live inventory drift')
    for key in manual:
        _, scenario, _ = sources[key]
        require(scenario.get('isolation') == 'required' and scenario.get('destructive') is True
                and plan['special_invocations'][key].get('exclusive_filter') is True,
                'manual-only invocation lacks destructive isolation')
    require(set(plan['bundles']) == {'P'}, 'bundle that never runs')
    core = plan['bundles']['P']['occurrences']
    require([(entry['scenario'], entry['provider'], entry['host'], entry['cell']) for entry in core] ==
            [('E-50', 'claude', 'herdr', 'claude-herdr'), ('E-51', 'codex', 'herdr', 'codex-herdr')],
            'wrong core smoke scenario or host')
    require(plan['bundles']['P']['planned_work_prompts'] == plan['bundles']['P']['planned_native_turns'] == 6,
            'core cost plan drift')
    contract = plan['execution_contract']
    require(contract.get('missing_precondition_witness') == 'UNEVALUABLE', 'missing witness must stay unevaluable')
    require({'scenario', 'busy_basis', 'origin', 'operation', 'occurrence'} <=
            set(contract['occurrence_key_fields']), 'result key merges distinct cohorts')
    require(contract['missing_usage'] is None and contract['zero_execution'] == 'NO_DATA', 'missing evidence became success')


def consistent_plan(manifest_path, root):
    plan = json.loads(manifest_path.read_text())
    plan['scenario_catalog'] = build_catalog(root)
    return plan


class ContinuousManifestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        target = self.root / 'tests/e2e/tui_relay/scenarios'
        target.mkdir(parents=True)
        for path in (ROOT / 'tests/e2e/tui_relay/scenarios').glob('*.yaml'):
            shutil.copyfile(path, target / path.name)
        self.plan = consistent_plan(MANIFEST, self.root)

    def test_manifest_matches_live_yaml_inventory(self):
        validate(self.plan, self.root)

    def test_interrupted_tool_result_is_catalogued_but_never_scheduled(self):
        sources = read_sources(self.root)
        self.assertIn('E-8322', set(sources))
        path, scenario, digest = sources['E-8322']
        self.assertEqual(scenario['cells'], ['claude-herdr'])
        plan = json.loads(MANIFEST.read_text())
        self.assertEqual(plan['scenario_catalog']['E-8322'],
                         dict(path=path.relative_to(self.root).as_posix(), sha256=digest,
                              coverage_class='live', cells=['claude-herdr']))
        self.assertEqual(plan['special_invocations']['E-8322'],
                         dict(manual_only=True, exclusive_filter=True))
        self.assertNotIn('E-8322', [entry['scenario'] for entry in plan['bundles']['P']['occurrences']])

    def test_agy_scenarios_belong_to_the_smoke_and_the_daily_run_only(self):
        self.assertEqual({key: self.plan['special_invocations'][key]['runner'] for key in ('E-65', AGY_SCENARIO)},
                         {'E-65': 'post_deploy_smoke', 'E-66': 'agy_driver'})
        plan = copy.deepcopy(self.plan)
        del plan['special_invocations']['E-65']
        with self.assertRaisesRegex(ValueError, 'agy live inventory drift'):
            validate(plan, self.root)

    def test_mutant_rejects_missing_witness_pass_contract(self):
        plan = copy.deepcopy(self.plan)
        plan['execution_contract']['missing_precondition_witness'] = 'PASS'
        with self.assertRaisesRegex(ValueError, 'missing witness'):
            validate(plan, self.root)

    def test_stale_catalog_has_regeneration_command(self):
        plan = copy.deepcopy(self.plan)
        next(iter(plan['scenario_catalog'].values()))['sha256'] = 'stale'
        with self.assertRaises(ValueError) as error:
            validate(plan, self.root)
        self.assertIn(REGENERATE, str(error.exception))

    def test_witness_mutant_ignores_unrelated_catalog_drift(self):
        stale = copy.deepcopy(self.plan)
        next(iter(stale['scenario_catalog'].values()))['sha256'] = 'stale'
        stale['execution_contract']['missing_precondition_witness'] = 'PASS'
        temporary_manifest = self.root / 'stale-manifest.json'
        temporary_manifest.write_text(json.dumps(stale))
        isolated = consistent_plan(temporary_manifest, self.root)
        self.assertEqual(isolated['execution_contract']['missing_precondition_witness'], 'PASS')
        with self.assertRaisesRegex(ValueError, 'missing witness'):
            validate(isolated, self.root)

    def test_mutants_reject_deploy_hold_and_fixture_core(self):
        plan = copy.deepcopy(self.plan)
        plan['activation']['deployment_hold'] = True
        with self.assertRaises(ValueError):
            validate(plan, self.root)
        plan = copy.deepcopy(self.plan)
        plan['bundles']['P']['occurrences'][0].update(
            scenario='E-24', provider='claude', host='herdr', cell='claude-herdr')
        with self.assertRaises(ValueError):
            validate(plan, self.root)

    def test_mutants_reject_false_pass_and_zero_cost(self):
        for change in ('pass', 'zero_cost'):
            plan = copy.deepcopy(self.plan)
            if change == 'pass':
                plan['evidence_status'] = 'PASS'
            else:
                plan['bundles']['P']['measured']['native_turns'] = 0
            with self.assertRaises(ValueError):
                validate(plan, self.root)


if __name__ == '__main__':
    unittest.main()
