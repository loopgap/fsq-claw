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
import uuid


ROOT = Path(__file__).resolve().parents[1]


@cache
def load(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SBOM_VERSIONS = load('generate-release-compliance').TOOL_VERSIONS
RUST_VERSION = load('quality-plan').RUST_VERSION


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
    """Resolve registered Python/native gate argv natively; never pass an argv through a shell."""
    actual = load('quality-process').execution_command([str(value) for value in argv])
    return subprocess.run(actual, cwd=cwd, env=env, text=True, encoding='utf-8', errors='replace',
                          stdout=subprocess.PIPE, stderr=stderr, check=False, timeout=timeout)


def checked(argv, **options):
    # rustup may print synchronization diagnostics before the requested version or JSON.
    options.setdefault('stderr', None)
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
        proof['RunningTests'] = section['RunningTests'] if section else 0
        proof['ExecutedTests'] = section['ExecutedTests'] if section else 0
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


def _run_number(name):
    """Use zero for missing or invalid Actions IDs so the evidence remains reportable."""
    text = os.environ.get(name, '')
    if not re.fullmatch(r'[0-9]+', text):
        return 0
    try:
        return int(text)
    except ValueError:
        return 0


def _run_origin():
    return {'runId': _run_number('GITHUB_RUN_ID'), 'runAttempt': _run_number('GITHUB_RUN_ATTEMPT'),
            'repository': os.environ.get('GITHUB_REPOSITORY', 'missing'), 'workflowPath': '.github/workflows/quality.yml',
            'workflowRef': os.environ.get('GITHUB_WORKFLOW_REF', 'missing'), 'ref': os.environ.get('GITHUB_REF', 'missing'),
            'headSha': os.environ.get('GITHUB_SHA', 'missing')}


def provenance():
    origin = _run_origin()
    require(origin['runId'] and origin['runAttempt'], 'GITHUB_RUN_ID and GITHUB_RUN_ATTEMPT must be positive integers')
    require(load('promote-release-candidate').valid_workflow(origin), 'invalid quality workflow provenance')
    return origin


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
        forbidden = load('forbidden-dependencies')
        require(not forbidden.forbidden_hits(args.variant, tree),
                'Windows minimal reintroduced a forbidden dependency or feature')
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
    size = binary.stat().st_size
    if size > args.max_bytes and report.is_dir():
        (report / 'binary-metadata.txt').write_text(
            f'size_bytes={size}\nmax_bytes={args.max_bytes}\n', encoding='utf-8')
    require(size <= args.max_bytes, f'binary exceeds size budget: actual={size} bytes, limit={args.max_bytes} bytes')
    rust, cargo = assert_rust(), checked(['cargo', '--version'])
    info = pe_info(binary)
    require(info['machine'].lower() == args.machine.lower() and info['architecture'] == args.architecture,
            'binary PE machine/architecture differs from the matrix contract')
    require(info['stackReserveBytes'] >= 2 * 1024 * 1024, 'Windows executable stack reserve is below 2 MiB')
    origin = provenance()
    artifact_name = f'claw-{args.variant}.exe'
    report.mkdir(parents=True, exist_ok=True)
    artifact = report / artifact_name
    shutil.copyfile(binary, artifact)
    artifact_hash, size = digest(artifact), artifact.stat().st_size
    locks = {name: digest(ROOT / name) for name in ('Cargo.lock',)}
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
    locks = {name: digest(ROOT / name) for name in ('Cargo.lock',)}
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


def _reported_size_overrun(directory, spec, origin):
    """Include only this job's measurements in the missing-manifest error."""
    def fields(filename, keys):
        path = load('promote-release-candidate').plain_path(directory / filename)
        if path.stat().st_size > 64 * 1024:
            return {}
        values = {}
        for line in path.read_text(encoding='utf-8').splitlines():
            key, _, value = line.partition('=')
            if key in keys:
                if key in values:
                    return {}
                values[key] = value
        return values

    expected = dict(variant=spec['Variant'], target=spec['Target'], profile=spec['Profile'],
                    profile_dir=spec['ProfileDir'], commit=origin['headSha'], run_id=str(origin['runId']),
                    run_attempt=str(origin['runAttempt']), repository=origin['repository'], workflow_ref=origin['workflowRef'])
    try:
        if fields('toolchain.txt', expected) != expected:
            return ''
        sizes = fields('binary-metadata.txt', ('size_bytes', 'max_bytes'))
    except (OSError, ValueError):
        return ''
    limit = spec['MaxBytes']
    actual = sizes.get('size_bytes', '')
    if sizes.get('max_bytes') != str(limit) or not re.fullmatch(r'[1-9][0-9]{0,19}', actual):
        return ''
    size = int(actual)
    if size <= limit:
        return ''
    return f' (reported size exceeds budget: actual={size} bytes, limit={limit} bytes, excess={size - limit} B)'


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

    origin = _run_origin()
    valid_run = promotion.valid_workflow(origin)
    if not valid_run:
        reject('invalid quality workflow provenance')
    if os.environ.get('RUST_TOOLCHAIN') != RUST_VERSION:
        reject('RUST_TOOLCHAIN does not match the pinned toolchain')
        valid_run = False
    cargo_lock = digest(ROOT / 'Cargo.lock') if (ROOT / 'Cargo.lock').is_file() else 'missing'
    manifests = list(binary_root.rglob('artifact-manifest.json')) if binary_root.is_dir() else []
    if len(manifests) != 5:
        reject(f'expected 5 binary manifests, found {len(manifests)}')

    for spec in promotion.expected_artifacts():
        evidence_name = spec['EvidenceName']
        evidence_dir = binary_root / evidence_name
        manifest_path = evidence_dir / 'artifact-manifest.json'
        artifact_path = evidence_dir / spec['ArtifactFile']
        entry_valid = valid_run
        if not manifest_path.is_file():
            detail = _reported_size_overrun(evidence_dir, spec, origin) if valid_run else ''
            reject(evidence_name + ' is missing artifact-manifest.json' + detail)
            continue
        try:
            manifest, manifest_hash = promotion.read_binary_manifest(manifest_path)
        except (OSError, ValueError, TypeError, RecursionError) as error:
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

        try:
            promotion.validate_binary_origin(manifest, origin, getattr(args, 'versions', {}))
        except ValueError as error:
            reject(evidence_name + ' invalid provenance or toolchain: ' + str(error))
            entry_valid = False
        expected = {
            'schemaVersion': 1,
            'variant': spec['Variant'],
            'platform': spec['Platform'],
            'target': spec['Target'],
            'profile': spec['Profile'],
            'profileDir': spec['ProfileDir'],
            'features': spec['Features'],
            'commit': origin['headSha'],
            'artifactFile': spec['ArtifactFile'],
            'artifactSha256': artifact_hash,
            'sizeBytes': artifact_size,
            'maxBytes': spec['MaxBytes'],
            'machine': spec['Machine'],
            'architecture': spec['Architecture'],
        }
        for key, value in expected.items():
            actual = manifest.get(key) if isinstance(manifest, dict) else None
            if type(actual) is not type(value) or actual != value:
                reject(evidence_name + ' does not match its toolchain, commit, lockfiles, features, profile, binary, or architecture facts')
                entry_valid = False
                break
        if not 0 < artifact_size <= spec['MaxBytes']:
            reject(evidence_name + ' does not match its toolchain, commit, lockfiles, features, profile, binary, or architecture facts')
            entry_valid = False

        locks = manifest.get('lockfiles', {}) if isinstance(manifest, dict) else {}
        if not isinstance(locks, dict) or locks.get('Cargo.lock') != cargo_lock:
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
    expected = os.environ['CARGO_AUDIT_VERSION']
    if not load('promote-release-candidate').matches_cargo_audit_version(version, expected):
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


def python_probe(args):
    argv = ['uv', 'run', '--no-project', '--offline', '--no-python-downloads',
            '--python', args.expected_version, 'python', '--version']
    reported = checked(argv, stderr=None)
    return 0 if f'Python {args.expected_version}' in reported else 1


def _git_output(*arguments):
    result = subprocess.run(['git', *arguments], cwd=ROOT, text=True,
                            encoding='utf-8', errors='replace', stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, check=False)
    return result.returncode, result.stdout.strip()


def _audit_files(directory, destination):
    destination.mkdir(parents=True, exist_ok=True)
    paths = {}
    errors = []
    for name in ('cargo-audit.json',):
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
    status_exit, status_output = _git_output('status', '--porcelain=v1', '--untracked-files=normal')
    head_exit, checked_out = _git_output('rev-parse', 'HEAD')
    dirty = status_exit != 0 or bool(status_output)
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

    def job_result(name):
        value = needs.get(name, {})
        return value.get('result', 'missing') if isinstance(value, dict) else 'missing'

    def job_outputs(name):
        job = needs.get(name)
        outputs = job.get('outputs') if isinstance(job, dict) else None
        if not isinstance(outputs, dict):
            audit_errors.append(f'{name}.outputs must be an object')
            return {}
        return outputs

    def category_status(names):
        results = [job_result(name) for name in names]
        if any(value not in ('success', 'failure') for value in results):
            return 'Unverified'
        return 'Fail' if any(value == 'failure' for value in results) else 'Pass'

    promotion = load('promote-release-candidate')
    categories = {name: category_status(jobs) for name, (_, jobs) in promotion.CI_CATEGORIES.items()}
    security = categories['Security']
    cargo_outputs = job_outputs('security')
    cargo_state = cargo_outputs.get('cargo_audit_state', 'missing')
    cargo_reported = cargo_outputs.get('cargo_audit_version', '')
    cargo_json_sha = cargo_outputs.get('cargo_audit_json_sha256', '')
    cargo_exit = cargo_outputs.get('cargo_audit_exit_code', '')
    rustsec_revision = cargo_outputs.get('rustsec_db_revision', '')
    rustsec_tree = cargo_outputs.get('rustsec_db_tree_sha256', '')
    rustc_version = cargo_outputs.get('rustc_version', '')
    cargo_version = cargo_outputs.get('cargo_version', '')

    # An absent security job must not invalidate separate binary jobs. Bind every
    # available pinned report, and require both for the security evidence below.
    versions = {name: value for name, value in (('rustc', rustc_version), ('cargo', cargo_version))
                if promotion.matches_rust_version(value, name)}
    binary_output = output / 'binary-validation.json'
    validate_binary_artifacts(argparse.Namespace(evidence_dir=Path(args.binary_evidence_dir), output=binary_output,
                                                 versions=versions))
    binary = json.loads(binary_output.read_text(encoding='utf-8'))

    def audit_state(outcome, exit_code):
        # GitHub step outputs are strings. Reject booleans, floats and other
        # JSON-compatible values instead of coercing them into exit codes.
        valid_exit = isinstance(exit_code, str) and re.fullmatch(r'(?:0|[1-9][0-9]*)', exit_code)
        if outcome == 'success' and valid_exit and exit_code == '0':
            return 'passed', 'success', True
        if outcome in ('failure', 'success') and valid_exit:
            return 'failed', 'failure', True
        return 'unavailable', 'unavailable', False

    cargo_count = None
    if 'cargo-audit.json' in audit_paths:
        try:
            cargo_count = promotion.cargo_audit_count(audit_paths['cargo-audit.json'], cargo_json_sha)
        except (OSError, ValueError, RecursionError) as error:
            audit_errors.append(f'cargo-audit.json: {error}')
    git_pattern = re.compile(r'^[0-9a-f]{40}$')
    cargo_audit_pin = os.environ.get('CARGO_AUDIT_VERSION', '')
    cargo_outcome = 'unavailable'
    if all((cargo_count is not None, cargo_state in ('passed', 'failed'),
            isinstance(rustsec_revision, str) and git_pattern.fullmatch(rustsec_revision),
            isinstance(rustsec_tree, str) and git_pattern.fullmatch(rustsec_tree),
            len(versions) == 2, cargo_audit_pin == promotion.CARGO_AUDIT_VERSION,
            promotion.matches_cargo_audit_version(cargo_reported, cargo_audit_pin))):
        cargo_outcome = 'failure' if cargo_count or cargo_state == 'failed' else 'success'
    cargo_status, cargo_conclusion, cargo_evidence_complete = audit_state(cargo_outcome, cargo_exit)

    (output / 'audit-validation-errors.txt').write_text(
        ''.join(error + '\n' for error in audit_errors), encoding='utf-8')
    audit_complete = not audit_errors and cargo_evidence_complete
    if cargo_status == 'failed' and security == 'Pass':
        security = 'Fail'
    audit_conclusion = cargo_conclusion
    if security == 'Pass' and not audit_complete:
        security = 'Unverified'
    if not audit_complete:
        audit_conclusion = 'unavailable'
    categories['Security'] = security
    if categories['PortabilitySize'] == 'Pass' and not binary.get('artifactIntegrity', False):
        categories['PortabilitySize'] = 'Unverified'
    category_rows = [{'name': name, 'weight': weight, 'status': categories[name]}
                     for name, (weight, _) in promotion.CI_CATEGORIES.items()]
    score = sum(row['weight'] for row in category_rows if row['status'] == 'Pass')
    origin = _run_origin()
    provenance_integrity = promotion.valid_workflow(origin)
    head_sha, repository, ref = origin['headSha'], origin['repository'], origin['ref']
    run_id, run_attempt = origin['runId'], origin['runAttempt']
    workflow_path, workflow_ref = origin['workflowPath'], origin['workflowRef']
    lockfiles = {name: digest(ROOT / name) if (ROOT / name).is_file() else 'missing'
                 for name in ('Cargo.lock',)}
    repository_integrity = (status_exit == 0 and head_exit == 0 and checked_out == head_sha
                            and all(value != 'missing' for value in lockfiles.values()))
    trusted_inputs = not dirty and repository_integrity and provenance_integrity
    evidenced_jobs = {name for name in promotion.CI_REQUIRED_JOBS
                      if trusted_inputs and job_result(name) in ('success', 'failure')}
    if not cargo_evidence_complete:
        evidenced_jobs.discard('security')
    if not binary.get('artifactIntegrity', False):
        validated = {row.get('evidenceArtifact') for row in binary.get('artifacts', []) if row.get('validated') is True}
        for spec in promotion.expected_artifacts():
            if spec['EvidenceName'] not in validated:
                evidenced_jobs.discard('windows-binary-size' if spec['Platform'] == 'windows' else 'binary-size')
    total_gates = len(promotion.CI_REQUIRED_JOBS)
    evidenced_gates = len(evidenced_jobs)
    coverage = round(100 * evidenced_gates / total_gates, 2) if total_gates else 0.0
    status = 'FAILED'
    if (not trusted_inputs or not binary.get('artifactIntegrity', False) or not audit_complete
            or 'Unverified' in categories.values() or set(needs) != promotion.CI_REQUIRED_JOBS):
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
        **origin, 'provenance': {**origin, 'conclusion': workflow_conclusion},
        'workflow': {'path': workflow_path, 'ref': workflow_ref, 'headSha': head_sha},
        'commit': head_sha, 'checkedOutCommit': checked_out, 'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''),
        'runtimeVersions': {'rustc': rustc_version, 'cargo': cargo_version, 'cargoAudit': cargo_reported},
        'toolchain': {'rust': os.environ.get('RUST_TOOLCHAIN', ''), 'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''),
                      'rustc': rustc_version, 'cargo': cargo_version},
        'toolVersions': {'rustToolchain': os.environ.get('RUST_TOOLCHAIN', ''), 'rustc': rustc_version, 'cargo': cargo_version,
                         'cargoAudit': cargo_reported},
        'cargoAuditVersion': cargo_audit_pin, 'cargoAuditEvidence': cargo_status,
        'cargoAuditReportedVersion': cargo_reported, 'cargoAuditJsonSha256': cargo_json_sha, 'cargoAuditJsonDigest': cargo_json_sha,
        'cargoAuditExitCode': cargo_exit, 'rustsecDbRevision': rustsec_revision, 'rustSecDbRevision': rustsec_revision,
        'rustsecDbTreeHash': rustsec_tree, 'rustsecDbTreeSha256': rustsec_tree,
        'auditProvenanceComplete': audit_complete,
        'auditEvidenceErrors': audit_errors,
        'audit': {'conclusion': audit_conclusion, 'cargoAuditEvidence': cargo_status, 'cargoAuditVersion': cargo_audit_pin,
                  'cargoAuditReportedVersion': cargo_reported, 'cargoAuditJsonSha256': cargo_json_sha, 'rustsecDbRevision': rustsec_revision,
                  'rustsecDbTreeHash': rustsec_tree, 'cargoAudit': {'status': cargo_status, 'conclusion': cargo_conclusion, 'version': cargo_reported,
                  'jsonSha256': cargo_json_sha, 'rustsecDbRevision': rustsec_revision, 'rustsecDbTreeHash': rustsec_tree, 'exitCode': cargo_exit}},
        'dirty': dirty, 'provenanceIntegrity': provenance_integrity, 'repositoryIntegrity': repository_integrity,
        'artifactIntegrity': bool(binary.get('artifactIntegrity')), 'status': status, 'score': score_value,
        'evidenceCoverage': coverage, 'evidencedGates': evidenced_gates, 'applicableGates': total_gates,
        'releaseEligible': release_eligible, 'releaseRule': 'all hard gates successful, pinned toolchain and cargo-audit evidence complete, clean tree, matching commit and lockfiles, all downloaded binary hashes verified, score exactly 100',
        'embeddedReleaseEligible': False, 'hilEvidence': 'NotRun',
        'categories': category_rows,
        'lockfiles': lockfiles, 'binaryArtifacts': artifacts, 'artifactValidationErrors': artifact_errors, 'jobs': needs,
    }
    summary['audit']['cargo'] = {'version': cargo_reported, 'jsonSha256': cargo_json_sha,
                                 'rustsecDbRevision': rustsec_revision, 'rustsecDbTreeHash': rustsec_tree,
                                 'exitCode': cargo_exit}
    write_json(output / 'summary.json', summary)
    lines = ['# CI Quality Gate Evidence', '', '- Schema version: `3`', f'- Run: `{run_id}` (attempt `{run_attempt}`)',
             f'- Repository: `{repository}`', f'- Workflow: `{workflow_path}`', f'- Workflow ref: `{workflow_ref}`', f'- Ref: `{ref}`',
             f'- Head SHA: `{head_sha}`', f'- Commit: `{head_sha}`', f'- Checked-out commit: `{checked_out}`',
             f'- Rust versions: `{rustc_version}`; `{cargo_version}` (toolchain `{os.environ.get("RUST_TOOLCHAIN", "")}`)',
             f'- cargo-audit: `{cargo_audit_pin}` (reported: `{cargo_reported}`)',
             f'- cargo-audit evidence: **{cargo_status}**', f'- Audit conclusion: **{audit_conclusion}**',
             f'- RustSec DB: revision `{rustsec_revision}`, tree `{rustsec_tree}`',
             f'- cargo-audit JSON SHA-256: `{cargo_json_sha}`',
             f'- Audit provenance complete: `{str(audit_complete).lower()}`',
             f'- Dirty tree: `{str(dirty).lower()}`', f'- Workflow provenance integrity: **{str(provenance_integrity).lower()}**',
             f'- Workflow conclusion: **{workflow_conclusion}**', f'- Repository/lock integrity: **{str(repository_integrity).lower()}**',
             f'- Downloaded binary integrity: **{str(bool(binary.get("artifactIntegrity"))).lower()}**', f'- Status: **{status}**',
             f'- Score: **{"UNVERIFIED" if score_value is None else str(score_value) + "/100"}**',
             f'- Evidence coverage: **{coverage:.2f}%** ({evidenced_gates}/{total_gates} jobs)', f'- Release eligible: **{str(release_eligible).lower()}**',
             '- Embedded release eligible: **false** (matching-artifact HIL evidence is NotRun)', '',
             'A score below 100 is never release-eligible. Skipped or cancelled jobs make this evidence UNVERIFIED.', '',
             '| Category | Weight | Status |', '|---|---:|---|']
    lines += [f'| {row["name"]} | {row["weight"]} | {row["status"]} |' for row in category_rows]
    lines += ['', '| Hard gate job | Result |', '|---|---|']
    lines += [f'| {name} | {job_result(name)} |' for name in sorted(promotion.CI_REQUIRED_JOBS.union(needs))]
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
    return 0 if not getattr(args, 'enforce_verified', False) or status == 'VERIFIED' else 1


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
    argv += ['--validate-only'] if not assemble else []
    result = subprocess.run(argv, cwd=ROOT, check=False)
    if assemble and result.returncode == 0:
        append_actions('GITHUB_ENV', {'RC_OUTPUT': output})
    return result.returncode


