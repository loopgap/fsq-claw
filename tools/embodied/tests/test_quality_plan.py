"""Shared quality-plan contracts in the existing Python test discovery."""

import importlib.util
import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location('quality_plan', ROOT / 'scripts/quality-plan.py')
planner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(planner)


def context(platform='windows', **changes):
    value = dict(platform=platform, embodiedPython='3.15.3', windowsGnu=False, advisoryFormat=False,
                 strictGitState=False, inventoryUntrackedFileLimit=25,
                 inVerificationContainer=False)
    value.update(changes)
    return value


class QualityPlanTests(unittest.TestCase):
    def test_microduck_build_contract_binds_test_and_patch_content(self):
        spec = importlib.util.spec_from_file_location('gated_quality_check', ROOT / 'scripts/quality-check.py')
        quality = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(quality)
        catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
        inputs = ('integrations/microduck/tests/test_build_cache.py',
                  'integrations/microduck/patches/robotd-agent.patch')
        bound, conservative = quality.gated_input_set(ROOT, catalog)
        self.assertFalse(conservative)
        for name in inputs:
            with self.subTest(input=name):
                self.assertIn(name, bound)
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            for name in inputs:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'original')
            for name in inputs:
                with self.subTest(changed=name):
                    before = quality.gated_snapshot(root, catalog)
                    (root / name).write_bytes(b'changed')
                    after = quality.gated_snapshot(root, catalog)
                    self.assertNotEqual(before['gatedFingerprint'], after['gatedFingerprint'])
                    self.assertEqual(before['gatedInputs'], after['gatedInputs'])

    def test_native_gui_is_required_once_and_runs_without_web_dependencies(self):
        for platform in ('windows', 'linux', 'macos'):
            with self.subTest(platform=platform):
                options = context(platform, inVerificationContainer=platform == 'linux')
                gui = planner.plan(ROOT, 'gui', options)['selectedSteps']
                native = next(step for step in gui if step['Name'] == 'gui-native-entrypoint')
                self.assertTrue(native['Required'] and native['RequireTestExecution'])
                self.assertEqual(native['TestFramework'], 'Cargo')
                self.assertEqual(native['Command'], ['cargo', 'test', '--locked', '-p', 'claw-gui',
                    '--no-default-features', '--features', 'native', '--bin', 'claw-gpui'])
                full = planner.plan(ROOT, 'all', options)['selectedSteps']
                self.assertEqual(full.count(native), 1)

    def test_registration_order_and_platform_requirements(self):
        windows = planner.plan(ROOT, 'all', context())
        names = [step['Name'] for step in windows['selectedSteps']]
        self.assertEqual(len(names), len(set(names)))
        self.assertEqual('test-workspace', windows['attributions']['graph-recovery-contract']['SourceGate'])
        self.assertFalse(next(step for step in windows['steps']
                              if step['Name'] == 'runtime-all-contracts')['Required'])
        linux = planner.plan(ROOT, 'all', context('linux'))
        self.assertTrue(next(step for step in linux['steps']
                             if step['Name'] == 'runtime-all-contracts')['Required'])
        self.assertEqual('runtime-all-contracts',
                         linux['attributions']['budget-work-settlement-contract']['SourceGate'])
        macos = planner.plan(ROOT, 'all', context('macos'))
        self.assertFalse(next(step for step in macos['steps']
                              if step['Name'] == 'runtime-all-contracts')['Required'])

    def test_partial_group_and_options(self):
        value = planner.plan(ROOT, 'recovery', context('linux', advisoryFormat=True,
            strictGitState=True, inventoryUntrackedFileLimit=17, inVerificationContainer=True))
        rows = {step['Name']: step for step in value['steps']}
        self.assertIn('runtime-media-contracts', rows)
        self.assertNotIn('runtime-all-contracts', rows)
        self.assertFalse(rows['fmt-check']['Required'])
        self.assertEqual(['--strict-git-state', '--list-untracked-files', '--max-untracked-files', '17'],
                         rows['workspace-inventory']['Command'][-4:])
        self.assertEqual(['--db', '/opt/fsq-verification/advisory-db'],
                         rows['rust-audit-offline']['Command'][-2:])
        self.assertEqual('runtime-execution-contracts',
                         value['attributions']['budget-work-settlement-contract']['SourceGate'])

    def test_windows_gnu_commands_use_the_current_pinned_toolchain(self):
        value = planner.plan(ROOT, 'all', context(windowsGnu=True))
        steps = {step['Name']: step for step in value['selectedSteps']}
        expected = ['rustup', 'run', f'{planner.RUST_VERSION}-x86_64-pc-windows-gnu']
        self.assertEqual(expected, steps['clippy-workspace-strict']['Command'][:3])
        self.assertEqual(expected, steps['fmt-check']['Command'][:3])

    def test_strict_inventory_plan_reaches_native_argument_parser(self):
        spec = importlib.util.spec_from_file_location('inventory_native', ROOT / 'scripts/quality-native-gates.py')
        native = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(native)
        for platform in ('windows', 'linux', 'macos'):
            value = planner.plan(ROOT, 'all', context(platform, strictGitState=True,
                                                     inventoryUntrackedFileLimit=17))
            command = next(step['Command'] for step in value['steps'] if step['Name'] == 'workspace-inventory')
            with self.subTest(platform=platform), patch.object(native, 'dispatch', return_value=0) as dispatch:
                self.assertEqual(native.main(command[3:]), 0)
                dispatch.assert_called_once_with('workspace-inventory', None, None, True, True, 17, None)

    def test_catalog_rejects_duplicate_gate(self):
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            scripts = root / 'scripts'
            scripts.mkdir()
            (scripts / 'runtime-contracts.json').write_bytes((ROOT / 'scripts/runtime-contracts.json').read_bytes())
            catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
            catalog['steps'].append(dict(catalog['steps'][0]))
            (scripts / 'quality-gates.json').write_text(json.dumps(catalog), encoding='utf-8')
            with self.assertRaisesRegex(ValueError, 'duplicate gate name'):
                planner.plan(root, 'all', context())

    def test_runtime_platform_overrides_and_commands_preserve_native_coverage(self):
        windows = {item['Name']: item for item in planner.runtime_definitions(ROOT, 'windows')}
        linux = {item['Name']: item for item in planner.runtime_definitions(ROOT, 'nonWindows')}
        unix_only = {'http-payload-contract', 'model-socket-admission-contract', 'headless-inspection-contract'}
        self.assertFalse(unix_only & windows.keys())
        self.assertTrue(unix_only <= linux.keys())
        stop = 'stop_admission_exhaustion_does_not_release_live_worker'
        self.assertNotIn(stop, windows['direct-tool-request-contract']['RequiredTests'])
        self.assertIn(stop, linux['direct-tool-request-contract']['RequiredTests'])
        self.assertEqual(len(set(linux['explicit-skill-cli-contract']['RequiredTests']) -
                             set(windows['explicit-skill-cli-contract']['RequiredTests'])), 2)
        for item in linux.values():
            self.assertIn('--locked', item['Command'])
            self.assertIn('--no-fail-fast', item['Command'])
            self.assertEqual(len(item['RequiredTests']), len(set(item['RequiredTests'])))

    def test_runtime_manifest_rejects_schema_duplicate_and_override_drift(self):
        original = json.loads((ROOT / 'scripts/runtime-contracts.json').read_text(encoding='utf-8'))
        mutations = [lambda value: value.update(schemaVersion=99),
                     lambda value: value['contracts'].append(copy.deepcopy(value['contracts'][0])),
                     lambda value: value['contracts'][0].update(requiredTests=['same', 'same']),
                     lambda value: value['contracts'][0].update(requiredTests='abc'),
                     lambda value: value['contracts'][0].update(command=['true']),
                     lambda value: value['contracts'][0].update(platformOverrides={
                         'nonWindows': {'excludeRequiredTests': ['unregistered']}})]
        with tempfile.TemporaryDirectory(dir=ROOT / '.tmp') as directory:
            root = Path(directory)
            (root / 'scripts').mkdir()
            for mutate in mutations:
                value = copy.deepcopy(original)
                mutate(value)
                (root / 'scripts/runtime-contracts.json').write_text(json.dumps(value), encoding='utf-8')
                with self.subTest(mutation=mutate), self.assertRaises(ValueError):
                    planner.runtime_definitions(root, 'nonWindows')


