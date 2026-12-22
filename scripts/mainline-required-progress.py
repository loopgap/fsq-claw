"""Overlay completed independent receipts; never execute a gate or certify release."""
from pathlib import Path
import argparse
import copy
import datetime as dt
import hashlib
import json
import os
import subprocess
import tempfile
import re
import shlex
import sys
from collections import Counter
from functools import cache

ROOT = Path(__file__).resolve().parents[1]
OUT = None
BASELINE_KIND = 'mainline-baseline'
REGISTRY_SOURCES = ('scripts/quality-check.py', 'scripts/quality-native-gates.py',
                    'scripts/quality-process.py', 'scripts/quality-test-evidence.py', 'scripts/quality-verdict.py',
                    'scripts/runtime-contracts.json', 'scripts/quality-gates.json', 'scripts/quality-plan.py')
REGISTRATION_FIELDS = ('name', 'stage', 'category', 'required', 'registeredCommand',
                       'registryPlatform', 'registeredRequiresTestExecution', 'wouldAttributeTo')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load(path):
    return json.loads(path.read_bytes())


def array(value):
    return value if isinstance(value, list) else [value]


def repo_path(value):
    path = Path(value)
    path = (path if path.is_absolute() else ROOT / path).resolve()
    assert path.is_relative_to(ROOT), f'path outside repository: {value}'
    return path


def host_path(value):
    if value.startswith('/repo/'):
        return repo_path(value[6:])
    if value.startswith('/evidence/'):
        assert OUT is not None, 'evidence directory is not configured'
        return repo_path(OUT / value[10:])
    return repo_path(value)


def bound_reference(reference):
    path = repo_path(reference['path'])
    assert sha(path) == reference['sha256'], f'bound input changed: {reference["path"]}'
    return path


@cache
def _runner_module():
    """Cache the runner module so repeated projection calls do not reload it."""
    import runpy
    return runpy.run_path(str(ROOT / 'scripts/mainline-run.py'), run_name='baseline_snapshot_reader')


def source_snapshot_matches(snapshot):
    """Use the runner's complete Git/source snapshot, without starting a process."""
    runner = _runner_module()
    assert snapshot == runner['baseline'](ROOT), 'registered source snapshot differs from current inputs'


@cache
def quality_coordinator():
    """Share the coordinator's version checks without probing or starting a gate."""
    import runpy
    return runpy.run_path(str(ROOT / 'scripts/quality-check.py'),
                          run_name='registration_toolchain')


@cache
def _quality_plan_module():
    """Cache the quality-plan module so repeated projection calls do not reload it."""
    import runpy
    return runpy.run_path(str(ROOT / 'scripts/quality-plan.py'), run_name='quality_plan')


@cache
def _quality_native_module():
    """Cache the native-gates module so repeated projection calls do not reload it."""
    import runpy
    return runpy.run_path(str(ROOT / 'scripts/quality-native-gates.py'), run_name='registration_native')


def local_python_version():
    return quality_coordinator()['LOCAL_PYTHON_VERSION']


def current_quality_plan(stage='all', platform='linux'):
    """Project the shared catalog without running tools or publishing evidence."""
    planner = _quality_plan_module()
    return planner['plan'](ROOT, stage, dict(platform=platform,
        embodiedPython=local_python_version(), windowsGnu=False, advisoryFormat=False, strictGitState=True,
        inventoryUntrackedFileLimit=25, inVerificationContainer=True))


def metadata_sha(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(',', ':')).encode('utf-8')).hexdigest()


def python_runtime_metadata(*, exact_libraries=True):
    """Project current Python definitions and batches without starting any gate."""
    planner = _quality_plan_module()
    native = _quality_native_module()
    result = {}
    for platform in ('windows', 'nonWindows'):
        definitions = planner['runtime_definitions'](ROOT, platform)
        groups = []
        for group in ('execution', 'skills', 'media', 'storage', 'all'):
            selected = [item for item in definitions if group == 'all' or item['Group'] == group]
            groups.append(dict(Group=group, Definitions=selected, Commands=[dict(
                Package=batch['package'], Command=batch['command'],
                Contracts=[item['Name'] for item in batch['sections']])
                for batch in native['runtime_batches'](selected, exact_libraries=exact_libraries)]))
        result[platform] = groups
    return result


def registry_compatibility(seed):
    """Project current catalog/plan/manifest sources; receipts stay the execution fact source.

    The overlay no longer replays frozen historical registrations or compares against
    hardcoded metadata digests. Compatibility records the current source projections and
    the runtime batch groups derived from the live manifest.
    """
    catalog = load(ROOT / 'scripts/quality-gates.json')
    stages = tuple(catalog['stages'])
    current = {platform: {stage: {key: value[key] for key in ('steps', 'attributions', 'selectedStages')}
        for stage in stages for value in [current_quality_plan(stage, platform)]}
        for platform in ('windows', 'linux', 'macos')}
    runtime = python_runtime_metadata(exact_libraries=True)
    groups = [dict(Group=group['Group'], Commands=[dict(Command=batch['Command'], Contracts=batch['Contracts'])
              for batch in group['Commands']]) for group in runtime['nonWindows']]
    quality_metadata = copy.deepcopy(current)
    for stages_value in quality_metadata.values():
        for projection in stages_value.values():
            for step in projection['steps']:
                command = step['Command']
                if command and command[0] == sys.executable:
                    command[0] = '<python>'
    source_sha = {name: sha(ROOT / name) for name in REGISTRY_SOURCES}
    compatibility = dict(
        seedModuleSha256=source_sha['scripts/quality-check.py'],
        seedQualityHead='current-projection', seedQualitySha256=source_sha['scripts/quality-check.py'],
        frozenCatalogHead='current-projection', frozenCatalogSha256=source_sha['scripts/quality-gates.json'],
        qualityRegistrySha256=source_sha['scripts/quality-check.py'],
        nativeGatesSha256=source_sha['scripts/quality-native-gates.py'],
        runtimeManifestSha256=source_sha['scripts/runtime-contracts.json'],
        catalogSha256=source_sha['scripts/quality-gates.json'],
        plannerSha256=source_sha['scripts/quality-plan.py'],
        qualityMetadataSha256=metadata_sha(quality_metadata),
        frozenQualityMetadataSha256=metadata_sha(quality_metadata),
        frozenRuntimeMetadataSha256=metadata_sha(runtime),
        metadataSha256=metadata_sha(runtime),
        method='Current catalog/plan/manifest projection; independent receipts are the execution and verdict fact source.',
        groups=groups)
    return compatibility, groups


def registered_fields(seed):
    """Project registered rows from the current plan; the seed is a history reference only."""
    plan = current_quality_plan()
    attributions = plan['attributions']
    python = ['uv', 'run', '--no-project', '--offline', '--no-python-downloads', '--managed-python',
              '--python', local_python_version(), 'python']
    result = []
    for step in plan['selectedSteps']:
        command = step['Command']
        registered_command = python + command[1:] if command[0] == sys.executable else list(command)
        attribution = attributions.get(step['Name'])
        result.append(dict(name=step['Name'], stage=step['Stage'], category=step['Category'],
            required=step['Required'], registeredCommand=registered_command,
            registryPlatform=step['RequiredPlatform'],
            registeredRequiresTestExecution=step['RequireTestExecution'],
            wouldAttributeTo=attribution['SourceGate'] if attribution else None))
    return result


def registration_counts(rows):
    required = sum(row['required'] for row in rows)
    inventory = dict(rows=len(rows), required=required, advisory=len(rows) - required)
    counts = {key: dict(Pass=0, Fail=0, NotRun=inventory[field]) for key, field in
              (('allRows', 'rows'), ('requiredRows', 'required'), ('advisoryRows', 'advisory'))}
    return inventory, counts