def rc_prepare_tools():
    cargo_home = Path(os.environ['CARGO_HOME']).resolve()
    cargo_home.mkdir(parents=True, exist_ok=True)
    cargo_bin = cargo_home / 'bin'
    os.environ['PATH'] = str(cargo_bin) + os.pathsep + os.environ.get('PATH', '')
    install(['cargo', 'install', '--locked', '--version', SBOM_VERSIONS['cargoCyclonedx'], 'cargo-cyclonedx'])
    install(['cargo', 'install', '--locked', '--features', 'cli', '--version', SBOM_VERSIONS['cargoAbout'], 'cargo-about'])
    versions = {'cargoCyclonedx': checked(['cargo', 'cyclonedx', '--version']),
                'cargoAbout': checked(['cargo', 'about', '--version'])}
    for name, expected in SBOM_VERSIONS.items():
        require(re.search(r'(?<![0-9.])' + re.escape(expected) + r'(?![0-9.])', versions[name]), 'unexpected ' + name)
    binaries = {'cargo': 'cargo', 'cargoCyclonedx': 'cargo-cyclonedx', 'cargoAbout': 'cargo-about'}
    record = dict(versions, binaries={key: _tool_record(value) for key, value in binaries.items()})
    path = Path(os.environ['RUNNER_TEMP']) / 'rc-sbom-tool-versions.json'
    write_json(path, record)
    destination = os.environ.get('GITHUB_PATH')
    if destination:
        with Path(destination).open('a', encoding='utf-8') as stream:
            stream.write(str(cargo_bin) + '\n')
    append_actions('GITHUB_ENV', {'CARGO_HOME': cargo_home, 'RC_SBOM_TOOL_VERSIONS': path})
    return 0


