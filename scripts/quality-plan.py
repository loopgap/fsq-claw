"""Project the shared quality catalog without executing gates or publishing evidence."""

import argparse
import copy
import json
from pathlib import Path
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
with (ROOT / 'rust-toolchain.toml').open('rb') as stream:
    RUST_VERSION = tomllib.load(stream)['toolchain']['channel']
WINDOWS_GNU_TOOLCHAIN = f'{RUST_VERSION}-x86_64-pc-windows-gnu'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read_json(path):
    return json.loads(path.read_text(encoding='utf-8-sig'))


def strings(value):
    return isinstance(value, list) and all(isinstance(item, str) and item.strip() for item in value)


def runtime_definitions(root, platform):
    """Use the existing runtime manifest, including its non-Windows test overrides."""
    manifest = read_json(root / 'scripts/runtime-contracts.json')
    require(manifest.get('schemaVersion') == 1 and
            set(manifest.get('platforms', [])) == {'windows', 'nonWindows'},
            'unsupported runtime manifest schema or platforms')
    entries = manifest.get('contracts')
    require(isinstance(entries, list) and entries, 'empty runtime manifest')
    result, names = [], set()
    projection = 'windows' if platform == 'windows' else 'nonWindows'
    for entry in entries:
        require(isinstance(entry, dict), 'invalid runtime definition')
        name = entry.get('name')
        require(isinstance(name, str) and name.strip() and name not in names,
                'empty or duplicate runtime name')
        names.add(name)
        for field in ('group', 'package', 'stage', 'category', 'sectionKind', 'sectionBin'):
            require(isinstance(entry.get(field), str) and entry[field].strip(),
                    f'runtime {name} is missing {field}')
        require(entry['group'] in ('execution', 'skills', 'media', 'storage') and
                entry['stage'] in ('hardware', 'recovery') and
                entry['category'] in ('HardwareContract', 'Recovery') and
                strings(entry.get('command')) and entry['command'][:2] == ['cargo', 'test'],
                f'invalid runtime metadata: {name}')
        platforms = entry.get('platforms', [])
        require(strings(platforms) and set(platforms) <= {'windows', 'nonWindows'},
                f'invalid runtime platforms: {name}')
        overrides = entry.get('platformOverrides', {})
        require(isinstance(overrides, dict) and set(overrides) <= {'windows', 'nonWindows'},
                f'invalid runtime overrides: {name}')
        tests = entry.get('requiredTests', [])
        require(strings(tests) and len(tests) == len(set(tests)),
                f'invalid runtime required tests: {name}')
        tests = list(tests)
        override = overrides.get(projection, {})
        require(isinstance(override, dict) and
                set(override) <= {'appendRequiredTests', 'excludeRequiredTests'},
                f'invalid runtime override: {name}')
        for field in ('appendRequiredTests', 'excludeRequiredTests'):
            values = override.get(field, [])
            require(strings(values) and len(values) == len(set(values)),
                    f'invalid runtime override tests: {name}')
            for test in values:
                if field == 'appendRequiredTests':
                    require(test not in tests, f'duplicate runtime required test: {name}')
                    tests.append(test)
                else:
                    require(test in tests, f'unregistered runtime excluded test: {name}')
                    tests.remove(test)
        if platforms and projection not in platforms:
            continue
        result.append(dict(Name=name, Group=entry['group'], Package=entry['package'],
            Command=list(entry['command']), Stage=entry['stage'], Category=entry['category'],
            SectionKind=entry['sectionKind'], SectionBin=entry['sectionBin'], RequiredTests=tests))
    return result


