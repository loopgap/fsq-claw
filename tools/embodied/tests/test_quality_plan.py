"""Shared quality-plan contracts in the existing Python test discovery."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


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
        self.assertEqual(['-StrictGitState', '-ListUntrackedFiles', '-MaxUntrackedFiles', '17'],
                         rows['workspace-inventory']['Command'][-4:])
        self.assertEqual(['--db', '/opt/fsq-verification/advisory-db'],
                         rows['rust-audit-offline']['Command'][-2:])
        self.assertEqual('runtime-execution-contracts',
                         value['attributions']['budget-work-settlement-contract']['SourceGate'])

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


if __name__ == '__main__':
    unittest.main()