def create_baseline(seed_path, source_snapshot, environment_refs, history_ref):
    """Register the current gated-input projection for current inputs, with no inherited results."""
    seed_path, source_snapshot = repo_path(seed_path), repo_path(source_snapshot)
    seed, snapshot = load(seed_path), load(source_snapshot)
    source_snapshot_matches(snapshot)
    compatibility, groups = registry_compatibility(seed)
    assert set(environment_refs) == {'plan', 'retirement'}
    for reference in environment_refs.values():
        bound_reference(reference)
    history_path = bound_reference(history_ref)
    history = dict(history_ref, head=load(history_path)['head'])
    rows = []
    for row in registered_fields(seed):
        row.update(status='NotRun', execution=None, previousAttempts=[], certification='UNVERIFIED',
                   fullGateExecution=False, matchingFinalGuiLock=None, linuxContainerExecution=False,
                   reason='No execution registered for this batch source snapshot')
        rows.append(row)
    inventory, counts = registration_counts(rows)
    locks = {name: snapshot['sources'][name] for name in ('Cargo.lock',)}
    source_snapshot_matches(snapshot)
    coordinator = quality_coordinator()
    # The snapshot projection belongs to the tree it was captured in (fixture or checkout),
    # not to the tool script's own ROOT.
    snapshot_root = source_snapshot.parents[2]
    gated = coordinator['gated_snapshot'](snapshot_root)
    gated_inputs = [dict(path=name, sha256=digest) for name, digest in sorted(gated['sources'].items())]
    pin = coordinator['toolchain_pin'](dict(embodiedPython=local_python_version()))
    return dict(schemaVersion=1, kind=BASELINE_KIND, head=snapshot['head'],
        registeredUtc=dt.datetime.now(dt.timezone.utc).isoformat(),
        sourceSnapshot=dict(path=source_snapshot.relative_to(ROOT).as_posix(), sha256=sha(source_snapshot)),
        gatedInputs=gated_inputs, gatedFingerprint=gated['gatedFingerprint'],
        imageToolchainPin=pin,
        seed=dict(path=seed_path.relative_to(ROOT).as_posix(), sha256=sha(seed_path), head=seed['head']),
        history=history, executionEnvironment=copy.deepcopy(environment_refs), registryCompatibility=compatibility,
        registryExtraction=dict(sourceSha256={name: snapshot['sources'][name] for name in REGISTRY_SOURCES},
            method='Current plan projection with bound receipts; no inherited execution results.',
            selectedStage='all', strictGitState=True, **inventory, linuxGroups=groups),
        cargoLockSha256=locks['Cargo.lock'],
        counts=counts, rows=rows, formalAttempt=None,
        fullGateCompleted=False, releaseEligible=False, certification='UNVERIFIED')


def validate_new_baseline(baseline, bind):
    assert baseline['schemaVersion'] == 1 and baseline['kind'] == BASELINE_KIND
    seed_path = bound_reference(baseline['seed']); bind(seed_path)
    assert baseline['seed']['sha256'] == sha(seed_path)
    seed = load(seed_path)
    snapshot_path = bound_reference(baseline['sourceSnapshot']); bind(snapshot_path)
    snapshot = load(snapshot_path)
    source_snapshot_matches(snapshot)
    compatibility, groups = registry_compatibility(seed)
    coordinator = quality_coordinator()
    gated = coordinator['gated_snapshot'](snapshot_path.parents[2])
    assert gated['gatedFingerprint'] == baseline['gatedFingerprint'], 'gated input fingerprint differs from baseline'
    assert [dict(path=name, sha256=digest) for name, digest in sorted(gated['sources'].items())] == baseline['gatedInputs']
    assert baseline['cargoLockSha256'] == snapshot['sources']['Cargo.lock']
    assert coordinator['toolchain_pin'](dict(embodiedPython=local_python_version())) == baseline['imageToolchainPin'], \
        'image/toolchain pin differs from baseline'
    assert compatibility == baseline['registryCompatibility']
    assert groups == baseline['registryExtraction']['linuxGroups']
    assert baseline['registryExtraction']['sourceSha256'] == {
        name: snapshot['sources'][name] for name in REGISTRY_SOURCES}
    assert baseline['cargoLockSha256'] == snapshot['sources']['Cargo.lock']
    assert [{key: row[key] for key in REGISTRATION_FIELDS if key in row} for row in baseline['rows']] == registered_fields(seed)
    assert all(row['status'] == 'NotRun' and row['execution'] is None and row['previousAttempts'] == []
               for row in baseline['rows']), 'a new baseline cannot inherit execution evidence'
    inventory, counts = registration_counts(baseline['rows'])
    assert all(baseline['registryExtraction'][key] == value for key, value in inventory.items())
    assert baseline['counts'] == counts
    assert baseline['formalAttempt'] is None and baseline['fullGateCompleted'] is False
    assert baseline['releaseEligible'] is False and baseline['certification'] == 'UNVERIFIED'
    assert set(baseline['executionEnvironment']) == {'plan', 'retirement'}
    assert baseline['seed']['head'] == seed['head']
    assert load(bound_reference(baseline['history']))['head'] == baseline['history']['head']
    for reference in (*baseline['executionEnvironment'].values(), baseline['history']):
        bind(bound_reference(reference), reference['sha256'])
    return snapshot


def receipt_matches_baseline(contract, before, after, snapshot, baseline_sha):
    assert contract['baselineCoverageSha256'] == baseline_sha, 'receipt belongs to a different baseline'
    assert before == snapshot and after == snapshot, 'receipt source differs from registered batch snapshot'


def execution_matches_baseline(contract, baseline, prefix, bind):
    """Bind the spec and reconstruct all container inputs from the registered plan."""
    import runpy
    spec_path = OUT / (prefix + '.spec.json')
    bind(spec_path, contract['specSha256'])
    spec = load(spec_path)
    assert spec['registration'] == contract['registration'], 'receipt registration differs from spec'
    assert spec['command'] == contract['registration']['command'], 'receipt command differs from spec'
    plan_path = bound_reference(baseline['executionEnvironment']['plan'])
    runner = runpy.run_path(str(ROOT / 'scripts/mainline-run.py'), run_name='execution_contract_reader')
    expected = runner['execution_argv'](ROOT, OUT, prefix, load(plan_path), spec,
        contract['containerOwner'], new_baseline=True)
    if contract.get('cacheBudgetWaived') is True:
        expected = runner['add_cache_budget_waiver'](expected)
    assert contract['argv'] == expected, 'receipt container argv differs from registered execution inputs'


def discover_runtime_report(attempts, pending_contracts, override=None, latest_supervisor=None):
    """Use only the latest terminal outer's hash-bound publication, never an old run."""
    for path in pending_contracts:
        if load(path).get('registration', {}).get('name') == 'runtime-all-contracts':
            raise AssertionError('runtime-all command is not terminal; previous result is not current')
    runtime = [item for item in attempts if item[2]['registration']['name'] == 'runtime-all-contracts']
    latest = max(runtime, key=lambda item: (item[0], str(item[1])), default=None)
    if latest_supervisor is not None and supervisor_supersedes(latest_supervisor[1], latest_supervisor[0],
            ({**latest[2], 'finishedUtc': latest[2].get('finishedUtc', latest[0])} if latest else None),
            latest[1].name.removesuffix('-result.json') if latest else None):
        if override is not None:
            raise AssertionError('runtime report predates the latest supervised attempt')
        return None
    if not runtime:
        assert override is None, 'runtime report has no corresponding outer result'
        return None
    _, outer_path, outer = latest
    stdout = outer_path.with_name(outer_path.name.removesuffix('-result.json') + '.stdout')
    assert sha(stdout) == outer['stdoutSha256'], 'runtime stdout SHA differs'
    published = re.findall(r'^Targeted contract evidence: (.+)$', stdout.read_text(encoding='utf-8'), re.M)
    assert len(published) <= 1, 'runtime outer published multiple reports'
    report = host_path(published[0].strip()) / 'result.json' if published else None
    if report is not None:
        assert report.is_file(), f'published runtime report is missing: {report}'
    if override is not None:
        assert repo_path(override) == report, 'runtime report does not belong to latest outer result'
    return report