def plan(root, stage, context):
    """Resolve metadata from explicit inputs; no tool discovery or gate execution occurs."""
    root = Path(root)
    catalog = read_json(root / 'scripts/quality-gates.json')
    require(catalog.get('schemaVersion') == 1, 'unsupported quality catalog schema')
    stages, entries = catalog.get('stages'), catalog.get('steps')
    require(isinstance(stages, dict) and stages and isinstance(entries, list) and entries,
            'invalid quality catalog')
    stage = stage.lower()
    require(stage in stages, f'unknown quality stage: {stage}')
    for name, definition in stages.items():
        require(isinstance(definition, dict) and strings(definition.get('select')) and
                definition['select'] and set(definition['select']) <= stages.keys() and
                len(definition['select']) == len(set(definition['select'])) and
                isinstance(definition.get('description'), str), f'invalid stage: {name}')
    required_context = {'platform', 'embodiedPython', 'windowsGnu', 'advisoryFormat',
                        'strictGitState', 'inventoryUntrackedFileLimit', 'inVerificationContainer'}
    require(isinstance(context, dict) and set(context) == required_context,
            'quality plan requires an explicit complete context')
    require(context['platform'] in ('windows', 'linux', 'macos'), 'unsupported host platform')
    for name in ('windowsGnu', 'advisoryFormat', 'strictGitState', 'inVerificationContainer'):
        require(type(context[name]) is bool, f'invalid boolean context: {name}')
    require(isinstance(context['embodiedPython'], str) and context['embodiedPython'].strip(),
            'invalid context: embodiedPython')
    require(type(context['inventoryUntrackedFileLimit']) is int and
            1 <= context['inventoryUntrackedFileLimit'] <= 200, 'invalid untracked-file limit')
    require(not context['windowsGnu'] or context['platform'] == 'windows',
            'Windows GNU prefix requires Windows')
    steps, attributions, names = [], {}, set()

    def add(entry):
        name = entry.get('name')
        require(isinstance(name, str) and name.strip() and name not in names,
                'empty or duplicate gate name')
        names.add(name)
        require(entry.get('stage') in stages and entry.get('category') in
                ('Software', 'Recovery', 'Security', 'PortabilitySize', 'HardwareContract', 'Maintainability')
                and strings(entry.get('command')) and entry['command'], f'invalid gate: {name}')
        require(type(entry.get('required', True)) is bool and
                entry.get('requiredPlatform', 'Any') in ('Any', 'Linux') and
                entry.get('testFramework', 'Cargo') in ('Cargo', 'Unittest') and
                isinstance(entry.get('note', ''), str), f'invalid gate flags: {name}')
        variant = entry.get('variant')
        require(variant in (None, 'windowsGnu', 'format', 'strictInventory', 'offlineAudit'),
                f'unknown command variant: {name}')
        command = [
            sys.executable if token == '{python}'
            else context[token[1:-1]] if token == '{embodiedPython}'
            else token
                   for token in entry['command']]
        required = entry.get('required', True) and entry['stage'] not in ('quick', 'core')
        if entry.get('requiredPlatform') == 'Linux':
            required = required and context['platform'] == 'linux'
        note = entry.get('note', '')
        if variant in ('windowsGnu', 'format') and context['windowsGnu']:
            command = ['rustup', 'run', WINDOWS_GNU_TOOLCHAIN] + command
        if variant == 'format' and context['advisoryFormat']:
            required = False
            note = 'format was explicitly downgraded; release status will be UNVERIFIED'
        if variant == 'strictInventory' and context['strictGitState']:
            command += ['--strict-git-state', '--list-untracked-files', '--max-untracked-files',
                        str(context['inventoryUntrackedFileLimit'])]
        if variant == 'offlineAudit' and context['inVerificationContainer']:
            command += ['--db', '/opt/fsq-verification/advisory-db']
        steps.append(dict(Name=name, Stage=entry['stage'], Category=entry['category'], Command=command,
            Required=required, Note=note, RequireTestExecution='testFramework' in entry,
            TestFramework=entry.get('testFramework', 'Cargo'), RequiredPlatform=entry.get('requiredPlatform', 'Any')))
        if 'attribution' in entry:
            attribution = copy.deepcopy(entry['attribution'])
            require(isinstance(attribution, dict) and set(attribution) ==
                    {'SourceGate', 'SectionKind', 'SectionBin', 'Filter', 'RequiredTests'} and
                    all(isinstance(attribution[key], str) and attribution[key].strip()
                        for key in ('SourceGate', 'SectionKind', 'SectionBin')) and
                    (attribution['Filter'] is None or isinstance(attribution['Filter'], str)) and
                    strings(attribution['RequiredTests']) and
                    len(attribution['RequiredTests']) == len(set(attribution['RequiredTests'])),
                    f'invalid attribution: {name}')
            attributions[name] = attribution

    runtime_count = 0
    for entry in entries:
        require(isinstance(entry, dict), 'invalid gate catalog entry')
        if 'runtimeContracts' not in entry:
            add(entry)
            continue
        require(entry == {'runtimeContracts': True}, 'invalid runtime reference')
        runtime_count += 1
        groups = ['all'] if stage == 'all' else ['execution', 'skills', 'media', 'storage']
        for group in groups:
            recovery = group in ('media', 'storage')
            add(dict(name=f'runtime-{group}-contracts', stage='recovery' if recovery else 'hardware',
                category='Recovery' if recovery else 'HardwareContract', requiredPlatform='Linux',
                testFramework='Cargo', command=[
                    sys.executable, '-B',
                    'scripts/quality-native-gates.py', '--gate', f'runtime-{group}-contracts']))
        for contract in runtime_definitions(root, context['platform']):
            source_gate = 'runtime-all-contracts' if stage == 'all' else f"runtime-{contract['Group']}-contracts"
            add(dict(name=contract['Name'], stage=contract['Stage'], category=contract['Category'],
                command=[sys.executable, '-B',
                         'scripts/quality-native-gates.py', '--gate', 'runtime-contract',
                         '--name', contract['Name']], required=False, requiredPlatform='Linux',
                testFramework='Cargo',
                note='aggregated under ' + source_gate + '; retained as a non-required attribution for traceability',
                attribution=dict(
                    SourceGate=source_gate,
                    SectionKind=contract['SectionKind'], SectionBin=contract['SectionBin'],
                    Filter=None, RequiredTests=contract['RequiredTests'])))
    require(runtime_count == 1, 'quality catalog must reference runtime contracts exactly once')
    require(all(source['SourceGate'] in names for source in attributions.values()),
            'attribution references an unregistered gate')
    selected = list(stages[stage]['select'])
    return dict(steps=steps, attributions=attributions, selectedStages=selected, stages=stages,
                selectedSteps=[step for step in steps if step['Stage'] in selected])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--stage', default='all')
    parser.add_argument('--json', action='store_true')
    parser.add_argument('--context-json', required=True)
    args = parser.parse_args(argv)
    try:
        result = plan(ROOT, args.stage, json.loads(args.context_json))
    except (ValueError, OSError, KeyError, TypeError) as error:
        print(f'Quality plan failed: {error}', file=sys.stderr)
        return 1
    print(json.dumps(result, ensure_ascii=False, separators=(',', ':')))
    return 0


if __name__ == '__main__':
    sys.exit(main())
