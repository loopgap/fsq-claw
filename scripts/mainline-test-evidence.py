"""Publish proof for an already completed Cargo mainline run.

This helper only reads the captured receipts and log. It never reruns Cargo or
changes the evidence directory. The output intentionally keeps the schema used
by the former PowerShell helper so existing consumers can migrate atomically.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_json(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def resolve_input(root, value):
    path = Path(value)
    path = (path if path.is_absolute() else root / path).resolve()
    path.relative_to(root.resolve())
    return path


def load_quality_proof(root):
    path = root / 'scripts/quality-test-evidence.py'
    spec = importlib.util.spec_from_file_location('quality_test_evidence', path)
    if spec is None or spec.loader is None:
        raise ValueError('Unable to load Python test evidence parser')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build_proof(root, evidence_directory, prefix):
    if not re.fullmatch(r'[a-z0-9][a-z0-9-]{0,100}', prefix):
        raise ValueError('Invalid receipt prefix')
    root = Path(root).resolve()
    directory = resolve_input(root, evidence_directory)
    outer_path = directory / (prefix + '-result.json')
    outer = read_json(outer_path)
    contract = read_json(directory / (prefix + '-contract.json'))
    before_path = directory / (prefix + '-source-before.json')
    before = read_json(before_path)
    stdout = directory / (prefix + '.stdout')
    stderr = directory / (prefix + '.stderr')
    if (not outer.get('sourceStable') or outer.get('stopReason') or
            not outer.get('post', {}).get('withinBudget') or
            not outer.get('registeredCommandActuallyStarted') or
            outer.get('result') not in ('Pass', 'Fail') or
            (outer.get('result') == 'Pass') != (outer.get('exitCode') == 0) or
            contract.get('captureMode') != 'merged-at-process' or
            len(outer.get('registration', {}).get('command', [])) < 2 or
            outer['registration']['command'][:2] != ['cargo', 'test']):
        raise ValueError('Direct Cargo proof requires stable terminal execution and a real merged process log')
    source_after = directory / (prefix + '-source-after.json')
    if (sha(before_path) != contract.get('sourceBeforeSha256') or
            sha(before_path) != sha(source_after) or
            sha(stdout) != outer.get('stdoutSha256') or
            sha(stderr) != outer.get('stderrSha256') or
            stderr.stat().st_size != 0):
        raise ValueError('Direct Cargo proof input hash changed')

    parser_name = 'scripts/quality-test-evidence.py'
    helper_name = 'scripts/mainline-test-evidence.py'
    runner_name = 'scripts/mainline-run.py'
    sources = before.get('sources', {})
    for name in (parser_name, helper_name, runner_name):
        path = resolve_input(root, name)
        if sources.get(name) != sha(path):
            raise ValueError('Proof source changed: ' + name)
    parser = load_quality_proof(root)
    lines = stdout.read_text(encoding='utf-8', errors='replace').splitlines()
    counted = parser.test_execution_evidence('Cargo', lines, outer.get('exitCode'))
    summaries = [line.strip() for line in lines if re.match(
        r'^test result:\s+(?:ok|FAILED)\.\s+\d+\s+passed;\s+\d+\s+failed;',
        line.strip())]
    outer_sha = sha(outer_path)
    log_name = stdout.relative_to(root).as_posix()
    proof = {
        'schemaVersion': 1,
        'name': outer['registration']['name'],
        'command': list(outer['registration']['command']),
        'parser': 'scripts/quality-test-evidence.py:test_execution_evidence',
        'parserSha256': sources[parser_name],
        'helperSha256': sources[helper_name],
        'outerResultSha256': outer_sha,
        'stdoutSha256': outer['stdoutSha256'],
        'stderrSha256': outer['stderrSha256'],
        'captureMode': 'merged-at-process',
        'logPath': log_name,
        'logSha256': outer['stdoutSha256'],
        'runningTests': counted['RunningTests'],
        'executedTests': counted['ExecutedTests'],
        'completeParentSummaries': len(summaries),
        'testSummaries': summaries,
        'passed': bool(outer['result'] == 'Pass' and outer['exitCode'] == 0 and
                       counted['RunningTests'] > 0 and counted['ExecutedTests'] > 0 and
                       summaries),
        'scope': 'Python Cargo global nonzero-execution parser on a terminal merged FD log. Global tallies may include child summaries; workspace attribution uses the section parser. No product command rerun.',
    }
    if outer['registration']['name'] == 'test-workspace':
        registry_name = 'scripts/quality-gates.json'
        planner_name = 'scripts/quality-plan.py'
        for name in (registry_name, planner_name):
            path = resolve_input(root, name)
            if sources.get(name) != sha(path):
                raise ValueError('Proof source changed: ' + name)
        catalog = read_json(resolve_input(root, registry_name))
        if catalog.get('schemaVersion') != 1 or not catalog.get('steps'):
            raise ValueError('Invalid quality catalog')
        names = set()
        rows = []
        for entry in catalog['steps']:
            spec = entry.get('attribution')
            if not spec or spec.get('SourceGate') != 'test-workspace':
                continue
            name = entry.get('name')
            if not name or name in names:
                raise ValueError('Workspace attribution names must be nonempty and unique')
            names.add(name)
            section = parser.test_section_evidence(lines, spec['SectionKind'], spec['SectionBin'],
                                                   spec.get('Filter'), spec.get('RequiredTests', []))
            rows.append({'name': name, 'spec': spec, 'section': section})
        if not rows:
            raise ValueError('Quality catalog has no workspace attribution')
        proof['workspaceAttribution'] = {
            'sourceGate': 'test-workspace', 'registrySource': registry_name,
            'registrySha256': sources[registry_name], 'plannerSource': planner_name,
            'plannerSha256': sources[planner_name], 'runIdentity': outer_sha,
            'logPath': log_name, 'logSha256': outer['stdoutSha256'], 'rows': rows,
        }
    return proof


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument('--root', required=True)
    parser.add_argument('--evidence-directory', required=True)
    parser.add_argument('--prefix', required=True)
    args = parser.parse_args(argv)
    proof = build_proof(args.root, args.evidence_directory, args.prefix)
    print(json.dumps(proof, ensure_ascii=False, separators=(',', ':')))
    return 0


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
        print(str(error), file=sys.stderr)
        raise SystemExit(1)