def utc_timestamp(value):
    if not isinstance(value, str):
        raise AssertionError('receipt timestamp is missing or invalid')
    try:
        parsed = dt.datetime.fromisoformat(value.replace('Z', '+00:00'))
    except ValueError as error:
        raise AssertionError('receipt timestamp is missing or invalid') from error
    if parsed.utcoffset() is None:
        raise AssertionError('receipt timestamp must include a timezone')
    return parsed.astimezone(dt.timezone.utc)


def supervisor_supersedes(supervisor, supervisor_prefix, attempt, attempt_prefix):
    if supervisor is None:
        return False
    if attempt is None or supervisor_prefix == attempt_prefix:
        return True
    return utc_timestamp(supervisor['finishedUtc']) > utc_timestamp(attempt['finishedUtc'])


def is_budget_waived(receipt):
    certification = receipt.get('certification')
    return (receipt.get('budgetWaived') is True
            or receipt.get('cacheBudgetWaived') is True
            or isinstance(certification, str)
            and 'unverified; cache budget waived' in certification.casefold())


def outcome(receipt, stable):
    if (receipt.get('result') != 'Pass' or receipt.get('exitCode') != 0
            or receipt.get('stopReason') or not stable):
        return 'Fail'
    if is_budget_waived(receipt):
        return 'Unverified'
    return 'Pass' if receipt.get('post', {}).get('withinBudget') is True else 'Fail'


def section_complete(section):
    return bool(section and section['RunningTests'] > 0 and section['ExecutedTests'] > 0
                and not section['MissingTests'] and section['SectionHeader'])


def input_matches(inputs, before):
    assert inputs['head'] == before['head'] and array(inputs['dirty']) == before['status'].splitlines()[1:]
    assert {str(host_path(item['Path']).relative_to(ROOT)).replace('\\', '/'): item['Hash'].lower()
            for item in inputs['locks']} == {name: before['sources'][name] for name in ('Cargo.lock',)}


def named_batch(report, name, before, *, require_completed=False, allow_incomplete=False):
    def incomplete(message):
        if allow_incomplete:
            return None
        raise AssertionError(message)

    if not isinstance(report, dict) or not (
            report.get('scope') == 'targeted' and report.get('name') == name
            and report.get('group') in (None, '')):
        return incomplete('named runtime wrapper registration differs')
    if report.get('inputStable') is not True or report.get('input') != report.get('finalInput'):
        return incomplete('named runtime wrapper input is incomplete or unstable')
    if require_completed and report.get('fullGroupCompleted') is not True:
        return incomplete('named runtime wrapper did not complete')
    try:
        input_matches(report['input'], before)
    except (AssertionError, KeyError, TypeError):
        return incomplete('named runtime wrapper inputs do not match the source snapshot')
    batches = report.get('results')
    if not isinstance(batches, list) or len(batches) != 1:
        return incomplete('named runtime wrapper batch is missing or duplicated')
    batch = batches[0]
    if not isinstance(batch, dict) or array(batch.get('Targets')) != [name]:
        return incomplete('named runtime wrapper target differs')
    result = batch.get('Result')
    if not isinstance(result, dict):
        return incomplete('named runtime wrapper result is missing')
    sections = result.get('Sections')
    if not isinstance(sections, list) or len(sections) != 1:
        return incomplete('named runtime wrapper section is missing')
    section = sections[0]
    complete = (type(result.get('Passed')) is bool and type(result.get('ExitCode')) is int
                and result.get('LogTruncated') is False and result.get('RunningTests', 0) > 0
                and result.get('ExecutedTests', 0) > 0 and section_complete(section))
    failed = (result.get('Passed') is False or result.get('ExitCode') != 0
              or bool(section and section.get('MissingTests')))
    if failed and complete and allow_incomplete:
        return batch
    if failed and not allow_incomplete:
        return incomplete('named runtime wrapper test evidence failed')
    if (result.get('Passed') is not True or result.get('ExitCode') != 0
            or not complete or not section_complete(section)):
        return incomplete('named runtime wrapper test evidence is incomplete')
    return batch


def named_wrapper_command(command, name, *, new_baseline):
    assert new_baseline, 'legacy pwsh launcher is retired; only the native gates launcher is bound'
    return command == ['uv', 'run', '--no-project', '--offline', '--no-python-downloads',
        '--managed-python', '--python', local_python_version(), 'python', '-B',
        'scripts/quality-native-gates.py', '--gate', 'runtime-contract', '--name', name]


def direct_cargo_proof(proof, name, command, before, receipt, outer_sha, contract=None, *, allow_incomplete=False):
    def incomplete(message):
        if allow_incomplete:
            return None
        raise AssertionError(message)

    if not isinstance(proof, dict):
        return incomplete('direct Cargo proof is missing')
    assert command[:2] == ['cargo', 'test']
    assert proof['schemaVersion'] == 1 and proof['name'] == name and proof['command'] == command
    assert proof['parser'] == 'scripts/quality-test-evidence.py:test_execution_evidence'
    assert proof['parserSha256'] == before['sources']['scripts/quality-test-evidence.py']
    assert proof['helperSha256'] == before['sources']['scripts/mainline-test-evidence.py']
    assert proof['outerResultSha256'] == outer_sha
    for stream in ('stdout', 'stderr'):
        assert proof[stream + 'Sha256'] == receipt[stream + 'Sha256']
    if name == 'test-workspace':
        assert contract is not None and contract['captureMode'] == proof['captureMode'] == 'merged-at-process'
        assert type(proof['passed']) is bool
        assert all(type(proof[key]) is int and proof[key] >= 0
                   for key in ('runningTests', 'executedTests', 'completeParentSummaries'))
        if proof['passed']:
            assert receipt['result'] == 'Pass' and receipt['exitCode'] == 0
    else:
        if type(proof.get('passed')) is not bool:
            return incomplete('direct Cargo proof has no execution outcome')
        if not proof['passed'] and not allow_incomplete:
            raise AssertionError('direct Cargo test proof failed')
    complete = all(type(proof.get(key)) is int and proof[key] > 0
                   for key in ('runningTests', 'executedTests', 'completeParentSummaries'))
    if proof['passed'] and not complete:
        return incomplete('direct Cargo proof has no complete test summary')
    if allow_incomplete and not complete:
        return None
    return proof


def workspace_registry():
    """Use the same catalog projection as the gate coordinator."""
    return {name: spec for name, spec in current_quality_plan()['attributions'].items()
            if spec['SourceGate'] == 'test-workspace'}


def workspace_attributions(proof, before, outer_sha, registry, expected_names, source_state):
    """Validate shared-parser results against the original same-run specifications."""
    assert source_state in ('Pass', 'Fail', 'Unverified')
    if proof is None:
        return {name: source_state if source_state in ('Fail', 'Unverified') else 'NotRun'
                for name in expected_names}
    assert proof['captureMode'] == 'merged-at-process'
    attribution = proof['workspaceAttribution']
    assert attribution['sourceGate'] == 'test-workspace' and attribution['runIdentity'] == outer_sha
    registry_source = attribution['registrySource']
    assert registry_source == 'scripts/quality-gates.json'
    assert attribution['registrySha256'] == before['sources'][registry_source]
    assert attribution['plannerSource'] == 'scripts/quality-plan.py'
    assert attribution['plannerSha256'] == before['sources']['scripts/quality-plan.py']
    assert attribution['logPath'] == proof['logPath'] and attribution['logSha256'] == proof['logSha256']
    assert proof['logSha256'] == proof['stdoutSha256'], 'workspace section log differs from captured execution'
    assert set(registry) == set(expected_names), 'workspace attribution registry differs from frozen coverage'
    rows = attribution['rows']
    assert len(rows) == len(registry) and {row['name'] for row in rows} == set(registry)
    states = {}
    for row in rows:
        spec, section = row['spec'], row['section']
        assert spec == registry[row['name']] and spec['SourceGate'] == 'test-workspace'
        state = 'NotRun'
        if source_state == 'Fail':
            state = 'Fail'
        elif source_state == 'Unverified':
            state = 'Unverified'
        elif section_complete(section):
            # These are New-AttributionGateResult's exact section/filter conditions.
            matches = section.get('FilterMatches')
            if (not spec['Filter'] and matches is None) or (type(matches) is int and matches > 0):
                state = 'Pass'
        states[row['name']] = state
    return states



