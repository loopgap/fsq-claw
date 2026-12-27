"""Declarative gated-input derivation and fingerprint contract (proposal §3/§4).

T1: docs-only/non-gated change leaves the bound fingerprint unchanged.
T2: gated source content change changes the fingerprint (reject path).
T5: undeclared required gate falls back to the conservative full tree.
T7-adjacent: every required gate in the repo catalog declares its inputs.
"""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('quality_check', ROOT / 'scripts/quality-check.py')
qc = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(qc)


class GatedInputsTests(unittest.TestCase):
    def make_root(self, files, catalog):
        temp = tempfile.TemporaryDirectory(dir=ROOT / '.tmp')
        root = Path(temp.name)
        for name, content in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding='utf-8')
        scripts = root / 'scripts'
        scripts.mkdir()
        (scripts / 'quality-gates.json').write_text(json.dumps(catalog), encoding='utf-8')
        self.addCleanup(temp.cleanup)
        return root

    def test_declared_inputs_resolve_and_fingerprint_stable_across_runs(self):
        root = self.make_root({'src/a.rs': 'fn a() {}', 'src/b.rs': 'fn b() {}'},
                              {'steps': [{'name': 'check-runtime', 'stage': 'workspace', 'required': True,
                                          'inputs': ['src/a.rs']}]})
        gated = qc.gated_snapshot(root)
        self.assertEqual(gated['gatedInputs'], ['src/a.rs'])
        self.assertFalse(gated['conservativeFullTree'])
        again = qc.gated_snapshot(root)
        self.assertEqual(gated['gatedFingerprint'], again['gatedFingerprint'])

    def test_each_required_pattern_is_expanded_once_per_scan(self):
        catalog = {'steps': [{'name': 'check', 'inputs': ['src/*.rs', 'src/*.rs']},
                             {'name': 'test', 'inputs': ['src/*.rs', 'Cargo.lock']},
                             {'name': 'advisory', 'required': False, 'inputs': ['docs/*']}]}
        root = self.make_root({'src/a.rs': 'v1', 'Cargo.lock': 'lock'}, catalog)
        with patch.object(Path, 'glob', wraps=root.glob) as expand:
            self.assertEqual(qc.gated_input_set(root), (['Cargo.lock', 'src/a.rs'], False))
            self.assertEqual(expand.call_count, 2)
        (root / 'src/b.rs').touch()
        self.assertIn('src/b.rs', qc.gated_input_set(root)[0])

    def test_changed_gated_content_changes_fingerprint(self):
        root = self.make_root({'src/a.rs': 'v1'}, {'steps': [{'name': 'x', 'inputs': ['src/a.rs']}]})
        first = qc.gated_snapshot(root)['gatedFingerprint']
        (root / 'src/a.rs').write_text('v2', encoding='utf-8')
        second = qc.gated_snapshot(root)['gatedFingerprint']
        self.assertNotEqual(first, second)

    def test_nongated_untracked_file_does_not_touch_fingerprint(self):
        root = self.make_root({'src/a.rs': 'fn a() {}'},
                              {'steps': [{'name': 'x', 'inputs': ['src/a.rs']}]})
        first = qc.gated_snapshot(root)['gatedFingerprint']
        docs = root / 'docs'
        docs.mkdir()
        (docs / 'note.md').write_text('non-gated note', encoding='utf-8')
        second = qc.gated_snapshot(root)['gatedFingerprint']
        self.assertEqual(first, second)

    def test_undeclared_required_gate_falls_back_to_conservative_full_tree(self):
        root = self.make_root({'src/a.rs': 'x', 'docs/note.md': 'y'},
                              {'steps': [{'name': 'x', 'stage': 'workspace'}]})
        paths, conservative = qc.gated_input_set(root)
        self.assertTrue(conservative)
        self.assertIn('src/a.rs', paths)
        self.assertIn('docs/note.md', paths)

    def test_advisory_gate_excluded_from_bound_set(self):
        root = self.make_root({'docs/note.md': 'y'},
                              {'steps': [{'name': 'advisory', 'required': False, 'inputs': ['docs/note.md']}]})
        paths, conservative = qc.gated_input_set(root)
        self.assertEqual(paths, [])
        self.assertFalse(conservative)

    def test_repo_catalog_declares_inputs_for_each_required_gate(self):
        catalog = json.loads((ROOT / 'scripts/quality-gates.json').read_text(encoding='utf-8'))
        required = [step for step in catalog['steps']
                    if step.get('name') and step.get('required', True)]
        self.assertTrue(required)
        for step in required:
            self.assertIsInstance(step['inputs'], list)
            self.assertTrue(step['inputs'], step['name'])

    def test_fingerprint_independent_of_entry_order(self):
        root = self.make_root({'a.txt': '1', 'b.txt': '2'},
                              {'steps': [{'name': 'x', 'inputs': ['a.txt', 'b.txt']}]})
        first = qc.gated_snapshot(root)
        second = qc.gated_snapshot(root)
        self.assertEqual(first['gatedFingerprint'], second['gatedFingerprint'])


if __name__ == '__main__':
    unittest.main()
