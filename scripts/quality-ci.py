"""CI-only artifact and test adapters; gate policy stays in the shared modules.

GitHub Actions owns scheduling, matrices, credentials and artifact transport.
This module supplies the same host-independent checks to Windows and Linux.
"""

import argparse
import datetime as dt
from functools import cache
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import time
import uuid


ROOT = Path(__file__).resolve().parents[1]
RUST_VERSION = '1.99.1'
NODE_VERSION = '24.14.0'
@cache
def load(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SBOM_VERSIONS = load('generate-release-compliance').TOOL_VERSIONS


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('x', encoding='utf-8', newline='\n') as stream:
        json.dump(value, stream, indent=2, ensure_ascii=False)
        stream.write('\n')


def append_actions(name, values):
    destination = os.environ.get(name)
    if destination:
        with Path(destination).open('a', encoding='utf-8', newline='\n') as stream:
            for key, value in values.items():
                require('\n' not in str(value) and '\r' not in str(value), 'multiline Actions value: ' + key)
                stream.write(f'{key}={value}\n')


def command(argv, *, cwd=ROOT, env=None, timeout=None, stderr=subprocess.STDOUT):
    """Resolve Node launchers natively; never pass an argv through a shell."""
    actual = load('quality-process').execution_command([str(value) for value in argv])
    return subprocess.run(actual, cwd=cwd, env=env, text=True, encoding='utf-8', errors='replace',
                          stdout=subprocess.PIPE, stderr=stderr, check=False, timeout=timeout)


def checked(argv, **options):
    result = command(argv, **options)
    require(result.returncode == 0, f'{argv[0]} failed ({result.returncode}): {result.stdout[-2000:]}')
    return result.stdout.strip()


def install(argv, cwd=ROOT):
    """Let Actions stream installer output instead of buffering a long build."""
    actual = load('quality-process').execution_command([str(value) for value in argv])
    result = subprocess.run(actual, cwd=cwd, check=False)
    require(result.returncode == 0, f'{argv[0]} installation failed ({result.returncode})')


def test_command(argv, framework, section_kind=None, section_bin=None, required_tests=(), log_root=None):
    """Require real nonempty execution and, for Cargo, the requested parent section."""
    require(bool(section_kind) == bool(section_bin), 'section-kind and section-bin must be supplied together')
    require(not required_tests or section_kind, 'required tests need an explicit Cargo section')
    require(framework == 'Cargo' or not section_kind, 'only Cargo output has test sections')
    run_id = 'contracts-' + dt.datetime.now(dt.timezone.utc).strftime('%Y%m%d-%H%M%S%f')[:-3] + '-' + uuid.uuid4().hex
    log_dir = Path(log_root) if log_root else ROOT / '.tmp' / 'quality' / run_id
    log_dir.mkdir(parents=True, exist_ok=False)
    step = {'Stage': 'ci', 'Category': 'Software', 'Name': framework + '-execution',
            'Command': list(argv), 'Required': True, 'RequireTestExecution': True, 'TestFramework': framework}
    row = load('quality-process').run_step(step, log_dir / 'test.log')
    lines = Path(row['LogPath']).read_text(encoding='utf-8').splitlines()
    parser = load('quality-test-evidence')
    proof = parser.test_execution_evidence(framework, lines, row['ExitCode'], row['LogTruncated'])
    if section_kind:
        section = parser.test_section_evidence(lines, section_kind, section_bin, required_tests=required_tests)
        proof['Section'] = section
        proof['Passed'] = bool(proof['Passed'] and section and section['RunningTests'] > 0 and
                               section['ExecutedTests'] > 0 and not section['MissingTests'])
    proof.update(LogPath=row['LogPath'], LogSha256=row['LogSha256'], Process=row)
    write_json(log_dir / 'result.json', proof)
    print(f'{framework} test evidence: {log_dir}', flush=True)
    return 0 if proof['Passed'] else row['ExitCode'] if row['ExitCode'] in (130, 143, 149) else 1


def assert_rust(include_active=False):
    rust = checked(['rustc', '--version'])
    require(re.match(r'^rustc ' + re.escape(RUST_VERSION) + r'(?:\s|$)', rust), 'unexpected rustc: ' + rust)
    if include_active:
        active = checked(['rustup', 'show', 'active-toolchain'])
        require(re.match(r'^' + re.escape(RUST_VERSION) +
                         r'(?:-[a-z0-9_]+(?:-[a-z0-9_]+){2,3})?(?:\s|$)', active),
                'unexpected active toolchain: ' + active)
    return rust


def provenance():
    return {'runId': int(os.environ['GITHUB_RUN_ID']), 'runAttempt': int(os.environ['GITHUB_RUN_ATTEMPT']),
            'repository': os.environ['GITHUB_REPOSITORY'], 'workflowPath': '.github/workflows/quality.yml',
            'workflowRef': os.environ['GITHUB_WORKFLOW_REF'], 'ref': os.environ['GITHUB_REF'],
            'headSha': os.environ['GITHUB_SHA']}


def windows_record(args):
    report = Path(os.environ['REPORT_DIR'])
    report.mkdir(parents=True, exist_ok=True)
    rust = assert_rust()
    cargo = checked(['cargo', '--version'])
    fields = dict(variant=args.variant, target=args.target, profile=args.profile, profile_dir=args.profile_dir,
                  features=args.features, commit=os.environ['GITHUB_SHA'], run_id=os.environ['GITHUB_RUN_ID'],
                  run_attempt=os.environ['GITHUB_RUN_ATTEMPT'], repository=os.environ['GITHUB_REPOSITORY'],
                  workflow_path='.github/workflows/quality.yml', workflow_ref=os.environ['GITHUB_WORKFLOW_REF'],
                  ref=os.environ['GITHUB_REF'])
    text = '\n'.join(f'{key}={value}' for key, value in fields.items()) + '\n'
    text += checked(['rustc', '-Vv']) + '\n' + cargo + '\n'
    text += checked(['cargo', 'pkgid', '--locked', '-p', 'claw']) + '\nCargo.lock sha256=' + digest(ROOT / 'Cargo.lock') + '\n'
    (report / 'toolchain.txt').write_text(text, encoding='utf-8')
    tree = checked(['cargo', 'tree', '--locked', '-p', 'claw', '--target', args.target,
                    '--no-default-features', '--features', args.features, '-e', 'features,no-dev'])
    (report / 'dependency-tree.txt').write_text(tree + '\n', encoding='utf-8')
    if args.variant == 'minimal':
        forbidden = r'claw-providers|claw-tui|claw-telegram|claw-channels|claw-sandbox|reqwest v|keyring v|claw-tools feature "shell"|claw-device-bridge|claw-platform'
        require(not re.search(forbidden, tree), 'Windows minimal reintroduced a forbidden dependency or feature')
    print(rust)
    return 0


def pe_info(path):
    """Use the release validator's PE parser for the same binary contract."""
    info = load('promote-release-candidate').pe_info(path)
    return {'machine': info['Machine'], 'architecture': info['Architecture'],
            'stackReserveBytes': info['SizeOfStackReserve'], 'signed': info['Signed']}


def windows_verify(args):
    report, binary = Path(os.environ['REPORT_DIR']), Path(os.environ['BINARY_PATH'])
    require(binary.is_file(), 'expected binary is missing: ' + str(binary))
    require(binary.stat().st_size <= args.max_bytes, 'binary exceeds size budget')
    rust, cargo = assert_rust(), checked(['cargo', '--version'])
    info = pe_info(binary)
    require(info['machine'].lower() == args.machine.lower() and info['architecture'] == args.architecture,
            'binary PE machine/architecture differs from the matrix contract')
    require(info['stackReserveBytes'] >= 2 * 1024 * 1024, 'Windows executable stack reserve is below 2 MiB')
    artifact_name = f'claw-{args.variant}.exe'
    report.mkdir(parents=True, exist_ok=True)
    artifact = report / artifact_name
    shutil.copyfile(binary, artifact)
    artifact_hash, size = digest(artifact), artifact.stat().st_size
    locks = {name: digest(ROOT / name) for name in ('Cargo.lock', 'crates/claw-gui/package-lock.json')}
    origin = provenance()
    manifest = dict(schemaVersion=1, variant=args.variant, platform='windows', target=args.target,
                    profile=args.profile, profileDir=args.profile_dir,
                    features='--no-default-features --features ' + args.features, rustToolchain=RUST_VERSION,
                    rustcVersion=rust, cargoVersion=cargo, commit=origin['headSha'], **origin,
                    provenance=origin, lockfiles=locks, artifactFile=artifact_name, artifactSha256=artifact_hash,
                    sizeBytes=size, maxBytes=args.max_bytes, machine=info['machine'], architecture=info['architecture'])
    write_json(report / 'artifact-manifest.json', manifest)
    metadata = dict(path=str(artifact.resolve()), sha256=artifact_hash, size_bytes=size,
                    max_bytes=args.max_bytes, **info)
    (report / 'binary-metadata.txt').write_text('\n'.join(f'{key}={value}' for key, value in metadata.items()) + '\n', encoding='utf-8')
    summary = os.environ.get('GITHUB_STEP_SUMMARY')
    if summary:
        with Path(summary).open('a', encoding='utf-8') as stream:
            stream.write(f'### Windows Binary Size: {args.variant}\n\n- Size: {size} bytes (limit {args.max_bytes})\n'
                         f'- PE machine / architecture: `{info["machine"]}` / `{info["architecture"]}`\n'
                         f'- SHA-256: `{artifact_hash}`\n')
    return 0


def linux_manifest(args):
    """Write the Linux binary manifest from the already-verified report files."""
    require(Path(args.artifact_file).name == args.artifact_file,
            'artifact file must be a report-local name')
    require(not args.runtime_package_file or
            Path(args.runtime_package_file).name == args.runtime_package_file,
            'runtime package file must be a report-local name')
    report = Path(os.environ['REPORT_DIR']).resolve()
    artifact = report / args.artifact_file
    require(artifact.is_file(), 'expected artifact is missing: ' + str(artifact))
    size = artifact.stat().st_size
    require(size <= args.max_bytes, 'artifact exceeds size budget')
    artifact_hash = digest(artifact)
    origin = provenance()
    locks = {name: digest(ROOT / name) for name in ('Cargo.lock', 'crates/claw-gui/package-lock.json')}
    manifest = dict(schemaVersion=1, variant=args.variant, platform='linux', target=args.target,
                    profile=args.profile, profileDir=args.profile_dir, features=args.features,
                    machine=args.machine, architecture=args.architecture,
                    rustToolchain=args.rust_toolchain, rustcVersion=args.rustc_version,
                    cargoVersion=args.cargo_version, commit=origin['headSha'], **origin,
                    provenance=origin, lockfiles=locks, artifactFile=args.artifact_file,
                    artifactSha256=artifact_hash, sizeBytes=size, maxBytes=args.max_bytes)
    if args.runtime_package_file:
        package = report / args.runtime_package_file
        require(package.is_file(), 'runtime package is missing: ' + str(package))
        manifest.update(runtimePackageFile=args.runtime_package_file,
                        runtimePackageSha256=digest(package),
                        runtimePackageSizeBytes=package.stat().st_size)
    write_json(report / 'artifact-manifest.json', manifest)
    return 0


def validate_binary_artifacts(args):
    """Validate downloaded binary manifests against this Actions run."""
    promotion = load('promote-release-candidate')
    binary_root = Path(args.evidence_dir)
    output = Path(args.output)
    report = output.parent
    report.mkdir(parents=True, exist_ok=True)
    errors = []
    artifacts = []

    def reject(message):
        errors.append(message)
        print('::error::' + message)

    environment = os.environ
    checked_out_commit = environment.get('GITHUB_SHA', 'missing')
    run_id = environment.get('GITHUB_RUN_ID', '0')
    try:
        run_id_value = int(run_id)
    except ValueError:
        run_id_value = 0
    try:
        run_attempt_value = int(environment.get('GITHUB_RUN_ATTEMPT', '0'))
    except ValueError:
        run_attempt_value = 0
    repository = environment.get('GITHUB_REPOSITORY', 'missing')
    workflow_path = '.github/workflows/quality.yml'
    workflow_ref = environment.get('GITHUB_WORKFLOW_REF', 'missing')
    ref = environment.get('GITHUB_REF', 'missing')
    cargo_lock = digest(ROOT / 'Cargo.lock') if (ROOT / 'Cargo.lock').is_file() else 'missing'
    gui_lock_path = ROOT / 'crates/claw-gui/package-lock.json'
    gui_lock = digest(gui_lock_path) if gui_lock_path.is_file() else 'missing'
    manifests = list(binary_root.rglob('artifact-manifest.json')) if binary_root.is_dir() else []
    if len(manifests) != 5:
        reject(f'expected 5 binary manifests, found {len(manifests)}')

    for spec in promotion.expected_artifacts():
        evidence_name = spec['EvidenceName']
        evidence_dir = binary_root / evidence_name
        manifest_path = evidence_dir / 'artifact-manifest.json'
        artifact_path = evidence_dir / spec['ArtifactFile']
        entry_valid = True
        if not manifest_path.is_file():
            reject(evidence_name + ' is missing artifact-manifest.json')
            continue
        try:
            manifest = promotion.read_json(manifest_path)
        except (OSError, ValueError, TypeError) as error:
            reject(evidence_name + ' has invalid JSON metadata: ' + str(error))
            continue

        artifact_hash, artifact_size = 'missing', -1
        if not artifact_path.is_file():
            reject(evidence_name + ' is missing ' + spec['ArtifactFile'])
            entry_valid = False
        else:
            try:
                artifact_hash, artifact_size = digest(artifact_path), artifact_path.stat().st_size
            except OSError as error:
                reject(evidence_name + ' artifact cannot be read: ' + str(error))
                entry_valid = False

        manifest_hash = digest(manifest_path)
        expected = {
            'schemaVersion': 1,
            'variant': spec['Variant'],
            'platform': spec['Platform'],
            'target': spec['Target'],
            'profile': spec['Profile'],
            'profileDir': spec['ProfileDir'],
            'features': spec['Features'],
            'rustToolchain': environment.get('RUST_TOOLCHAIN', ''),
            'commit': checked_out_commit,
            'headSha': checked_out_commit,
            'runId': run_id_value,
            'runAttempt': run_attempt_value,
            'repository': repository,
            'workflowPath': workflow_path,
            'workflowRef': workflow_ref,
            'ref': ref,
            'provenance': {
                'runId': run_id_value, 'runAttempt': run_attempt_value,
                'repository': repository, 'workflowPath': workflow_path,
                'workflowRef': workflow_ref, 'ref': ref, 'headSha': checked_out_commit,
            },
            'artifactFile': spec['ArtifactFile'],
            'artifactSha256': artifact_hash,
            'sizeBytes': artifact_size,
            'maxBytes': spec['MaxBytes'],
            'machine': spec['Machine'],
            'architecture': spec['Architecture'],
        }
        for key, value in expected.items():
            actual = manifest.get(key) if isinstance(manifest, dict) else None
            if key == 'provenance':
                valid = isinstance(actual, dict) and all(
                    (type(actual.get(name)) is int and actual.get(name) == item)
                    if type(item) is int else actual.get(name) == item
                    for name, item in value.items())
            elif key in ('schemaVersion', 'runId', 'runAttempt', 'sizeBytes', 'maxBytes'):
                valid = type(actual) is int and actual == value
            else:
                valid = actual == value
            if not valid:
                reject(evidence_name + ' does not match its toolchain, commit, lockfiles, features, profile, binary, or architecture facts')
                entry_valid = False
                break
        if artifact_size > spec['MaxBytes']:
            reject(evidence_name + ' does not match its toolchain, commit, lockfiles, features, profile, binary, or architecture facts')
            entry_valid = False

        if not isinstance(manifest, dict) or not isinstance(manifest.get('rustcVersion'), str) or not manifest['rustcVersion'] \
                or not isinstance(manifest.get('cargoVersion'), str) or not manifest['cargoVersion']:
            reject(evidence_name + ' is missing toolchain version facts')
            entry_valid = False
        locks = manifest.get('lockfiles', {}) if isinstance(manifest, dict) else {}
        if not isinstance(locks, dict) or locks.get('Cargo.lock') != cargo_lock \
                or locks.get('crates/claw-gui/package-lock.json') != gui_lock:
            reject(evidence_name + ' does not match its toolchain, commit, lockfiles, features, profile, binary, or architecture facts')
            entry_valid = False

        runtime_hash, runtime_size = 'missing', -1
        if spec['Variant'] == 'linux-embedded-aarch64':
            package_name = 'claw-linux-embedded-aarch64-runtime.tar.gz'
            package_path = evidence_dir / package_name
            if not package_path.is_file():
                reject(evidence_name + ' is missing ' + package_name)
                entry_valid = False
            else:
                runtime_hash, runtime_size = digest(package_path), package_path.stat().st_size
                try:
                    promotion.validate_runtime_package(package_path, runtime_hash, runtime_size, artifact_hash)
                except (OSError, tarfile.TarError, ValueError, TypeError) as error:
                    reject(evidence_name + ' runtime package contents are invalid: ' + str(error))
                    entry_valid = False
                if not isinstance(manifest, dict) or manifest.get('runtimePackageFile') != package_name \
                        or manifest.get('runtimePackageSha256') != runtime_hash \
                        or type(manifest.get('runtimePackageSizeBytes')) is not int \
                        or manifest['runtimePackageSizeBytes'] != runtime_size or runtime_size <= 0:
                    reject(evidence_name + ' runtime package hash or size does not match its manifest')
                    entry_valid = False

        entry = dict(manifest) if isinstance(manifest, dict) else {}
        entry.update(evidenceArtifact=evidence_name, manifestSha256=manifest_hash,
                     manifestProvenance=manifest.get('provenance', {}) if isinstance(manifest, dict) else {},
                     downloadedSha256=artifact_hash, downloadedSizeBytes=artifact_size, validated=entry_valid)
        if spec['Variant'] == 'linux-embedded-aarch64':
            entry.update(downloadedRuntimePackageSha256=runtime_hash,
                         downloadedRuntimePackageSizeBytes=runtime_size)
        artifacts.append(entry)

    error_path = report / 'artifact-validation-errors.txt'
    error_path.write_text(''.join(message + '\n' for message in errors), encoding='utf-8', newline='\n')
    write_json(output, {'artifactIntegrity': not errors, 'artifacts': artifacts, 'errors': errors})
    return 0


def rustsec_provenance(_args):
    rustc_version = checked(['rustc', '--version'], stderr=None)
    cargo_version = checked(['cargo', '--version'], stderr=None)
    database = Path(os.environ['RUSTSEC_DB_PATH'])
    revision = tree = 'missing'
    if (database / '.git').is_dir():
        revision = checked(['git', '-C', str(database), 'rev-parse', 'HEAD'], stderr=None)
        tree = checked(['git', '-C', str(database), 'rev-parse', 'HEAD^{tree}'], stderr=None)
    expected = os.environ['RUSTSEC_DB_REVISION']
    if revision != expected:
        print(f"::error::RustSec advisory DB revision is '{revision}', expected {expected}", file=sys.stderr)
        raise ValueError('RustSec advisory DB revision mismatch')
    print('\n'.join((rustc_version, cargo_version, f'RustSec DB revision: {revision}',
                     f'RustSec DB tree: {tree}')))
    append_actions('GITHUB_OUTPUT', {'rustc_version': rustc_version, 'cargo_version': cargo_version,
                                     'db_revision': revision, 'db_tree_sha256': tree})
    return 0


def cargo_audit_version(_args):
    version = checked(['cargo', 'audit', '--version'], stderr=None)
    reported = version.rsplit(maxsplit=1)[-1] if version else ''
    expected = os.environ['CARGO_AUDIT_VERSION']
    if reported != expected:
        print(f"::error::cargo-audit is '{version}', expected {expected}", file=sys.stderr)
        raise ValueError('unexpected cargo-audit version')
    print(version)
    append_actions('GITHUB_OUTPUT', {'version': version})
    return 0


def cargo_audit_run(_args):
    directory = Path(os.environ['SECURITY_AUDIT_DIR'])
    directory.mkdir(parents=True, exist_ok=True)
    report = directory / 'cargo-audit.json'
    database = os.environ['RUSTSEC_DB_PATH']
    argv = ['cargo', 'audit', '--no-fetch', '--db', database, '--json']
    actual = load('quality-process').execution_command(argv)
    try:
        with report.open('wb') as stream:
            result = subprocess.run(actual, cwd=ROOT, stdout=stream, check=False)
        exit_code = result.returncode
    except OSError as error:
        print(f'{argv[0]} could not start: {error}', file=sys.stderr)
        exit_code = 127
    if not report.is_file() or report.stat().st_size == 0:
        report.write_bytes(b'{"error":"cargo audit produced no JSON output"}\n')
    report_sha256 = digest(report)
    print(f'cargo audit exit code: {exit_code}')
    print(f'cargo audit JSON SHA-256: {report_sha256}')
    append_actions('GITHUB_OUTPUT', {'json_sha256': report_sha256, 'exit_code': exit_code})
    return exit_code


def cargo_audit_state(args):
    if args.install_outcome != 'success' or args.version_outcome != 'success':
        state = 'unavailable'
    elif args.audit_outcome != 'success':
        state = 'failed'
    else:
        state = 'passed'
    print(f'cargo-audit evidence: {state}')
    append_actions('GITHUB_OUTPUT', {'state': state})
    return 0 if state == 'passed' else 1


def gui_audits(directory):
    native = load('quality-native-gates')
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    outcomes = []
    outputs = {}
    for production in (False, True):
        filename = 'npm-audit-production.json' if production else 'npm-audit.json'
        path = directory / filename
        try:
            code = native.gui_audit(production=production, json_path=path, quiet=True)
        except (ValueError, json.JSONDecodeError) as error:
            print('npm audit evidence rejected: ' + str(error))
            code = 1
        outcomes.append(code)
        prefix = 'production_' if production else ''
        outputs[prefix + 'json_sha256'] = digest(path) if path.is_file() and path.stat().st_size else ''
        outputs[prefix + 'exit_code'] = code
        outputs['production_outcome' if production else 'full_outcome'] = 'success' if code == 0 else 'failure'
    append_actions('GITHUB_OUTPUT', outputs)
    return next((code for code in outcomes if code), 0)


def python_probe(args):
    version = checked(['uv', 'run', '--no-project', '--offline', '--no-python-downloads',
                       '--python', args.expected_version, 'python', '--version'])
    expected = 'Python ' + args.expected_version
    require(version == expected, f'python probe is {version!r}, expected {expected!r}')
    print('python probe: ' + version)
    return 0


def gui_provenance():
    working_directory = ROOT / 'crates/claw-gui'
    node_version = checked(['node', '--version'], cwd=working_directory)
    npm_version = checked(['npm', '--version'], cwd=working_directory)
    npm_registry = checked(['npm', 'config', 'get', 'registry'], cwd=working_directory)
    expected = 'v' + os.environ.get('NODE_VERSION', NODE_VERSION)
    require(node_version == expected, f'node is {node_version!r}, expected {expected!r}')
    require(bool(npm_registry), 'npm registry is empty')
    append_actions('GITHUB_OUTPUT', {'node_version': node_version, 'npm_version': npm_version,
                                     'npm_registry': npm_registry})
    print('\n'.join(('node=' + node_version, 'npm=' + npm_version, 'registry=' + npm_registry)))
    return 0


def _git_output(*arguments):
    result = subprocess.run(['git', *arguments], cwd=ROOT, text=True,
                            encoding='utf-8', errors='replace', stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, check=False)
    return result.returncode, result.stdout.strip()


def _audit_files(directory, destination):
    destination.mkdir(parents=True, exist_ok=True)
    paths = {}
    errors = []
    for name in ('cargo-audit.json', 'npm-audit.json', 'npm-audit-production.json'):
        candidates = sorted(path for path in Path(directory).rglob(name) if path.is_file()) if Path(directory).is_dir() else []
        if len(candidates) > 1:
            errors.append('duplicate audit evidence: ' + name)
            continue
        if candidates:
            if candidates[0].is_symlink():
                errors.append('linked audit evidence: ' + name)
                continue
            target = destination / name
            shutil.copyfile(candidates[0], target)
            paths[name] = target
    return paths, errors


def ci_summary(args):
    """Build the schema-3 CI evidence without shell or jq policy logic."""
    # Capture repository state before creating any evidence under the checkout.
    dirty = bool(_git_output('status', '--porcelain=v1', '--untracked-files=normal')[1])
    checked_out = _git_output('rev-parse', 'HEAD')[1]
    output = Path(args.output_dir)
    output.mkdir(parents=True, exist_ok=True)
    audit_dir = output / 'audits'
    jobs_path = output / 'jobs.json'
    (output / 'artifact-validation-errors.txt').write_text('', encoding='utf-8')
    needs = json.loads(os.environ['NEEDS_JSON']) if args.needs_json == '-' \
        else json.loads(Path(args.needs_json).read_text(encoding='utf-8'))
    require(isinstance(needs, dict), 'needs JSON must be an object')
    jobs_path.write_text(json.dumps(needs, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
    audit_paths, audit_errors = _audit_files(args.audit_evidence_dir, audit_dir)
    (output / 'audit-validation-errors.txt').write_text(
        ''.join(error + '\n' for error in audit_errors), encoding='utf-8')
    binary_output = output / 'binary-validation.json'
    validate_binary_artifacts(argparse.Namespace(evidence_dir=Path(args.binary_evidence_dir), output=binary_output))
    binary = json.loads(binary_output.read_text(encoding='utf-8'))

    def job_result(name):
        value = needs.get(name, {})
        return value.get('result', 'missing') if isinstance(value, dict) else 'missing'

    def category_status(*names):
        results = [job_result(name) for name in names]
        if any(value not in ('success', 'failure') for value in results):
            return 'Unverified'
        return 'Fail' if any(value == 'failure' for value in results) else 'Pass'

    software = category_status('test', 'gui', 'gateway-and-embodied')
    recovery = category_status('recovery-contracts')
    security = category_status('security', 'gui')
    cargo_outputs = needs.get('security', {}).get('outputs', {}) if isinstance(needs.get('security'), dict) else {}
    gui_outputs = needs.get('gui', {}).get('outputs', {}) if isinstance(needs.get('gui'), dict) else {}
    cargo_state = cargo_outputs.get('cargo_audit_state', 'missing')
    cargo_reported = cargo_outputs.get('cargo_audit_version', '')
    cargo_json_sha = cargo_outputs.get('cargo_audit_json_sha256', '')
    cargo_exit = cargo_outputs.get('cargo_audit_exit_code', '')
    rustsec_revision = cargo_outputs.get('rustsec_db_revision', '')
    rustsec_tree = cargo_outputs.get('rustsec_db_tree_sha256', '')
    rustc_version = cargo_outputs.get('rustc_version', '')
    cargo_version = cargo_outputs.get('cargo_version', '')
    node_version = gui_outputs.get('node_version', '')
    npm_version = gui_outputs.get('npm_version', '')
    npm_registry = gui_outputs.get('npm_registry', '')
    npm_json_sha = gui_outputs.get('npm_audit_json_sha256', '')
    npm_exit = gui_outputs.get('npm_audit_exit_code', '')
    npm_outcome = gui_outputs.get('npm_audit_outcome', '')
    npm_prod_sha = gui_outputs.get('npm_audit_production_json_sha256', '')
    npm_prod_exit = gui_outputs.get('npm_audit_production_exit_code', '')
    npm_prod_outcome = gui_outputs.get('npm_audit_production_outcome', '')

    def audit_state(outcome, exit_code):
        if outcome == 'success' and str(exit_code) == '0':
            return 'passed', 'success'
        if outcome in ('failure', 'success'):
            return 'failed', 'failure'
        return 'unavailable', 'unavailable'

    npm_status, npm_conclusion = audit_state(npm_outcome, npm_exit)
    npm_prod_status, npm_prod_conclusion = audit_state(npm_prod_outcome, npm_prod_exit)
    sha_pattern = re.compile(r'^[0-9a-f]{64}$')
    git_pattern = re.compile(r'^[0-9a-f]{40}$')
    audit_complete = not audit_errors and all((sha_pattern.fullmatch(str(value)) for value in (cargo_json_sha, npm_json_sha, npm_prod_sha)))
    for name, expected in (('cargo-audit.json', cargo_json_sha), ('npm-audit.json', npm_json_sha),
                           ('npm-audit-production.json', npm_prod_sha)):
        path = audit_paths.get(name)
        audit_complete = audit_complete and path is not None and digest(path) == expected
    node_pin = os.environ.get('NODE_VERSION', NODE_VERSION)
    audit_complete = audit_complete and bool(git_pattern.fullmatch(str(rustsec_revision))) \
        and bool(git_pattern.fullmatch(str(rustsec_tree))) and bool(rustc_version) and bool(cargo_version) \
        and node_version == 'v' + node_pin and bool(npm_version) and bool(npm_registry)
    cargo_evidence_complete = True
    if cargo_state == 'failed' and security == 'Pass':
        security = 'Fail'
    elif cargo_state not in ('passed', 'failed'):
        cargo_evidence_complete = False
        if security == 'Pass':
            security = 'Unverified'
    cargo_conclusion = {'passed': 'success', 'failed': 'failure'}.get(cargo_state, 'unavailable')
    audit_conclusion = 'success'
    if any(value != 'success' for value in (cargo_conclusion, npm_conclusion, npm_prod_conclusion)):
        audit_conclusion = 'unavailable' if 'unavailable' in (cargo_conclusion, npm_conclusion, npm_prod_conclusion) else 'failure'
    if security == 'Pass' and not audit_complete:
        security = 'Unverified'
    if not audit_complete:
        audit_conclusion = 'unavailable'
    portability = category_status('test', 'binary-size', 'windows-binary-size')
    if portability == 'Pass' and not binary.get('artifactIntegrity', False):
        portability = 'Unverified'
    hardware = category_status('hardware-contracts')
    maintainability = category_status('fmt', 'clippy', 'rustdoc', 'repository-hygiene', 'governance')
    total_gates = len(needs)
    evidenced_gates = sum(job_result(name) in ('success', 'failure') for name in needs)
    if not cargo_evidence_complete and evidenced_gates:
        evidenced_gates -= 1
    coverage = round(100 * evidenced_gates / total_gates, 2) if total_gates else 0.0
    score = sum(weight for status, weight in ((software, 20), (recovery, 20), (security, 20),
                                               (portability, 15), (hardware, 15), (maintainability, 10))
                if status == 'Pass')
    head_sha = os.environ.get('GITHUB_SHA', 'missing')
    run_id_text = os.environ.get('GITHUB_RUN_ID', '0')
    run_attempt_text = os.environ.get('GITHUB_RUN_ATTEMPT', '0')
    run_id_valid = re.fullmatch(r'[0-9]+', run_id_text) is not None
    run_attempt_valid = re.fullmatch(r'[0-9]+', run_attempt_text) is not None
    run_id = int(run_id_text) if run_id_valid else 0
    run_attempt = int(run_attempt_text) if run_attempt_valid else 0
    repository = os.environ.get('GITHUB_REPOSITORY', 'missing')
    workflow_path = '.github/workflows/quality.yml'
    workflow_ref = os.environ.get('GITHUB_WORKFLOW_REF', 'missing')
    ref = os.environ.get('GITHUB_REF', 'missing')
    provenance_integrity = bool(run_id_valid and run_attempt_valid and repository != 'missing' and workflow_ref != 'missing' and
                                ref != 'missing' and head_sha != 'missing' and workflow_ref.startswith(repository + '/' + workflow_path + '@'))
    lockfiles = {name: digest(ROOT / name) if (ROOT / name).is_file() else 'missing'
                 for name in ('Cargo.lock', 'crates/claw-gui/package-lock.json')}
    repository_integrity = checked_out == head_sha and all(value != 'missing' for value in lockfiles.values())
    categories = {'Software': software, 'Recovery': recovery, 'Security': security,
                  'PortabilitySize': portability, 'HardwareContract': hardware, 'Maintainability': maintainability}
    status = 'FAILED'
    integrity_incomplete = (dirty or not repository_integrity or not provenance_integrity
                            or not binary.get('artifactIntegrity', False)
                            or not cargo_evidence_complete or not audit_complete)
    if integrity_incomplete:
        status = 'UNVERIFIED'
        score_value = None
        coverage = 0.0
    elif 'Unverified' in categories.values():
        status = 'UNVERIFIED'
        score_value = None
    elif score == 100:
        status = 'VERIFIED'
        score_value = score
    else:
        score_value = score
    workflow_conclusion = 'success' if status == 'VERIFIED' else 'failure'
    release_eligible = status == 'VERIFIED' and bool(binary.get('artifactIntegrity')) and repository_integrity and provenance_integrity and audit_complete
    artifact_errors = binary.get('errors', [])
    artifacts = binary.get('artifacts', [])
    summary = {
        'schemaVersion': 3, 'generatedUtc': dt.datetime.now(dt.timezone.utc).isoformat(),
        'runId': run_id, 'runAttempt': run_attempt, 'repository': repository,
        'workflowPath': workflow_path, 'workflowRef': workflow_ref, 'ref': ref, 'headSha': head_sha,
        'provenance': {'runId': run_id, 'runAttempt': run_attempt, 'repository': repository,
                       'workflowPath': workflow_path, 'workflowRef': workflow_ref, 'ref': ref,
                       'headSha': head_sha, 'conclusion': workflow_conclusion},
        'workflow': {'path': workflow_path, 'ref': workflow_ref, 'headSha': head_sha},
        'commit': head_sha, 'checkedOutCommit': checked_out, 'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''),
        'runtimeVersions': {'rustc': rustc_version, 'cargo': cargo_version, 'node': node_version, 'npm': npm_version, 'cargoAudit': cargo_reported},
        'toolchain': {'rust': os.environ.get('RUST_TOOLCHAIN', ''), 'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''),
                      'rustc': rustc_version, 'cargo': cargo_version, 'node': node_version, 'npm': npm_version},
        'toolVersions': {'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''), 'rustc': rustc_version, 'cargo': cargo_version,
                         'node': node_version, 'npm': npm_version, 'cargoAudit': cargo_reported},
        'cargoAuditVersion': os.environ.get('CARGO_AUDIT_VERSION', ''), 'cargoAuditEvidence': cargo_state,
        'cargoAuditReportedVersion': cargo_reported, 'cargoAuditJsonSha256': cargo_json_sha, 'cargoAuditJsonDigest': cargo_json_sha,
        'cargoAuditExitCode': cargo_exit, 'rustsecDbRevision': rustsec_revision, 'rustSecDbRevision': rustsec_revision,
        'rustsecDbTreeHash': rustsec_tree, 'rustsecDbTreeSha256': rustsec_tree, 'npmAuditJsonSha256': npm_json_sha,
        'npmAuditJsonDigest': npm_json_sha, 'npmAuditExitCode': npm_exit, 'npmAuditProductionJsonSha256': npm_prod_sha,
        'npmAuditProductionJsonDigest': npm_prod_sha, 'npmAuditProductionExitCode': npm_prod_exit, 'npmRegistry': npm_registry,
        'auditProvenanceComplete': audit_complete,
        'auditEvidenceErrors': audit_errors,
        'audit': {'conclusion': audit_conclusion, 'cargoAuditEvidence': cargo_state, 'cargoAuditVersion': os.environ.get('CARGO_AUDIT_VERSION', ''),
                  'cargoAuditReportedVersion': cargo_reported, 'cargoAuditJsonSha256': cargo_json_sha, 'rustsecDbRevision': rustsec_revision,
                  'rustsecDbTreeHash': rustsec_tree, 'cargoAudit': {'status': cargo_state, 'conclusion': cargo_conclusion, 'version': cargo_reported,
                  'jsonSha256': cargo_json_sha, 'rustsecDbRevision': rustsec_revision, 'rustsecDbTreeHash': rustsec_tree, 'exitCode': cargo_exit},
                  'npmAudit': {'status': npm_status, 'conclusion': npm_conclusion, 'registry': npm_registry, 'jsonSha256': npm_json_sha, 'exitCode': npm_exit},
                  'npmAuditProduction': {'status': npm_prod_status, 'conclusion': npm_prod_conclusion, 'jsonSha256': npm_prod_sha, 'exitCode': npm_prod_exit}},
        'dirty': dirty, 'provenanceIntegrity': provenance_integrity, 'repositoryIntegrity': repository_integrity,
        'artifactIntegrity': bool(binary.get('artifactIntegrity')), 'status': status, 'score': score_value,
        'evidenceCoverage': coverage, 'evidencedGates': evidenced_gates, 'applicableGates': total_gates,
        'releaseEligible': release_eligible, 'releaseRule': 'all hard gates successful, pinned toolchain and cargo-audit evidence complete, clean tree, matching commit and lockfiles, all downloaded binary hashes verified, score exactly 100',
        'embeddedReleaseEligible': False, 'hilEvidence': 'NotRun',
        'categories': [{'name': name, 'weight': weight, 'status': categories[name]} for name, weight in
                       (('Software', 20), ('Recovery', 20), ('Security', 20), ('PortabilitySize', 15), ('HardwareContract', 15), ('Maintainability', 10))],
        'lockfiles': lockfiles, 'binaryArtifacts': artifacts, 'artifactValidationErrors': artifact_errors, 'jobs': needs,
    }
    summary['audit']['cargo'] = {'version': cargo_reported, 'jsonSha256': cargo_json_sha,
                                 'rustsecDbRevision': rustsec_revision, 'rustsecDbTreeHash': rustsec_tree,
                                 'exitCode': cargo_exit}
    summary['audit']['npm'] = {'registry': npm_registry, 'jsonSha256': npm_json_sha, 'exitCode': npm_exit}
    summary['audit']['npmProduction'] = {'jsonSha256': npm_prod_sha, 'exitCode': npm_prod_exit}
    write_json(output / 'summary.json', summary)
    lines = ['# CI Quality Gate Evidence', '', '- Schema version: `3`', f'- Run: `{run_id}` (attempt `{run_attempt}`)',
             f'- Repository: `{repository}`', f'- Workflow: `{workflow_path}`', f'- Workflow ref: `{workflow_ref}`', f'- Ref: `{ref}`',
             f'- Head SHA: `{head_sha}`', f'- Commit: `{head_sha}`', f'- Checked-out commit: `{checked_out}`',
             f'- Rust versions: `{rustc_version}`; `{cargo_version}` (toolchain `{os.environ.get("RUST_TOOLCHAIN", "")}`)',
             f'- Node/npm versions: `{node_version}`; `{npm_version}`', f'- npm registry: `{npm_registry}`',
             f'- cargo-audit: `{os.environ.get("CARGO_AUDIT_VERSION", "")}` (reported: `{cargo_reported}`)',
             f'- cargo-audit evidence: **{cargo_state}**', f'- npm audit evidence: **{npm_status}** (exit code: `{npm_exit}`)',
             f'- npm production audit evidence: **{npm_prod_status}** (exit code: `{npm_prod_exit}`)', f'- Audit conclusion: **{audit_conclusion}**',
             f'- RustSec DB: revision `{rustsec_revision}`, tree `{rustsec_tree}`',
             f'- cargo-audit JSON SHA-256: `{cargo_json_sha}`', f'- npm audit JSON SHA-256: `{npm_json_sha}`',
             f'- npm production audit JSON SHA-256: `{npm_prod_sha}`',
             f'- Audit provenance complete: `{str(audit_complete).lower()}`',
             f'- Dirty tree: `{str(dirty).lower()}`', f'- Workflow provenance integrity: **{str(provenance_integrity).lower()}**',
             f'- Workflow conclusion: **{workflow_conclusion}**', f'- Repository/lock integrity: **{str(repository_integrity).lower()}**',
             f'- Downloaded binary integrity: **{str(bool(binary.get("artifactIntegrity"))).lower()}**', f'- Status: **{status}**',
             f'- Score: **{"UNVERIFIED" if score_value is None else str(score_value) + "/100"}**',
             f'- Evidence coverage: **{coverage:.2f}%** ({evidenced_gates}/{total_gates} jobs)', f'- Release eligible: **{str(release_eligible).lower()}**',
             '- Embedded release eligible: **false** (matching-artifact HIL evidence is NotRun)', '',
             'A score below 100 is never release-eligible. Skipped or cancelled jobs make this evidence UNVERIFIED.', '',
             '| Category | Weight | Status |', '|---|---:|---|']
    lines += [f'| {name} | {weight} | {categories[name]} |' for name, weight in (('Software',20),('Recovery',20),('Security',20),('PortabilitySize',15),('HardwareContract',15),('Maintainability',10))]
    lines += ['', '| Hard gate job | Result |', '|---|---|']
    lines += [f'| {name} | {job_result(name)} |' for name in sorted(needs)]
    lines += ['', '| Lockfile | SHA-256 |', '|---|---|'] + [f'| {name} | `{value}` |' for name, value in lockfiles.items()]
    lines += ['', '| Binary evidence | Platform | Variant | Profile / directory | Size | SHA-256 | Manifest SHA-256 | Validated |', '|---|---|---|---|---:|---|---|---|']
    lines += [f'| {item.get("evidenceArtifact", "")} | {item.get("platform", "")} | {item.get("variant", "")} | `{item.get("profile", "")}` / `{item.get("profileDir", "")}` | {item.get("downloadedSizeBytes", "")} | `{item.get("downloadedSha256", "")}` | `{item.get("manifestSha256", "")}` | {item.get("validated", False)} |' for item in artifacts]
    if not binary.get('artifactIntegrity', False):
        lines += ['', 'Artifact validation errors:'] + [f'- {error}' for error in artifact_errors]
    if audit_errors:
        lines += ['', 'Audit evidence validation errors:'] + [f'- {error}' for error in audit_errors]
    (output / 'summary.md').write_text('\n'.join(lines) + '\n', encoding='utf-8')
    summary_path = os.environ.get('GITHUB_STEP_SUMMARY')
    if summary_path:
        with Path(summary_path).open('a', encoding='utf-8') as stream:
            stream.write('\n'.join(lines) + '\n')
    append_actions('GITHUB_OUTPUT', {'status': status})
    return 0


def rc_paths():
    temporary = Path(os.environ['RUNNER_TEMP']).resolve()
    run_id = os.environ['QUALITY_RUN_ID']
    require(re.fullmatch(r'[0-9]+', run_id), 'quality_run_id must be a numeric Actions run ID')
    return temporary, temporary / '.tmp' / ('rc-candidate-' + run_id)


def rc_validate(assemble=False):
    temporary, output = rc_paths()
    argv = [sys.executable, '-B', str(ROOT / 'scripts/promote-release-candidate.py'),
            '--quality-evidence-root', str(temporary / 'rc-quality-evidence'),
            '--binary-evidence-root', str(temporary / 'rc-binary-evidence'), '--repository-root', str(ROOT),
            '--expected-commit', os.environ['EXPECTED_COMMIT'], '--quality-run-id', os.environ['QUALITY_RUN_ID'],
            '--quality-run-provenance-path', os.environ['RC_QUALITY_RUN_PROVENANCE'],
            '--sbom-tool-versions-path', os.environ['RC_SBOM_TOOL_VERSIONS'], '--output-root', str(output)]
    argv += ['--nsis-path', os.environ['NSIS_PATH']] if assemble else ['--validate-only']
    result = subprocess.run(argv, cwd=ROOT, check=False)
    if assemble and result.returncode == 0:
        append_actions('GITHUB_ENV', {'RC_OUTPUT': output})
    return result.returncode


def binary_record(name):
    executable = shutil.which(name)
    require(executable is not None and Path(executable).is_file(), 'executable is unavailable: ' + name)
    path = Path(executable).resolve()
    if path.name.lower() == 'npm.cmd':
        path = path.parent / 'node_modules/npm/bin/npm-cli.js'
        require(path.is_file(), 'npm.cmd requires its official Node/npm installation layout')
    return {'command': name, 'path': str(path), 'sha256': digest(path)}


def rc_prepare_tools():
    cargo_home, npm_cache = Path(os.environ['CARGO_HOME']).resolve(), Path(os.environ['NPM_CONFIG_CACHE']).resolve()
    for directory in (cargo_home, npm_cache):
        directory.mkdir(parents=True, exist_ok=True)
    cargo_bin = cargo_home / 'bin'
    os.environ['PATH'] = str(cargo_bin) + os.pathsep + os.environ.get('PATH', '')
    install(['cargo', 'install', '--locked', '--version', SBOM_VERSIONS['cargoCyclonedx'], 'cargo-cyclonedx'])
    install(['cargo', 'install', '--locked', '--features', 'cli', '--version', SBOM_VERSIONS['cargoAbout'], 'cargo-about'])
    temporary = Path(os.environ['RUNNER_TEMP'])
    npm_probe = ['npm', 'exec', '--yes', '--cache', str(npm_cache), '--package',
                 '@cyclonedx/cyclonedx-npm@' + SBOM_VERSIONS['cyclonedxNpm'], '--', 'cyclonedx-npm', '--version']
    versions = {'cargoCyclonedx': checked(['cargo', 'cyclonedx', '--version']),
                'cargoAbout': checked(['cargo', 'about', '--version']),
                'cyclonedxNpm': checked(npm_probe, cwd=temporary),
                'nodeVersion': checked(['node', '--version']), 'npmVersion': checked(['npm', '--version'])}
    for name, expected in SBOM_VERSIONS.items():
        require(re.search(r'(?<![0-9.])' + re.escape(expected) + r'(?![0-9.])', versions[name]), 'unexpected ' + name)
    require(re.fullmatch(r'v\d+(?:\.\d+){2}(?:[-+].*)?', versions['nodeVersion']), 'invalid Node version')
    require(re.fullmatch(r'\d+(?:\.\d+){2}(?:[-+].*)?', versions['npmVersion']), 'invalid npm version')
    binaries = {'cargo': 'cargo', 'cargoCyclonedx': 'cargo-cyclonedx', 'cargoAbout': 'cargo-about',
                'node': 'node', 'npm': 'npm.cmd' if os.name == 'nt' else 'npm',
                'npx': 'npx.cmd' if os.name == 'nt' else 'npx'}
    record = dict(versions, binaries={key: binary_record(value) for key, value in binaries.items()})
    path = temporary / 'rc-sbom-tool-versions.json'
    write_json(path, record)
    destination = os.environ.get('GITHUB_PATH')
    if destination:
        with Path(destination).open('a', encoding='utf-8') as stream:
            stream.write(str(cargo_bin) + '\n')
    append_actions('GITHUB_ENV', {'CARGO_HOME': cargo_home, 'NPM_CONFIG_CACHE': npm_cache,
                                'npm_config_cache': npm_cache, 'RC_SBOM_TOOL_VERSIONS': path})
    return 0


def rc_resolve_target():
    metadata = json.loads(checked(['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1',
                                   '--manifest-path', str(ROOT / 'Cargo.toml')]))
    value = metadata.get('target_directory')
    require(isinstance(value, str) and value.strip(), 'cargo metadata did not return target_directory')
    target = Path(value).resolve()
    target.mkdir(parents=True, exist_ok=True)
    append_actions('GITHUB_ENV', {'CARGO_TARGET_DIR': target, 'RC_CARGO_TARGET_DIR': target})
    return 0


def rc_locate_nsis():
    directory = Path(os.environ['RC_CARGO_TARGET_DIR']) / 'release/bundle/nsis'
    require(directory.is_dir(), 'NSIS output directory is missing: ' + str(directory))
    candidates = [path for path in directory.glob('*.exe') if path.is_file()]
    require(len(candidates) == 1, f'expected exactly one NSIS executable, found {len(candidates)}')
    append_actions('GITHUB_ENV', {'NSIS_PATH': candidates[0].resolve()})
    return 0


def hidden_startup():
    if os.name != 'nt':
        return {}
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = 0
    return {'startupinfo': startup}


def rc_smoke():
    require(os.name == 'nt', 'NSIS smoke requires native Windows')
    temporary = Path(os.environ['RUNNER_TEMP']).resolve()
    install = temporary / ('claw-rc-install-' + uuid.uuid4().hex)
    install.mkdir(exist_ok=False)
    installer = Path(os.environ['NSIS_PATH']).resolve()
    require(installer.is_file(), 'NSIS installer is missing')
    result = subprocess.run([str(installer), '/S', '/D=' + str(install)], timeout=120, check=False, **hidden_startup())
    require(result.returncode == 0, 'NSIS silent install failed: ' + str(result.returncode))
    is_uninstaller = lambda path: bool(re.fullmatch(r'(?:uninstall|unins)[^.]*\.exe', path.name, re.I))
    applications = [path for path in install.rglob('*.exe') if not is_uninstaller(path)]
    require(len(applications) == 1, f'expected one application executable, found {len(applications)}')
    process = subprocess.Popen([str(applications[0])], **hidden_startup())
    try:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            require(process.poll() is None, 'installed application exited during smoke test')
            time.sleep(1)
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
    require(process.poll() is not None, 'installed application is still running before uninstall')
    uninstallers = [path for path in install.rglob('*.exe') if is_uninstaller(path)]
    require(len(uninstallers) == 1, f'expected one uninstaller, found {len(uninstallers)}')
    removed = subprocess.run([str(uninstallers[0]), '/S'], timeout=120, check=False, **hidden_startup())
    require(removed.returncode == 0, 'NSIS uninstall failed: ' + str(removed.returncode))
    deadline = time.monotonic() + 30
    while install.exists() and any(install.iterdir()) and time.monotonic() < deadline:
        time.sleep(1)
    require(not install.exists() or not any(install.iterdir()), 'NSIS uninstall left files after timeout: ' + str(install))
    if install.exists():
        install.rmdir()
    return 0


def rc_summary():
    _, output = rc_paths()
    manifest = json.loads((output / 'release-candidate-manifest.json').read_text(encoding='utf-8-sig'))
    require(manifest.get('publicationEligible') is False and manifest.get('published') is False,
            'candidate must remain unpublished and ineligible for publication')
    summary = ('### Release candidate (unpublished)\n\n'
               f'- Commit: `{manifest["commit"]}`\n- Quality run: `{manifest["qualityRunId"]}`\n'
               f'- Artifacts: {len(manifest["artifacts"])}\n- Published: **false**\n- Publication eligible: **false**\n')
    Path(os.environ['GITHUB_STEP_SUMMARY']).write_text(summary, encoding='utf-8')
    return 0


def rc_clean_staging():
    temporary, output = rc_paths()
    staging = output / '.staging'
    require(staging.is_relative_to(temporary) and staging != temporary, 'invalid staging path')
    current = temporary
    for part in staging.relative_to(temporary).parts:
        current /= part
        require(not current.is_symlink() and not getattr(current, 'is_junction', lambda: False)(), 'linked staging path')
    if staging.exists():
        shutil.rmtree(staging)
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    test = sub.add_parser('test')
    test.add_argument('--format', choices=['Cargo', 'Unittest', 'Vitest'], required=True)
    test.add_argument('--section-kind')
    test.add_argument('--section-bin')
    test.add_argument('--required-test', action='append', default=[])
    test.add_argument('--log-root', type=Path)
    test.add_argument('command', nargs=argparse.REMAINDER)
    for action in ('windows-record', 'windows-verify'):
        child = sub.add_parser(action)
        for option in ('variant', 'target', 'profile', 'profile-dir', 'features'):
            child.add_argument('--' + option, required=True)
        if action == 'windows-verify':
            child.add_argument('--max-bytes', type=int, required=True)
            child.add_argument('--machine', required=True)
            child.add_argument('--architecture', required=True)
    linux = sub.add_parser('linux-manifest')
    for option in ('variant', 'target', 'profile', 'profile-dir', 'features', 'machine', 'architecture',
                   'rust-toolchain', 'rustc-version', 'cargo-version', 'artifact-file'):
        linux.add_argument('--' + option, required=True)
    linux.add_argument('--max-bytes', type=int, required=True)
    linux.add_argument('--runtime-package-file', default='')
    artifacts = sub.add_parser('validate-binary-artifacts')
    artifacts.add_argument('--evidence-dir', type=Path, required=True)
    artifacts.add_argument('--output', type=Path, required=True)
    for name in ('rustsec-provenance', 'cargo-audit-version', 'cargo-audit-run'):
        sub.add_parser(name)
    audit_state = sub.add_parser('cargo-audit-state')
    for name in ('install-outcome', 'version-outcome', 'audit-outcome'):
        audit_state.add_argument('--' + name, required=True)
    audit = sub.add_parser('gui-audits')
    audit.add_argument('--output', type=Path, default=os.environ.get('GUI_AUDIT_DIR'))
    python_version = sub.add_parser('python-probe')
    python_version.add_argument('--expected-version', required=True)
    sub.add_parser('gui-provenance')
    summary = sub.add_parser('ci-summary')
    summary.add_argument('--needs-json', required=True, help='job matrix JSON path, or - to read NEEDS_JSON')
    summary.add_argument('--binary-evidence-dir', type=Path, required=True)
    summary.add_argument('--audit-evidence-dir', type=Path, required=True)
    summary.add_argument('--output-dir', type=Path, required=True)
    for name in ('rc-assert-rust', 'rc-assert-node', 'rc-prepare-tools', 'rc-resolve-target', 'rc-locate-nsis',
                 'rc-smoke', 'rc-validate', 'rc-assemble', 'rc-summary', 'rc-clean-staging'):
        sub.add_parser(name)
    args = parser.parse_args(argv)
    try:
        if args.action == 'test':
            command_args = args.command[1:] if args.command[:1] == ['--'] else args.command
            require(command_args, 'test requires an executable after --')
            return test_command(command_args, args.format, args.section_kind, args.section_bin,
                                args.required_test, args.log_root)
        if args.action == 'windows-record':
            return windows_record(args)
        if args.action == 'windows-verify':
            return windows_verify(args)
        if args.action == 'linux-manifest':
            return linux_manifest(args)
        if args.action == 'validate-binary-artifacts':
            return validate_binary_artifacts(args)
        if args.action == 'rustsec-provenance':
            return rustsec_provenance(args)
        if args.action == 'cargo-audit-version':
            return cargo_audit_version(args)
        if args.action == 'cargo-audit-run':
            return cargo_audit_run(args)
        if args.action == 'cargo-audit-state':
            return cargo_audit_state(args)
        if args.action == 'gui-audits':
            require(args.output is not None, 'GUI audit output directory is required')
            return gui_audits(args.output)
        if args.action == 'python-probe':
            return python_probe(args)
        if args.action == 'gui-provenance':
            return gui_provenance()
        if args.action == 'ci-summary':
            return ci_summary(args)
        if args.action == 'rc-assert-rust':
            assert_rust(include_active=True)
            return 0
        if args.action == 'rc-assert-node':
            require(checked(['node', '--version']) == 'v' + NODE_VERSION, 'unexpected Node.js version')
            return 0
        return {'rc-prepare-tools': rc_prepare_tools, 'rc-resolve-target': rc_resolve_target,
                'rc-locate-nsis': rc_locate_nsis, 'rc-smoke': rc_smoke,
                'rc-validate': rc_validate, 'rc-assemble': lambda: rc_validate(assemble=True),
                'rc-summary': rc_summary, 'rc-clean-staging': rc_clean_staging}[args.action]()
    except (ValueError, OSError, KeyError, json.JSONDecodeError, subprocess.SubprocessError) as error:
        print('CI check failed: ' + str(error), file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