def checked_batch(receipt, index, run_id, input_sha, actual_log_sha):
    assert receipt['runId'] == run_id and receipt['batchIndex'] == index
    assert receipt['scope'] == 'targeted-batch' and receipt['group'] == 'all'
    assert receipt['inputStable'] is None and receipt['fullGroupCompleted'] is False
    assert receipt['inputSha256'] == input_sha and receipt['batch']['Result']['LogSha256'] == actual_log_sha
    return receipt['batch']


def batch_names(binding, observed):
    assert set(binding['batchReceiptSha256']) == set(observed), 'root-bound completed receipt set differs'
    return sorted(binding['batchReceiptSha256'])


def compatible_batch(batch, expected):
    names, planned = array(batch['Targets']), array(expected['Contracts'])
    assert len(names) == len(set(names)) and len(planned) == len(set(planned))
    assert set(names) == set(planned)
    if batch['Command'] == expected['Command']:
        return

    def selector_tail(command):
        start = next((index for index, value in enumerate(command) if value in ('--bin', '--test')), len(command))
        tail = command[start:]
        assert tail and len(tail) % 2 == 0
        pairs = list(zip(tail[::2], tail[1::2]))
        assert all(flag in ('--bin', '--test') and value and not value.startswith('-') for flag, value in pairs)
        assert len(pairs) == len(set(pairs))
        return command[:start], Counter(pairs)

    assert selector_tail(batch['Command']) == selector_tail(expected['Command'])


def bound_directory(binding, before, after, identity):
    assert re.fullmatch(r'contracts-\d{8}-\d{9}-[0-9a-f]{32}', binding['runId'])
    assert set(after['directories']) - set(before['directories']) == {binding['runId']}
    assert binding['runId'] not in before['directories'] and identity['singleWrapper'] is True
    for field in ('containerId', 'wrapperPid', 'wrapperStartTicks'):
        assert identity[field] == binding[field], field
    assert re.fullmatch(r'[0-9a-f]{64}', binding['containerId']) and binding['wrapperPid'] > 0 and binding['wrapperStartTicks']


def overlay(by_name, name, execution):
    row = by_name[name]
    assert execution['actualCommand'] == row['registeredCommand'], name
    previous = row.setdefault('previousAttempts', [])
    if row.get('execution'):
        previous.append(copy.deepcopy(row['execution']))
    row.update(status=execution['status'], execution=execution,
               fullGateExecution=False, certification='UNVERIFIED',
               linuxContainerExecution=execution['platform'].startswith('Linux'),
               matchingFinalGuiLock=None,
               reason=execution.get('reason') or
                   'Latest independent execution; platforms and source snapshots differ across this inventory')


def _quality_command_tokens(value):
    """Return an argv-like sequence for a quality-report command field."""
    if isinstance(value, list):
        assert value and all(isinstance(item, str) and item for item in value), 'quality command contains an invalid token'
        return list(value)
    assert isinstance(value, str) and value, 'quality command must be argv or a non-empty string'
    tokens = shlex.split(value, posix=True)
    assert tokens, 'quality command must not be empty'
    return tokens


def _canonical_quality_command(value):
    """Compare the full registered argv while normalizing executable locations only."""
    tokens = _quality_command_tokens(value)
    if tokens:
        executable = Path(tokens[0]).name.lower()
        if executable in ('uv', 'uv.exe'):
            tokens[0] = '<uv>'
        elif re.fullmatch(r'python(?:3(?:\.[0-9]+)?)?(?:\.exe)?', executable):
            tokens[0] = '<python>'
        elif executable in ('npm', 'npm.cmd'):
            tokens[0] = 'npm'
    return tokens


def _quality_command_matches(observed, registered):
    """Match a report command without hiding launcher flags or Python pins."""
    actual = _quality_command_tokens(observed)
    expected = _quality_command_tokens(registered)
    if (len(expected) >= 3 and Path(expected[0]).name.lower() in ('uv', 'uv.exe')
            and expected[1] == 'run'):
        try:
            python_index = expected.index('python', 2)
        except ValueError:
            python_index = -1
        if python_index >= 0:
            if Path(actual[0]).name.lower() in ('uv', 'uv.exe'):
                return _canonical_quality_command(actual) == _canonical_quality_command(expected)
            # The coordinator may report the resolved interpreter directly. In that
            # case compare the full post-launcher argv to the registered suffix.
            return _canonical_quality_command(actual) == _canonical_quality_command(expected[python_index:])
    return _canonical_quality_command(actual) == _canonical_quality_command(expected)


def _exact_quality_rows(items, expected, field):
    """Require a complete, duplicate-free path keyed collection."""
    assert isinstance(items, list), f'{field} must be a list'
    names = [item.get('Path') for item in items if isinstance(item, dict)]
    assert len(items) == len(names) == len(set(names)), f'{field} contains duplicate or invalid rows'
    assert set(names) == set(expected), f'{field} does not match the registered lock set'
    return {item['Path']: item for item in items}


