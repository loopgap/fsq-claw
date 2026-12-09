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
    value = dict(platform=platform, npm='npm.cmd' if platform == 'windows' else 'npm',
                 embodiedPython='3.15.0b1', windowsGnu=False, advisoryFormat=False,
                 strictGitState=False, inventoryUntrackedFileLimit=25,
                 inVerificationContainer=False)
    value.update(changes)
    return value


class QualityPlanTests(unittest.TestCase):
    def test_registration_order_and_platform_requirements(self):
        windows = planner.plan(ROOT, 'all', context())
        names = [step['Name'] for step in windows['selectedSteps']]
        self.assertLess(names.index('gui-install'), names.index('check-workspace'))
        self.assertLess(names.index('gui-build'), names.index('test-workspace'))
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


if __name__ == '__main__':
    unittest.main()