class D2GateMergeTests(unittest.TestCase):
    """D2: runtime contract cases are aggregated, not counted independently."""

    def definitions(self):
        return {entry['Name']: entry for entry in planner.runtime_definitions(ROOT, 'nonWindows')}

    def test_runtime_cases_remain_registered_under_the_aggregated_gate(self):
        plan = planner.plan(ROOT, 'all', context('linux'))
        definitions = self.definitions()
        individual = [step for step in plan['steps'] if step['Name'] in definitions]
        self.assertEqual(len(individual), len(definitions))
        aggregated = [step for step in plan['steps'] if step['Name'] == 'runtime-all-contracts']
        self.assertEqual(len(aggregated), 1)
        self.assertTrue(aggregated[0]['Required'])
        self.assertEqual(aggregated[0]['Command'][-2:], ['--gate', 'runtime-all-contracts'])
        for step in individual:
            attribution = plan['attributions'][step['Name']]
            self.assertFalse(step['Required'])
            self.assertEqual(attribution['SourceGate'], 'runtime-all-contracts')
            self.assertEqual(attribution['RequiredTests'],
                             definitions[step['Name']]['RequiredTests'])

    def test_required_count_targets_the_merged_total(self):
        linux = planner.plan(ROOT, 'all', context('linux'))
        windows = planner.plan(ROOT, 'all', context())
        self.assertEqual(sum(1 for step in linux['steps'] if step['Required']), 38)
        self.assertEqual(sum(1 for step in windows['steps'] if step['Required']), 36)

    def test_partial_stage_attributes_cases_to_the_group_gate(self):
        plan = planner.plan(ROOT, 'recovery', context('linux'))
        definitions = self.definitions()
        individual = [step for step in plan['steps'] if step['Name'] in definitions]
        self.assertTrue(individual)
        for step in individual:
            attribution = plan['attributions'][step['Name']]
            self.assertFalse(step['Required'])
            self.assertEqual(attribution['SourceGate'],
                             f"runtime-{definitions[step['Name']]['Group']}-contracts")


if __name__ == '__main__':
    unittest.main()