def quality_report_overlay(report_path, baseline, bind):
    """Validate a completed schema-2 report without mutating required progress.

    This is an explicit adapter for the Docker coordinator. Every current
    Linux all-plan gate identity must match before the frozen required rows
    can be overlaid. Outer wrappers retain their own report execution and
    logs; child contract outcomes never synthesize a wrapper result.
    """
    report_path = repo_path(report_path)
    report_sha = bind(report_path)
    report = load(report_path)
    assert report.get('schemaVersion') == 2 and report.get('completed') is True
    assert report.get('stage') == 'all', 'only a completed all-stage report may feed required progress'
    assert re.fullmatch(r'\d{8}-\d{9}-[0-9a-fA-F]{32}', str(report.get('runId', '')))
    assert report.get('status') in {'VERIFIED', 'FAILED', 'UNVERIFIED'}
    report_source_snapshot_bound = False

    options = report.get('options')
    assert isinstance(options, dict) and options.get('inContainer') is True
    assert options.get('uvVersionMatches') is True
    uv = report.get('toolchain', {}).get('uv', {})
    assert uv.get('ExitCode') == 0 and quality_coordinator()['uv_version_matches'](str(uv.get('Output', '')))

    repository = report.get('repository')
    assert isinstance(repository, dict)
    assert repository.get('root') == '/repo' and repository.get('invocationRoot') == '/repo'
    assert type(repository.get('stable')) is bool
    assert repository.get('commitStable') is True
    assert repository.get('lockfilesStable') is True
    assert repository.get('rootIdentityStable') is True
    assert repository.get('gateStatesStable') is True
    for probe_name in ('rootProbe', 'commitProbe', 'dirtyProbe', 'finalCommitProbe', 'finalDirtyProbe'):
        assert repository.get(probe_name, {}).get('ExitCode') == 0, probe_name

    # P0 bound triple: gated-input fingerprint + lockfile hash + image/toolchain pin.
    # HEAD equality and full-tree dirty counts are metadata only and are no longer asserted.
    assert repository.get('gatedFingerprint') == baseline['gatedFingerprint'], \
        'report gated fingerprint differs from baseline'
    assert repository.get('lockfileHash') == baseline['cargoLockSha256'], \
        'report lockfile hash differs from baseline'
    assert repository.get('imageToolchainPin') == baseline['imageToolchainPin'], \
        'report image/toolchain pin differs from baseline'
    assert not repository.get('gatedDirtyPaths'), 'gated input dirty: refusing to carry evidence'

    # Full-tree snapshot retained as an audit reference only; HEAD/status/index are not binding.
    source_snapshot = baseline.get('sourceSnapshot')
    if source_snapshot:
        snapshot_path = bound_reference(source_snapshot)
        bind(snapshot_path, source_snapshot['sha256'])
        snapshot = load(snapshot_path)
        declared_snapshot = (repository.get('sourceSnapshotSha256') or report.get('sourceSnapshotSha256'))
        if declared_snapshot is not None:
            assert declared_snapshot == sha(snapshot_path)
        snapshot_content_sha = hashlib.sha256(json.dumps(
            snapshot, sort_keys=True, separators=(',', ':')).encode('utf-8')).hexdigest()
        report_source_snapshot_bound = (
            repository.get('sourceSnapshotContentSha256') == snapshot_content_sha and
            repository.get('finalSourceSnapshotContentSha256') == snapshot_content_sha and
            repository.get('sourceSnapshotStable') is True)

    expected_locks = {
        'Cargo.lock': baseline.get('cargoLockSha256'),
    }
    assert all(isinstance(name, str) and isinstance(value, str) and value
               for name, value in expected_locks.items()), 'baseline lock hashes are incomplete'
    for field in ('lockfiles', 'finalLockfiles'):
        values = _exact_quality_rows(report.get(field), expected_locks, field)
        for name, expected in expected_locks.items():
            assert expected and values[name].get('Status') == 'Present'
            assert values[name].get('Sha256') == expected, f'{field} differs: {name}'
    comparisons = report.get('lockfileComparisons', [])
    _exact_quality_rows(comparisons, expected_locks, 'lockfileComparisons')
    assert all(item.get('Stable') is True for item in comparisons), 'lockfile comparison is not stable'

    paths = report.get('paths', {})
    declared_report = paths.get('reportJsonPath')
    assert all(isinstance(paths.get(name), str) and paths[name].startswith('/repo/')
               for name in ('reportDir', 'reportJsonPath', 'logDir'))
    assert declared_report and host_path(declared_report).resolve() == report_path.resolve()
    log_root = host_path(paths['logDir'])
    run_log_root = log_root / report['runId']
    assert run_log_root.is_dir() and run_log_root.is_relative_to(ROOT)

    plan = current_quality_plan('all', 'linux')
    planned_steps = plan.get('steps')
    assert isinstance(planned_steps, list) and planned_steps
    planned_names = [step.get('Name') for step in planned_steps if isinstance(step, dict)]
    assert len(planned_steps) == len(planned_names) == len(set(planned_names)), \
        'current Linux all plan contains duplicate or invalid gate rows'
    planned_by_name = {step['Name']: step for step in planned_steps}
    baseline_by_name = {row['name']: row for row in baseline['rows']}
    assert len(baseline_by_name) == len(baseline['rows']), 'required baseline contains duplicate gate rows'
    assert set(baseline_by_name) <= set(planned_by_name), \
        'required baseline contains gates absent from the current Linux all plan'
    for name, registered in baseline_by_name.items():
        planned = planned_by_name[name]
        assert planned['Stage'] == registered['stage']
        assert planned['Category'] == registered['category']
        assert planned['Required'] is registered['required']
        assert planned.get('RequireTestExecution') is registered.get('registeredRequiresTestExecution', False)
        assert _quality_command_matches(planned['Command'], registered['registeredCommand']), \
            f'current Linux all plan differs from the required baseline: {name}'

    gates = report.get('gates')
    assert isinstance(gates, list) and all(isinstance(row, dict) and row.get('Name') for row in gates)
    names = [row['Name'] for row in gates]
    assert len(names) == len(set(names)), 'quality report contains duplicate gate names'
    by_name = {row['Name']: row for row in gates}
    assert set(by_name) == set(planned_by_name), \
        'quality report gate set differs from the current Linux all plan'
    assert names == planned_names, 'quality report gate order differs from the current Linux all plan'
    for name, planned in planned_by_name.items():
        observed = by_name[name]
        assert observed.get('Stage') == planned['Stage'], f'quality report stage differs: {name}'
        assert observed.get('Category') == planned['Category'], f'quality report category differs: {name}'
        assert observed.get('Required') is planned['Required'], f'quality report required flag differs: {name}'
        assert _quality_command_matches(observed.get('Command'), planned['Command']), \
            f'quality report command differs from current Linux all plan: {name}'
    matched, diagnostics = {}, []
    budget_waived = report.get('options', {}).get('allowCacheOverBudget') is True
    source_binding_complete = bool(baseline.get('gatedFingerprint') and source_snapshot)
    diagnostics.extend(dict(name=name, reason='Current Linux all-plan gate is outside the frozen required baseline')
                       for name in sorted(set(planned_by_name) - set(baseline_by_name)))
    for name, expected in baseline_by_name.items():
        observed = by_name.get(name)
        assert observed is not None
        status = observed.get('Status')
        assert status in {'Pass', 'Fail', 'NotRun', 'Unverified'}
        if status == 'NotRun':
            matched[name] = dict(status='NotRun', exitCode=None, actualCommand=expected['registeredCommand'],
                                  observedCommand=observed.get('Command'), evidence=str(report_path.relative_to(ROOT)),
                                  platform='Linux unified candidate container', sourceGate='quality-check.py',
                                  sourceStable=True, qualityReportSha256=report_sha, qualityRunId=report['runId'])
            continue
        log_value, log_sha = observed.get('LogPath'), observed.get('LogSha256')
        assert log_value and re.fullmatch(r'[0-9a-fA-F]{64}', str(log_sha or ''))
        log_path = host_path(log_value)
        assert log_path.is_file() and log_path.is_relative_to(run_log_root)
        bind(log_path, log_sha)
        post = observed.get('postRepository') or {}
        post_locks = post.get('lockfiles')
        post_lock_map = None
        try:
            post_lock_map = _exact_quality_rows(post_locks, expected_locks, 'postRepository.lockfiles')
        except (AssertionError, TypeError):
            post_lock_map = None
        source_stable = bool(
            source_binding_complete and report_source_snapshot_bound and
            repository.get('stable') is True and
            repository.get('gatedFingerprintStable') is True and
            repository.get('gateStatesStable') is True and
            repository.get('lockfilesStable') is True and
            repository.get('rootIdentityStable') is True and
            not repository.get('gatedDirtyPaths') and
            post.get('stable') is True and
            post.get('root') == repository['root'] and
            post_lock_map is not None and
            post_lock_map == _exact_quality_rows(report['finalLockfiles'], expected_locks, 'finalLockfiles'))
        effective = status
        if status == 'Pass' and (not source_stable or observed.get('LogTruncated') is True or observed.get('ExitCode') != 0):
            effective = 'Unverified'
        if budget_waived and effective == 'Pass':
            effective = 'Unverified'
        matched[name] = dict(status=effective, exitCode=observed.get('ExitCode'),
                              actualCommand=expected['registeredCommand'], observedCommand=observed.get('Command'),
                              evidence=str(report_path.relative_to(ROOT)),
                              platform='Linux unified candidate container', sourceGate='quality-check.py',
                              sourceStable=source_stable, sourceBefore=None, sourceAfter=None,
                              log=str(log_path.relative_to(ROOT)), logSha256=log_sha,
                              qualityReportSha256=report_sha, qualityRunId=report['runId'],
                              budgetWaived=budget_waived)
    return dict(report=report, reportSha256=report_sha, runId=report['runId'], budgetWaived=budget_waived,
                rows=matched, diagnostics=diagnostics)