def _tool_record(name):
    executable = shutil.which(name)
    require(executable is not None and Path(executable).is_file(), 'executable is unavailable: ' + name)
    path = Path(executable).resolve()
    return {'command': name, 'path': str(path), 'sha256': digest(path)}


def rc_resolve_target():
    metadata = json.loads(checked(['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1',
                                   '--manifest-path', str(ROOT / 'Cargo.toml')]))
    value = metadata.get('target_directory')
    require(isinstance(value, str) and value.strip(), 'cargo metadata did not return target_directory')
    target = Path(value).resolve()
    target.mkdir(parents=True, exist_ok=True)
    append_actions('GITHUB_ENV', {'CARGO_TARGET_DIR': target, 'RC_CARGO_TARGET_DIR': target})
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
    test.add_argument('--format', choices=['Cargo', 'Unittest'], required=True)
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
    python_version = sub.add_parser('python-probe')
    python_version.add_argument('--expected-version', required=True)
    summary = sub.add_parser('ci-summary')
    summary.add_argument('--needs-json', required=True, help='job matrix JSON path, or - to read NEEDS_JSON')
    summary.add_argument('--binary-evidence-dir', type=Path, required=True)
    summary.add_argument('--audit-evidence-dir', type=Path, required=True)
    summary.add_argument('--output-dir', type=Path, required=True)
    summary.add_argument('--enforce-verified', action='store_true',
                         help='fail after writing evidence unless the status is VERIFIED')
    for name in ('rc-assert-rust', 'rc-prepare-tools', 'rc-resolve-target',
                 'rc-validate', 'rc-assemble', 'rc-summary', 'rc-clean-staging'):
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
        if args.action == 'python-probe':
            return python_probe(args)
        if args.action == 'ci-summary':
            return ci_summary(args)
        if args.action == 'rc-assert-rust':
            assert_rust(include_active=True)
            return 0
        return {'rc-prepare-tools': rc_prepare_tools, 'rc-resolve-target': rc_resolve_target,
                'rc-validate': rc_validate, 'rc-assemble': lambda: rc_validate(assemble=True),
                'rc-summary': rc_summary, 'rc-clean-staging': rc_clean_staging}[args.action]()
    except (ValueError, OSError, KeyError, json.JSONDecodeError, subprocess.SubprocessError) as error:
        print('CI check failed: ' + str(error), file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