def collect_progress(args):
    global OUT
    OUT = repo_path(args.evidence_dir)
    BASE = repo_path(args.baseline)
    BASE_SHA = args.baseline_sha256
    quality_report = getattr(args, 'quality_report', None)
    assert not (args.runtime_report and args.runtime_batch_dir)
    assert not (quality_report and (args.runtime_report or args.runtime_batch_dir)), \
        'quality-report cannot be combined with the legacy runtime report inputs'
    assert bool(args.runtime_batch_dir) == bool(args.run_binding), 'partial batches require an exact root binding'
    assert sha(BASE) == BASE_SHA, 'frozen baseline coverage changed'
    original = load(BASE)
    rows = copy.deepcopy(original['rows'])
    by_name = {row['name']: row for row in rows}
    assert len(rows) == len(by_name)
    evidence, excluded, pending = {}, [], []
    new_baseline = original.get('kind') == BASELINE_KIND

    def bind(path, expected=None):
        observed = sha(path)
        assert expected is None or observed == expected, f'evidence SHA differs: {path}'
        evidence[str(path.relative_to(ROOT)).replace('\\', '/')] = observed
        return observed

    assert new_baseline, 'legacy board registrations are retired; seed-reprojection requires a current baseline'
    snapshot = validate_new_baseline(original, bind)
    plan = dict(metadataExtraction=dict(linuxGroups=original['registryExtraction']['linuxGroups']))
    fixture = dict(sourceSha256=snapshot['sources'])

    # A diagnostic registration or a modified argv cannot replace a registered gate.
    attempts = []
    for path in sorted(OUT.glob('*-result.json')):
        receipt = load(path)
        registration = receipt.get('registration', {})
        name = registration.get('name')
        if name not in by_name or registration.get('command') != by_name[name]['registeredCommand']:
            excluded.append(dict(path=path.name, reason='No exact registered name/command match'))
            continue
        if new_baseline:
            contract = load(OUT / (path.name.removesuffix('-result.json') + '-contract.json'))
            assert contract['baselineCoverageSha256'] == BASE_SHA, 'receipt belongs to a different baseline'
        attempts.append((receipt['finishedUtc'], path, receipt))
    pending_contracts = [path for path in sorted(OUT.glob('*-contract.json'))
                         if not path.with_name(path.name.removesuffix('-contract.json') + '-result.json').exists()]
    supervisors = {}
    latest_supervisors = {}
    for path in sorted(OUT.glob('*-supervisor.json')):
        receipt = load(path)
        bind(path)
        prefix = path.name.removesuffix('-supervisor.json')
        registration = receipt.get('registration', {})
        gate = registration.get('name')
        if gate in by_name and registration.get('command') == by_name[gate]['registeredCommand']:
            supervisors[prefix] = receipt
            utc_timestamp(receipt.get('finishedUtc'))
            previous = latest_supervisors.get(gate)
            if previous is None or utc_timestamp(receipt['finishedUtc']) > utc_timestamp(previous[1]['finishedUtc']):
                latest_supervisors[gate] = (prefix, receipt)
        cleanup = receipt.get('containerCleanup', {}).get('cleanup', {})
        container_state = 'confirmed' if cleanup.get('containerStopped') is True else 'unconfirmed'
        pending.append(f'{path.name}: {receipt.get("trigger", "unknown")}; '
                       f'runnerTerminated={receipt.get("runnerTerminated") is True}; containerStop={container_state}')
    if not args.runtime_batch_dir and quality_report is None:
        discovery_pending = [path for path in pending_contracts
                             if path.name.removesuffix('-contract.json') not in supervisors]
        args.runtime_report = discover_runtime_report(attempts, discovery_pending, args.runtime_report,
            latest_supervisors.get('runtime-all-contracts'))
    for _, path, receipt in sorted(attempts):
        prefix = path.name.removesuffix('-result.json')
        contract_path = OUT / (prefix + '-contract.json')
        before_path = OUT / (prefix + '-source-before.json')
        after_path = OUT / (prefix + '-source-after.json')
        contract, before, after = load(contract_path), load(before_path), load(after_path)
        name = receipt['registration']['name']
        command = by_name[name]['registeredCommand']
        assert contract['registration']['command'] == command and contract['argv'][-len(command):] == command
        assert receipt['registeredCommandActuallyStarted'] is True
        bind(path); bind(contract_path); bind(before_path, contract['sourceBeforeSha256']); bind(after_path)
        for stream in ('stdout', 'stderr'):
            bind(OUT / (prefix + '.' + stream), receipt[stream + 'Sha256'])
        stable = receipt['sourceStable'] is True and before == after
        if new_baseline:
            receipt_matches_baseline(contract, before, after, snapshot, BASE_SHA)
            execution_matches_baseline(contract, original, prefix, bind)
        state = outcome(receipt, stable)
        receipt_outcome = state
        named_proof = cargo_proof = None
        if name != 'runtime-all-contracts' and by_name[name].get('registeredRequiresTestExecution'):
            state = 'Unverified' if receipt_outcome == 'Unverified' else 'Fail'
            if receipt_outcome in ('Pass', 'Unverified') and named_wrapper_command(command, name, new_baseline=new_baseline):
                wrapper = 'scripts/quality-native-gates.py'
                assert before['sources'][wrapper] == fixture['sourceSha256'][wrapper]
                lines = (OUT / (prefix + '.stdout')).read_text(encoding='utf-8').splitlines()
                published = [line.split('Targeted contract evidence: ', 1)[1].strip()
                             for line in lines if 'Targeted contract evidence: ' in line]
                if len(published) == 1:
                    report_path = host_path(published[0]) / 'result.json'
                    if report_path.exists():
                        report = load(report_path); bind(report_path)
                        batch = named_batch(report, name, before, require_completed=new_baseline,
                                            allow_incomplete=receipt_outcome == 'Unverified')
                        if batch is not None:
                            result = batch['Result']
                            log = host_path(result['LogPath']); assert log.parent == report_path.parent
                            bind(log, result['LogSha256'])
                            state = 'Fail' if result['Passed'] is False or result['ExitCode'] != 0 else receipt_outcome
                            named_proof = dict(report=str(report_path.relative_to(ROOT)), batch=batch,
                                               reportSha256=sha(report_path))
            elif command[:2] == ['cargo', 'test'] and (receipt_outcome in ('Pass', 'Unverified') or
                    (name == 'test-workspace' and stable and not receipt.get('stopReason')
                     and receipt['post']['withinBudget'] is True)):
                proof_path = OUT / (prefix + '-test-evidence.json')
                if proof_path.exists():
                    bind(proof_path)
                    if receipt_outcome == 'Unverified':
                        try:
                            proof = direct_cargo_proof(load(proof_path), name, command, before, receipt,
                                                       sha(path), contract, allow_incomplete=True)
                        except (json.JSONDecodeError, KeyError, TypeError, ValueError):
                            proof = None
                    else:
                        proof = direct_cargo_proof(load(proof_path), name, command, before, receipt,
                                                   sha(path), contract)
                    if proof is not None:
                        state = ('Fail' if proof['passed'] is False else receipt_outcome)
                        cargo_proof = dict(report=str(proof_path.relative_to(ROOT)),
                                           reportSha256=sha(proof_path), testEvidence=proof)
        if name == 'runtime-all-contracts' and state == 'Pass' and not args.runtime_report:
            state = 'Unverified'
        supervisor_entry = latest_supervisors.get(name)
        supervisor = supervisor_entry[1] if supervisor_entry is not None else None
        supervisor_prefix = supervisor_entry[0] if supervisor_entry is not None else None
        if supervisor_supersedes(supervisor, supervisor_prefix, receipt, prefix) and state != 'Fail':
            state = 'Unverified'
        certification = receipt.get('certification')
        budget_waived = is_budget_waived(receipt)
        overlay(by_name, name, dict(status=state, recordedResult=receipt['result'], exitCode=receipt['exitCode'],
            actualCommand=command, evidence=str(path.relative_to(ROOT)), platform='Linux unified candidate container',
            seconds=receipt['seconds'], finishedUtc=receipt['finishedUtc'], stopReason=receipt.get('stopReason'),
            failureClass='ExecutionInfrastructureStopped' if receipt.get('stopReason') else None,
            sourceStable=stable, sourceBefore=str(before_path.relative_to(ROOT)),
            sourceAfter=str(after_path.relative_to(ROOT)), sourceBeforeSha256=sha(before_path),
            sourceAfterSha256=sha(after_path), postBudget=receipt['post'],
            budgetWaived=budget_waived, receiptCertification=certification,
            reason=('Command execution passed, but an explicit cache-budget waiver prevents qualification.'
                    if state == 'Unverified' and budget_waived else None),
            namedWrapperProof=named_proof,
            directCargoProof=cargo_proof,
            stdout=str((OUT / (prefix + '.stdout')).relative_to(ROOT)),
            stderr=str((OUT / (prefix + '.stderr')).relative_to(ROOT)),
        ))
        if name == 'test-workspace':
            expected_names = {row['name'] for row in rows if row.get('wouldAttributeTo') == 'test-workspace'}
            # Every newer source invalidates old references, even if its proof is absent.
            states = workspace_attributions(None, before, sha(path), None, expected_names, state)
            items, attribution_path = {}, path
            log_path = OUT / (prefix + '.stdout')
            if cargo_proof and 'workspaceAttribution' in proof:
                assert host_path(proof['logPath']) == log_path, 'workspace proof must use its real merged stdout'
                assert proof['logSha256'] == receipt['stdoutSha256']
                bind(log_path, proof['logSha256'])
                registry_source = proof['workspaceAttribution']['registrySource']
                assert registry_source == 'scripts/quality-gates.json'
                bind(ROOT / registry_source, before['sources'][registry_source])
                bind(ROOT / 'scripts/quality-plan.py', before['sources']['scripts/quality-plan.py'])
                states = workspace_attributions(proof, before, sha(path), workspace_registry(), expected_names, state)
                items = {item['name']: item for item in proof['workspaceAttribution']['rows']}
                attribution_path = proof_path
            for target in sorted(expected_names):
                item = items.get(target, {})
                overlay(by_name, target, dict(status=states[target], exitCode=receipt['exitCode'],
                    actualCommand=by_name[target]['registeredCommand'], evidence=str(attribution_path.relative_to(ROOT)),
                    platform='Linux unified candidate container', sourceGate='test-workspace',
                    attribution=('Original workspace same-run section specification; own command not re-executed'
                                 if items else 'Latest workspace source has no bound section proof; old references invalidated'),
                    actualBatchCommand=command, sourceExecution=str(path.relative_to(ROOT)),
                    sourceExecutionSha256=sha(path), sourceStable=stable,
                    sourceBefore=str(before_path.relative_to(ROOT)), sourceAfter=str(after_path.relative_to(ROOT)),
                    spec=item.get('spec'), section=item.get('section'), log=str(log_path.relative_to(ROOT)),
                    logSha256=receipt['stdoutSha256'], finishedUtc=receipt['finishedUtc']))
    supervised = set(supervisors)
    pending.extend(sorted(path.name for path in pending_contracts
                          if path.name.removesuffix('-contract.json') not in supervised))

    if args.runtime_report or args.runtime_batch_dir:
        runtime = by_name['runtime-all-contracts']['execution']
        runtime_unverified = runtime['status'] == 'Unverified'
        assert runtime['actualCommand'] == by_name['runtime-all-contracts']['registeredCommand']
        expected_batches = next(g for g in plan['metadataExtraction']['linuxGroups'] if g['Group'] == 'all')['Commands']
        outer = load(ROOT / runtime['evidence'])
        before = load(ROOT / runtime['sourceBefore'])
        observed_stdout = (ROOT / runtime['stdout']).read_text(encoding='utf-8')
        if args.runtime_report:
            report_path = args.runtime_report.resolve(); report = load(report_path); bind(report_path)
            published = [line.split('Targeted contract evidence: ', 1)[1].strip()
                         for line in observed_stdout.splitlines() if 'Targeted contract evidence: ' in line]
            assert any(host_path(value) / 'result.json' == report_path for value in published), 'wrapper report not bound to stdout'
            if not isinstance(report, dict):
                if not runtime_unverified:
                    raise AssertionError('runtime wrapper report is malformed')
                report = {}
            raw_batches = report.get('results')
            batches = list(enumerate(raw_batches)) if isinstance(raw_batches, list) else []
            report_complete = len(batches) == len(expected_batches) and report.get('group') == 'all'
            if not report_complete and not runtime_unverified:
                raise AssertionError('runtime wrapper report is incomplete')
            report_input = report.get('input')
            stable = (runtime.get('sourceStable') is True and report.get('inputStable') is True
                      and report_input == report.get('finalInput') and isinstance(report_input, dict)
                      and report.get('group') == 'all')
        else:
            directory = args.runtime_batch_dir.resolve(); binding_path = args.run_binding.resolve()
            binding = load(binding_path); bind(binding_path)
            assert binding['schemaVersion'] == 1 and host_path(binding['directory']).resolve() == directory
            assert directory.parent == ROOT / '.tmp/quality' and directory.name == binding['runId']
            assert host_path(binding['outerResult']) == ROOT / runtime['evidence']
            bind(ROOT / runtime['evidence'], binding['outerResultSha256'])
            bind(OUT / (Path(runtime['evidence']).name.removesuffix('-result.json') + '-contract.json'), binding['outerContractSha256'])
            observations = []
            for field in ('directoriesBefore', 'directoriesAfter', 'processEvidence'):
                path = host_path(binding[field]['path']); bind(path, binding[field]['sha256']); observations.append(load(path))
            bound_directory(binding, *observations)
            stable = runtime.get('sourceStable') is True
            assert stable and (runtime['postBudget']['withinBudget'] is True or runtime_unverified)
            input_path = directory / 'input.json'; bind(input_path, binding['inputSha256']); inputs = load(input_path)
            input_matches(inputs, before)
            run_time = dt.datetime.strptime(binding['runId'][10:28], '%Y%m%d-%H%M%S%f').replace(tzinfo=dt.timezone.utc)
            start, finish = (dt.datetime.fromisoformat(outer[key]) for key in ('startedUtc', 'finishedUtc'))
            assert start - dt.timedelta(milliseconds=1) <= run_time <= finish
            batches = []
            for name in batch_names(binding, [p.name for p in directory.glob('batch-*.json')]):
                assert re.fullmatch(r'batch-\d{4}\.json', name)
                path = directory / name; bind(path, binding['batchReceiptSha256'][name]); receipt = load(path); index = int(name[6:10])
                assert 0 <= index < len(expected_batches) and host_path(receipt['inputPath']) == input_path
                result = receipt['batch']['Result']; log = host_path(result['LogPath'])
                assert log.parent == directory
                assert start <= dt.datetime.fromisoformat(result['StartedUtc']) <= dt.datetime.fromisoformat(result['CompletedUtc']) <= finish
                batches.append((index, checked_batch(receipt, index, binding['runId'], binding['inputSha256'], sha(log))))
            report_path = binding_path
            runtime['partialBatchBinding'] = str(binding_path.relative_to(ROOT))
        covered = set()
        console = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', observed_stdout + (ROOT / runtime['stderr']).read_text(encoding='utf-8'))
        for index, batch in batches:
            if index >= len(expected_batches):
                if runtime_unverified:
                    continue
                raise AssertionError('runtime wrapper has an unregistered batch')
            expected = expected_batches[index]
            names = array(batch['Targets']); sections = array(batch['Result']['Sections']); result = batch['Result']
            try:
                compatible_batch(batch, expected)
            except (AssertionError, KeyError, TypeError):
                if runtime_unverified:
                    continue
                raise
            assert len(names) == len(sections) and not (covered & set(names)); covered.update(names)
            log = host_path(result['LogPath']); bind(log, result['LogSha256'])
            batch_ok = (stable and (bool(args.runtime_batch_dir) or not runtime.get('stopReason')) and runtime['postBudget']['withinBudget'] is True
                        and result['Passed'] is True and result['ExitCode'] == 0
                        and result['LogTruncated'] is False and result['RunningTests'] > 0 and result['ExecutedTests'] > 0)
            for name, section in zip(names, sections):
                if args.runtime_batch_dir and section:
                    assert section['SectionHeader'] in console, 'section not observed in this outer execution'
                batch_evidence_complete = (result.get('LogTruncated') is False
                    and result.get('RunningTests', 0) > 0 and result.get('ExecutedTests', 0) > 0
                    and len(names) == len(sections) and section_complete(section))
                batch_failed = (result.get('Passed') is False or result.get('ExitCode') != 0
                                or bool(section and section.get('MissingTests')))
                row_status = ('Fail' if stable and batch_failed and batch_evidence_complete else 'Unverified'
                              if runtime_unverified else 'Pass' if batch_ok and section_complete(section) else 'Fail')
                execution = dict(status=row_status,
                    exitCode=result['ExitCode'], actualCommand=by_name[name]['registeredCommand'],
                    evidence=str(report_path.relative_to(ROOT)), platform='Linux unified candidate container',
                    attribution='Independent same-wrapper batch/section evidence; not an official full-gate attribution',
                    actualBatchCommand=batch['Command'], batchIndex=index, section=section, sourceStable=stable,
                    sourceBefore=runtime['sourceBefore'], sourceAfter=runtime['sourceAfter'],
                    log=str(log.relative_to(ROOT)), logSha256=result['LogSha256'],
                    finishedUtc=runtime['finishedUtc'])
                overlay(by_name, name, execution)
        if args.runtime_report:
            expected_names = {name for item in expected_batches for name in item['Contracts']}
            if runtime_unverified:
                for name in sorted(expected_names - covered):
                    overlay(by_name, name, dict(status='Unverified', exitCode=runtime['exitCode'],
                        actualCommand=by_name[name]['registeredCommand'],
                        evidence=str(report_path.relative_to(ROOT)), platform='Linux unified candidate container',
                        attribution='Runtime wrapper report is incomplete under an explicit cache-budget waiver',
                        sourceGate='runtime-all-contracts', sourceStable=stable,
                        sourceBefore=runtime['sourceBefore'], sourceAfter=runtime['sourceAfter']))
            else:
                assert len(covered) == len(expected_names)
        if runtime['status'] == 'Pass':
            assert stable and all(by_name[n]['status'] == 'Pass' for n in covered), 'wrapper success contradicts test proof'
        if args.runtime_report:
            runtime['wrapperReport'] = str(report_path.relative_to(ROOT))
    elif by_name['runtime-all-contracts']['status'] == 'Unverified':
        runtime = by_name['runtime-all-contracts']['execution']
        expected_names = {name for group in plan['metadataExtraction']['linuxGroups'] if group['Group'] == 'all'
                          for batch in group['Commands'] for name in batch['Contracts']}
        for name in sorted(expected_names):
            overlay(by_name, name, dict(status='Unverified', exitCode=runtime['exitCode'],
                actualCommand=by_name[name]['registeredCommand'], evidence=runtime['evidence'],
                platform='Linux unified candidate container',
                attribution='Runtime wrapper evidence is missing under an explicit cache-budget waiver',
                sourceGate='runtime-all-contracts', sourceStable=runtime.get('sourceStable'),
                sourceBefore=runtime.get('sourceBefore'), sourceAfter=runtime.get('sourceAfter'),
                budgetWaived=runtime.get('budgetWaived') is True,
                reason='The command ran, but missing wrapper evidence and the cache-budget waiver leave this row Unverified.'))

    quality_import = None
    if quality_report is not None:
        quality_import = quality_report_overlay(quality_report, original, bind)
        for name, execution in quality_import['rows'].items():
            overlay(by_name, name, execution)

    required = Counter(row['status'] for row in rows if row['required'])
    assert sum(required.values()) == original['registryExtraction']['required']
    assert set(required) <= {'Pass', 'Fail', 'Unverified', 'NotRun'}
    registry = {name: sha(ROOT / name) for name in original['registryExtraction']['sourceSha256']}
    def counts(selected):
        actual = Counter(row['status'] for row in selected)
        result = {state: actual[state] for state in ('Pass', 'Fail', 'NotRun')}
        if actual['Unverified']:
            result['Unverified'] = actual['Unverified']
        return result
    source_times = [item[0] for item in attempts]
    if quality_import:
        source_times.append(quality_import['report'].get('completedUtc') or quality_import['report'].get('generatedUtc'))
    output = dict(task='required-progress', sourceUpdatedUtc=max(source_times) if source_times else None,
        scope='Mixed independent latest executions; not current same-input full-gate evidence',
        certification='UNVERIFIED', fullGateCompleted=False, releaseEligible=False,
        head=original['head'], baselineCoveragePath=str(BASE.relative_to(ROOT)),
        baselineCoverageSha256=BASE_SHA, inheritedEvidenceRevalidated=False,
        baselineCounts=original['counts'], baselineRegistrySources=original['registryExtraction']['sourceSha256'],
        currentRegistrySources=registry,
        currentLockSha256={name: sha(ROOT / name) for name in ('Cargo.lock',)},
        counts=dict(allRows=counts(rows), requiredRows=counts([r for r in rows if r['required']]),
                    advisoryRows=counts([r for r in rows if not r['required']])),
        formalAttempt=original['formalAttempt'], rows=rows, verifiedNewEvidenceSha256=evidence,
        excludedDiagnostics=excluded + (quality_import['diagnostics'] if quality_import else []),
        unfinishedReceipts=pending,
        qualityReport=(dict(path=str(repo_path(quality_report).relative_to(ROOT)),
                            sha256=quality_import['reportSha256'], runId=quality_import['runId'],
                            budgetWaived=quality_import['budgetWaived']) if quality_import else None),
        notes=['Inherited independent evidence retains its original platform and source limitations.',
               'Sampler stops are execution-infrastructure failures; previous attempts remain retained.',
               'New test Pass requires complete wrapper/batch/section evidence or bound direct Cargo parser proof; diagnostics are never required Pass.'])
    if new_baseline:
        output.update(kind='mainline-progress', schemaVersion=1, sourceSnapshot=original['sourceSnapshot'],
            history=original['history'], executionEnvironment=original['executionEnvironment'],
            notes=['Only this new batch directory and its exact registered source snapshot contribute results.',
                   'Historical board and coverage references do not contribute Pass or previous attempts.',
                   'Independent execution evidence does not certify complete or clean full-gate verification.'])
    return output



def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence-dir', required=True, type=Path)
    parser.add_argument('--baseline', required=True, type=Path)
    parser.add_argument('--baseline-sha256', required=True)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--runtime-report', type=Path)
    parser.add_argument('--runtime-batch-dir', type=Path)
    parser.add_argument('--run-binding', type=Path)
    parser.add_argument('--quality-report', type=Path)
    args = parser.parse_args(argv)
    assert load(repo_path(args.baseline)).get('kind') == BASELINE_KIND, 'baseline must be the current seed-projected baseline'
    destination = repo_path(args.output)
    for field in ('runtime_report', 'runtime_batch_dir', 'run_binding', 'quality_report'):
        value = getattr(args, field)
        if value is not None:
            setattr(args, field, repo_path(value))
    output = collect_progress(args)
    payload = (json.dumps(output, ensure_ascii=False, indent=2) + '\n').encode('utf-8')
    if not destination.exists() or destination.read_bytes() != payload:
        # Build and validate everything first; an interrupted write leaves the old inventory intact.
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(dir=destination.parent, prefix=destination.name + '.',
                                             suffix='.pending', delete=False) as stream:
                temporary = Path(stream.name)
                stream.write(payload)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, destination)
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)
    print(json.dumps(output['counts']))
    return output


if __name__ == '__main__':
    main()
