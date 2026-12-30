"""Validate matching CI evidence and assemble a local, unpublished candidate.

No network calls or publication occur here. Artifact and provenance contracts are
shared by CI and local callers; historical evidence never qualifies a new HEAD.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
LOCKS = ("Cargo.lock",)
_GENERATOR_SPEC = importlib.util.spec_from_file_location('release_compliance', ROOT / 'scripts/generate-release-compliance.py')
_GENERATOR = importlib.util.module_from_spec(_GENERATOR_SPEC)
_GENERATOR_SPEC.loader.exec_module(_GENERATOR)
TOOL_PINS = _GENERATOR.TOOL_VERSIONS
_QUALITY_PLAN_SPEC = importlib.util.spec_from_file_location('quality_plan', ROOT / 'scripts/quality-plan.py')
_QUALITY_PLAN = importlib.util.module_from_spec(_QUALITY_PLAN_SPEC)
_QUALITY_PLAN_SPEC.loader.exec_module(_QUALITY_PLAN)
RUST_VERSION = _QUALITY_PLAN.RUST_VERSION
CARGO_AUDIT_VERSION = "0.22.1"
CI_CATEGORIES = {
    "Software": (20, ("test", "gui", "gateway-and-embodied")),
    "Recovery": (20, ("recovery-contracts", "formal-models")),
    "Security": (20, ("security", "gui")),
    "PortabilitySize": (15, ("test", "binary-size", "windows-binary-size")),
    "HardwareContract": (15, ("hardware-contracts",)),
    "Maintainability": (10, ("fmt", "clippy", "rustdoc", "repository-hygiene", "governance")),
}
CI_REQUIRED_JOBS = frozenset(job for _, names in CI_CATEGORIES.values() for job in names)
TOOL_HASHES = ("cargo", "cargoCyclonedx", "cargoAbout")
METADATA_FILES = {
    "rust.cdx.json": "rustCycloneDx",
    "sbom-index.json": "sbomIndex",
    "THIRD_PARTY_LICENSES.html": "thirdPartyLicenses",
    "license-manifest.json": "licenseManifest",
    "LICENSE": "projectLicense",
}


def require(condition, message):
    if not condition:
        raise ValueError("release-candidate validation failed: " + message)


def field(value, name, kind=None):
    require(isinstance(value, dict) and name in value, f"missing {name}")
    result = value[name]
    if kind is not None:
        require(type(result) is kind, f"{name} must be {kind.__name__}")
    if kind is str:
        require(bool(result.strip()), f"{name} must be non-empty")
    return result


def equal(actual, expected, label):
    require(actual == expected, f"{label}: {actual!r}, expected {expected!r}")


def hex_value(value, length=64):
    require(isinstance(value, str) and re.fullmatch(rf"[0-9a-fA-F]{{{length}}}", value),
            f"expected a {length}-character hexadecimal digest")
    return value.lower()


def identifier(value):
    require((type(value) is str and bool(value.strip())) or
            (type(value) is int and value > 0), "invalid run identifier")
    return str(value)


def plain_path(path, directory=False):
    path = Path(os.path.abspath(path))
    for parent in (path, *path.parents):
        if parent.exists() or parent.is_symlink():
            info = parent.lstat()
            require(not parent.is_symlink() and not getattr(info, "st_file_attributes", 0) & 0x400,
                    f"linked artifact/input path: {parent}")
    require(path.is_dir() if directory else path.is_file(), f"missing {'directory' if directory else 'file'}: {path}")
    return path


def digest(path):
    with plain_path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_json(path):
    return json.loads(plain_path(path).read_text(encoding="utf-8-sig"))


def git(root, *arguments):
    return subprocess.check_output(["git", "-C", str(root), *arguments],
                                   encoding="utf-8", errors="strict").strip()


def lock_hashes(root):
    return {name: digest(Path(root) / name) for name in LOCKS}


def assert_repository_state(root, commit):
    root = plain_path(root, directory=True)
    equal(Path(git(root, "rev-parse", "--show-toplevel")).resolve(), root.resolve(), "repository root")
    equal(git(root, "rev-parse", "--verify", "HEAD").lower(), commit, "repository HEAD")
    equal(git(root, "status", "--porcelain=v1", "--untracked-files=all"), "", "repository must be clean")
    return dict(root=str(root), head=commit, clean=True, lockfiles=lock_hashes(root))


def unique_file(root, name):
    matches = list(plain_path(root, directory=True).rglob(name))
    require(len(matches) == 1, f"expected exactly one {name}, found {len(matches)}")
    return plain_path(matches[0])


def expected_artifacts():
    rows = (
        ("pc-agent", "linux", "x86_64-unknown-linux-gnu", "release", "claw-pc-agent", 29360128, "pc-agent", "Advanced Micro Devices X86-64", "x86-64"),
        ("minimal", "linux", "x86_64-unknown-linux-gnu", "release", "claw-minimal", 19922944, "minimal", "Advanced Micro Devices X86-64", "x86-64"),
        ("linux-embedded-aarch64", "linux", "aarch64-unknown-linux-gnu", "embedded-release", "claw-linux-embedded-aarch64", 7340032, "linux-embedded", "AArch64", "aarch64"),
        ("pc-agent", "windows", "x86_64-pc-windows-msvc", "release", "claw-pc-agent.exe", 25165824, "pc-agent", "0x8664", "x86-64"),
        ("minimal", "windows", "x86_64-pc-windows-msvc", "embedded-release", "claw-minimal.exe", 7864320, "minimal", "0x8664", "x86-64"),
    )
    return [dict(EvidenceName="binary-size-" + ("windows-" if platform == "windows" else "") + variant,
                 Variant=variant, Platform=platform, Target=target, Profile=profile, ProfileDir=profile,
                 ArtifactFile=artifact, MaxBytes=limit, Features="--no-default-features --features " + feature,
                 Machine=machine, Architecture=architecture,
                 PackageExtension=".zip" if platform == "windows" else ".tar.gz")
            for variant, platform, target, profile, artifact, limit, feature, machine, architecture in rows]


def validate_runtime_package(path, package_hash, package_size, host_hash):
    path = plain_path(path)
    equal(digest(path), hex_value(package_hash), "runtime package SHA-256")
    equal(path.stat().st_size, package_size, "runtime package size")
    require(type(package_size) is int and package_size > 0, "runtime package must be non-empty")
    expected = {"bin/claw", "bin/claw-gateway", "lib/claw/libsqlite3.so.0", "lib/claw/libsqlite3.so"}
    seen = set()
    with tarfile.open(path, "r|gz") as archive:
        for member in archive:
            require(member.name in expected and member.name not in seen,
                    f"unexpected/duplicate runtime path: {member.name}")
            seen.add(member.name)
            if member.name == "lib/claw/libsqlite3.so":
                require(member.issym() and member.linkname == "libsqlite3.so.0", "invalid SQLite symlink")
                continue
            require(member.isfile() and member.size > 0, f"not a non-empty regular file: {member.name}")
            if member.name.startswith("bin/"):
                require(member.mode & 0o111 == 0o111, "runtime executable missing execute permissions")
            else:
                require(member.mode & 0o444 == 0o444, "SQLite library must be readable")
            if member.name == "bin/claw":
                with archive.extractfile(member) as stream:
                    equal(hashlib.file_digest(stream, "sha256").hexdigest(), hex_value(host_hash), "runtime host hash")
    equal(seen, expected, "runtime archive paths")


def run_identity(record):
    """Extract the typed fields shared by Actions, the CI summary and each binary."""
    return {name: field(record, name, int if name in ("runId", "runAttempt") else str)
            for name in ("runId", "runAttempt", "repository", "workflowPath", "workflowRef", "ref", "headSha")}


def valid_workflow(origin):
    """Check that the workflow belongs to this repository and exact Git ref."""
    return bool(origin["runId"] > 0 and origin["runAttempt"] > 0
                and re.fullmatch(r"[^/\s]+/[^/\s]+", origin["repository"])
                and re.fullmatch(r"refs/(heads|tags|pull)/[^/\s]\S*", origin["ref"])
                and re.fullmatch(r"[0-9a-f]{40}", origin["headSha"])
                and origin["workflowPath"] == ".github/workflows/quality.yml"
                and origin["workflowRef"] == f'{origin["repository"]}/{origin["workflowPath"]}@{origin["ref"]}')


def validate_quality_provenance(summary, commit, run_id):
    record = field(summary, "provenance", dict)
    origin = run_identity(record)
    require(valid_workflow(origin), "invalid quality workflow provenance")
    equal(identifier(origin["runId"]), identifier(run_id), "quality run ID")
    equal(origin["headSha"], commit, "quality provenance HEAD")
    equal(run_identity(summary), origin, "summary run provenance")
    workflow = field(summary, "workflow", dict)
    for key, name in (("path", "workflowPath"), ("ref", "workflowRef"), ("headSha", "headSha")):
        equal(field(workflow, key, str), origin[name], "summary workflow " + key)
    equal(field(record, "conclusion", str).lower(), "success", "quality conclusion")
    return record


def validate_quality_run_provenance(path, summary, commit, run_id):
    record = parse_evidence_json(plain_path(path).read_text(encoding="utf-8-sig"))
    equal(identifier(field(record, "runId")), identifier(run_id), "API run ID")
    for name in ("runAttempt", "repository", "workflowPath", "workflowRef", "ref"):
        equal(field(record, name, int if name == "runAttempt" else str), field(summary, name), "API " + name)
    equal(hex_value(field(record, "head_sha", str), 40), commit, "API HEAD")
    equal(field(record, "conclusion", str).lower(), "success", "API conclusion")
    return record


def matches_cargo_audit_version(reported, pin):
    """Accept the exact version from the standalone binary or Cargo subcommand."""
    return bool(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', pin)) and reported in (
        f'cargo-audit {pin}', f'cargo-audit-audit {pin}')


def matches_rust_version(value, executable):
    """Match the pinned compiler or Cargo version and optional build metadata."""
    if not isinstance(value, str) or value.splitlines() != [value]:
        return False
    return re.fullmatch(r'\s*' + re.escape(executable) + r'\s+'
                        + re.escape(RUST_VERSION) + r'(?:\s+\([^\r\n]*\))?\s*', value) is not None


def validate_binary_origin(manifest, origin, versions):
    """Bind both provenance copies and the binary build tools to a quality run."""
    equal(run_identity(manifest), origin, "binary run provenance")
    equal(run_identity(field(manifest, "provenance", dict)), origin, "nested binary run provenance")
    equal(field(manifest, "rustToolchain", str), RUST_VERSION, "artifact Rust pin")
    for name in ("rustc", "cargo"):
        value = field(manifest, name + "Version", str)
        require(matches_rust_version(value, name), "artifact version mismatch for " + name)
        if name in versions:
            equal(value, versions[name], "artifact " + name + " version")


def parse_evidence_json(text):
    """Reject ambiguous JSON fields and non-standard numeric constants."""
    def unique_object(pairs):
        values = dict(pairs)
        if len(values) != len(pairs):
            raise ValueError('duplicate JSON key')
        return values

    def invalid_number(value):
        raise ValueError(f'invalid JSON number {value}')

    return json.loads(text, object_pairs_hook=unique_object, parse_constant=invalid_number)


def read_binary_manifest(path):
    """Parse and hash the exact same downloaded bytes."""
    payload = plain_path(path).read_bytes()
    return parse_evidence_json(payload.decode("utf-8-sig")), hashlib.sha256(payload).hexdigest()


def audit_payload(path, expected_sha):
    """Return only the downloaded bytes bound to the Actions receipt."""
    payload = path.read_bytes()
    if hashlib.sha256(payload).hexdigest() != expected_sha:
        raise ValueError('SHA-256 mismatch')
    return payload


def cargo_audit_count(path, expected_sha):
    """Validate the downloaded report and its digest against the same bytes."""
    report = parse_evidence_json(audit_payload(path, expected_sha).decode('utf-8'))
    if not isinstance(report, dict) or 'error' in report:
        raise ValueError('expected a cargo-audit report without errors')
    findings = report.get('vulnerabilities')
    if not isinstance(findings, dict):
        raise ValueError('missing vulnerabilities object')
    found, count, items = findings.get('found'), findings.get('count'), findings.get('list')
    if type(found) is not bool or type(count) is not int or not isinstance(items, list):
        raise ValueError('invalid vulnerabilities.found, count or list')
    if count != len(items) or found != (count > 0):
        raise ValueError('inconsistent vulnerability counts')
    if not all(isinstance(item, dict) for item in items):
        raise ValueError('invalid vulnerabilities.list entry')
    return count


def validate_quality_build_metadata(summary):
    tools = field(summary, "toolchain", dict)
    versions = field(summary, "toolVersions", dict)
    runtime = field(summary, "runtimeVersions", dict)
    for source in (summary, tools, versions):
        equal(field(source, "rustToolchain", str), RUST_VERSION, "quality Rust toolchain")
    equal(field(tools, "rust", str), RUST_VERSION, "quality Rust version")
    for name in ("rustc", "cargo"):
        require(matches_rust_version(field(tools, name, str), name), name + " version mismatch")
    for name in ("rustc", "cargo"):
        for source in (versions, runtime):
            equal(field(source, name, str), tools[name], name + " version")
    audit = field(summary, "audit", dict)
    record = field(audit, "cargoAudit", dict)
    equal(field(record, "status", str), "passed", "cargoAudit status")
    equal(field(record, "conclusion", str), "success", "cargoAudit conclusion")
    equal(field(record, "exitCode", str), "0", "cargoAudit exit code")
    hex_value(field(record, "jsonSha256", str))
    cargo = record
    require(matches_cargo_audit_version(field(cargo, "version", str), CARGO_AUDIT_VERSION), "cargo-audit pin mismatch")
    for name in ("rustsecDbRevision", "rustsecDbTreeHash"):
        hex_value(field(cargo, name, str), 40)
    equal(field(audit, "conclusion", str), "success", "audit conclusion")
    equal(field(summary, "auditEvidenceErrors", list), [], "audit validation errors")
    for name in ("cargoAuditState", "cargoAuditStatus", "status", "cargoAuditEvidence"):
        if name in audit:
            require(field(audit, name, str).lower() in ("passed", "pass", "success", "verified", "ok"), name + " failed")
    if "version" in audit:
        require(field(audit, "version", str) in (CARGO_AUDIT_VERSION, cargo["version"]), "audit version mismatch")
    return tools, audit


def validate_ci_gates(quality_root, summary):
    """Require a full set of passing job and category records from this CI run."""
    jobs = field(summary, "jobs", dict)
    jobs_path = unique_file(quality_root, "jobs.json")
    equal(jobs_path.parent, quality_root, "jobs.json directory")
    recorded = parse_evidence_json(jobs_path.read_text(encoding="utf-8-sig"))
    require(recorded == jobs, "jobs.json disagrees with summary")
    equal(set(jobs), CI_REQUIRED_JOBS, "CI hard gate jobs")
    for name, job in jobs.items():
        equal(field(job, "result", str), "success", name + " job")
    for key in ("applicableGates", "evidencedGates"):
        equal(field(summary, key, int), len(jobs), key)
    equal(field(summary, "evidenceCoverage"), 100, "CI evidence coverage")

    categories = field(summary, "categories", list)
    equal(len(categories), len(CI_CATEGORIES), "CI category count")
    equal({field(row, "name", str) for row in categories}, set(CI_CATEGORIES), "CI categories")
    for row in categories:
        name = row["name"]
        equal(field(row, "status", str), "Pass", name + " status")
        equal(field(row, "weight", int), CI_CATEGORIES[name][0], name + " weight")


def validate_audit_evidence(quality_root, summary, audit):
    """Bind the cargo audit conclusion to the uploaded report and Actions outputs."""
    jobs = summary["jobs"]
    security = field(jobs["security"], "outputs", dict)
    for name, outputs in (("rustc", security), ("cargo", security)):
        equal(field(outputs, name + "_version", str), summary["toolchain"][name], name + " Actions version")
    record = audit["cargoAudit"]
    metadata = {k: v for k, v in record.items() if k not in ("status", "conclusion")}
    require(field(audit, "cargo", dict) == metadata, "conflicting audit metadata for cargoAudit")
    expected = record["jsonSha256"]
    for suffix in ("JsonSha256", "JsonDigest"):
        equal(field(summary, "cargoAudit" + suffix, str), expected, "cargoAudit" + suffix)
    equal(field(summary, "cargoAuditExitCode", str), "0", "cargoAuditExitCode")
    equal(field(security, "cargo_audit_json_sha256", str), expected, "cargo_audit hash")
    equal(field(security, "cargo_audit_exit_code", str), "0", "cargo_audit exit code")
    path = unique_file(quality_root, "cargo-audit.json")
    equal(path.parent, quality_root / "audits", "audit report directory")
    equal(cargo_audit_count(path, expected), 0, "cargo-audit vulnerability count")

    cargo = audit["cargoAudit"]
    for source in (summary, audit):
        equal(field(source, "cargoAuditEvidence", str), "passed", "cargoAuditEvidence")
        equal(field(source, "cargoAuditVersion", str), CARGO_AUDIT_VERSION, "cargoAuditVersion")
        equal(field(source, "cargoAuditReportedVersion", str), cargo["version"], "cargoAuditReportedVersion")
        for key in ("rustsecDbRevision", "rustsecDbTreeHash"):
            equal(field(source, key, str), cargo[key], key)
    equal(field(audit, "cargoAuditJsonSha256", str), cargo["jsonSha256"], "cargoAuditJsonSha256")
    for name in ("runtimeVersions", "toolVersions"):
        equal(field(field(summary, name, dict), "cargoAudit", str), cargo["version"], name + " cargoAudit")
    equal(field(security, "cargo_audit_state", str), "passed", "cargo_audit_state")
    equal(field(security, "cargo_audit_version", str), cargo["version"], "cargo_audit_version")
    equal(field(security, "rustsec_db_revision", str), cargo["rustsecDbRevision"], "rustsec_db_revision")
    equal(field(security, "rustsec_db_tree_sha256", str), cargo["rustsecDbTreeHash"], "rustsec_db_tree_sha256")
    equal(field(summary, "rustSecDbRevision", str), cargo["rustsecDbRevision"], "rustSecDbRevision")
    equal(field(summary, "rustsecDbTreeSha256", str), cargo["rustsecDbTreeHash"], "rustsecDbTreeSha256")


def validate_quality_evidence(quality_root, binary_root, commit, repo_root, run_id):
    summary_path = unique_file(quality_root, "summary.json")
    summary = parse_evidence_json(summary_path.read_text(encoding="utf-8-sig"))
    equal(field(summary, "schemaVersion", int), 3, "quality schema")
    provenance = validate_quality_provenance(summary, commit, run_id)
    origin = run_identity(provenance)
    tools, audit = validate_quality_build_metadata(summary)
    validate_ci_gates(summary_path.parent, summary)
    validate_audit_evidence(summary_path.parent, summary, audit)
    equal(field(summary, "status", str), "VERIFIED", "quality status")
    for name in ("auditProvenanceComplete", "releaseEligible", "provenanceIntegrity", "repositoryIntegrity", "artifactIntegrity"):
        equal(field(summary, name, bool), True, name)
    equal(field(summary, "dirty", bool), False, "dirty")
    equal(field(summary, "score", int), 100, "score")
    for name in ("commit", "checkedOutCommit"):
        equal(field(summary, name, str), commit, name)
    equal(field(summary, "artifactValidationErrors", list), [], "artifact validation errors")
    locks = lock_hashes(repo_root)
    for name, value in locks.items():
        equal(hex_value(field(field(summary, "lockfiles", dict), name, str)), value, "quality lock " + name)
    entries = field(summary, "binaryArtifacts", list)
    specs = expected_artifacts()
    equal(len(entries), len(specs), "summary artifact count")
    equal(len(list(Path(binary_root).rglob("artifact-manifest.json"))), len(specs), "binary manifest count")
    records = []
    for spec in specs:
        directories = [p for p in Path(binary_root).rglob(spec["EvidenceName"]) if p.is_dir() and (p / "artifact-manifest.json").is_file()]
        require(len(directories) == 1, "missing/duplicate artifact directory " + spec["EvidenceName"])
        directory = plain_path(directories[0], directory=True)
        manifest_path = directory / "artifact-manifest.json"
        manifest, manifest_hash = read_binary_manifest(manifest_path)
        equal(field(manifest, "schemaVersion", int), 1, "manifest schema")
        for name in ("Variant", "Platform", "Target", "Profile", "ProfileDir", "Features", "ArtifactFile", "Machine", "Architecture"):
            equal(field(manifest, name[0].lower() + name[1:], str), spec[name], spec["EvidenceName"] + " " + name)
        equal(field(manifest, "commit", str), commit, "artifact commit")
        validate_binary_origin(manifest, origin, tools)
        for name, value in locks.items():
            equal(hex_value(field(field(manifest, "lockfiles", dict), name, str)), value, "artifact lock " + name)
        binary = plain_path(directory / spec["ArtifactFile"])
        hashed, size = digest(binary), binary.stat().st_size
        equal(hex_value(field(manifest, "artifactSha256", str)), hashed, "artifact hash")
        equal(field(manifest, "sizeBytes", int), size, "artifact size")
        equal(field(manifest, "maxBytes", int), spec["MaxBytes"], "artifact budget")
        require(0 < size <= spec["MaxBytes"], "binary size out of budget")
        matches = [row for row in entries if isinstance(row, dict) and row.get("evidenceArtifact") == spec["EvidenceName"]]
        require(len(matches) == 1, "missing/duplicate summary artifact " + spec["EvidenceName"])
        entry = matches[0]
        equal(field(entry, "manifestSha256", str), manifest_hash, "manifest SHA-256")
        validate_binary_origin(entry, origin, tools)
        equal(run_identity(field(entry, "manifestProvenance", dict)), origin, "summary manifest provenance")
        for name in ("schemaVersion", "variant", "platform", "features", "artifactFile", "target", "profile", "profileDir",
                     "commit", "machine", "architecture", "sizeBytes", "maxBytes", "lockfiles"):
            equal(field(entry, name, type(manifest[name])), manifest[name], "summary artifact " + name)
        for name in ("artifactSha256", "downloadedSha256"):
            equal(hex_value(field(entry, name, str)), hashed, "summary " + name)
        equal(field(entry, "downloadedSizeBytes", int), size, "downloaded size")
        equal(field(entry, "validated", bool), True, "artifact validated")
        runtime_path, runtime_hash, runtime_size = None, None, None
        if spec["Variant"] == "linux-embedded-aarch64":
            runtime_name = "claw-linux-embedded-aarch64-runtime.tar.gz"
            equal(field(manifest, "runtimePackageFile", str), runtime_name, "runtime filename")
            runtime_path = directory / runtime_name
            runtime_hash = hex_value(field(manifest, "runtimePackageSha256", str))
            runtime_size = field(manifest, "runtimePackageSizeBytes", int)
            validate_runtime_package(runtime_path, runtime_hash, runtime_size, hashed)
            equal(field(entry, "runtimePackageFile", str), runtime_name, "summary runtime filename")
            for name in ("runtimePackageSha256", "downloadedRuntimePackageSha256"):
                equal(hex_value(field(entry, name, str)), runtime_hash, name)
            for name in ("runtimePackageSizeBytes", "downloadedRuntimePackageSizeBytes"):
                equal(field(entry, name, int), runtime_size, name)
        records.append(dict(Spec=spec, Directory=directory, ManifestPath=manifest_path, Manifest=manifest,
                            ManifestHash=manifest_hash,
                            BinaryPath=binary, SourceHash=hashed, SourceSize=size, RuntimePackagePath=runtime_path,
                            RuntimePackageHash=runtime_hash, RuntimePackageSize=runtime_size))
    return dict(Summary=summary, SummaryPath=summary_path, Provenance=provenance, Toolchain=tools,
                Audit=audit, Lockfiles=locks, Records=records)


def pe_info(path):
    data = plain_path(path).read_bytes()
    require(len(data) >= 64 and data[:2] == b"MZ", "not a PE image")
    offset = struct.unpack_from("<I", data, 0x3c)[0]
    require(offset + 24 < len(data) and data[offset:offset + 4] == b"PE\0\0", "invalid PE header")
    machine = struct.unpack_from("<H", data, offset + 4)[0]
    require(machine == 0x8664, "expected x64 PE machine 0x8664")
    optional = offset + 24
    optional_size = struct.unpack_from("<H", data, offset + 20)[0]
    require(optional_size >= 112 and optional + optional_size <= len(data), "truncated optional PE header")
    equal(struct.unpack_from("<H", data, optional)[0], 0x20b, "PE32+ magic")
    directories = struct.unpack_from("<I", data, optional + 108)[0]
    certificate = 0
    if directories > 4:
        require(optional_size >= 152, "truncated PE certificate directory")
        certificate = struct.unpack_from("<I", data, optional + 148)[0]
    return dict(Machine=f"0x{machine:04X}", Architecture="x86-64", Signed=certificate > 0,
                SizeOfStackReserve=struct.unpack_from("<Q", data, optional + 72)[0])


def copy_exclusive(source, destination):
    source, destination = plain_path(source), Path(destination)
    with source.open("rb") as reader, destination.open("xb") as writer:
        shutil.copyfileobj(reader, writer)
    equal(digest(destination), digest(source), "copied artifact hash")
    return destination


def artifact_record(path, kind, source, **metadata):
    return dict(Name=path.name, Path=path, Kind=kind, Sha256=digest(path), SizeBytes=path.stat().st_size,
                SourceArtifact=source.name, SourceArtifactSha256=digest(source),
                SourceSizeBytes=source.stat().st_size, Signed=False, **metadata)


def add_archive(record, root, staging_root=None):
    spec = record["Spec"]
    equal(digest(record["BinaryPath"]), record["SourceHash"], "source binary changed before packaging")
    equal(record["BinaryPath"].stat().st_size, record["SourceSize"], "source binary size changed before packaging")
    equal(digest(record["ManifestPath"]), record["ManifestHash"], "source manifest changed before packaging")
    destination = Path(root) / f"claw-{spec['Variant']}-{spec['Target']}{spec['PackageExtension']}"
    if record["RuntimePackagePath"]:
        validate_runtime_package(record["RuntimePackagePath"], record["RuntimePackageHash"],
                                 record["RuntimePackageSize"], record["SourceHash"])
        copy_exclusive(record["RuntimePackagePath"], destination)
        equal(digest(destination), record["RuntimePackageHash"], "runtime package copy hash")
    else:
        require(not destination.exists(), "candidate archive already exists")
        if spec["Platform"] == "linux":
            # Windows staging files do not carry the Linux executable bit.
            with tarfile.open(destination, "x:gz") as archive:
                archive.add(record["BinaryPath"], arcname=spec["ArtifactFile"], recursive=False,
                            filter=lambda member: member.replace(mode=0o755, deep=False))
                archive.add(record["ManifestPath"], arcname="artifact-manifest.json", recursive=False,
                            filter=lambda member: member.replace(mode=0o644, deep=False))
        else:
            with zipfile.ZipFile(destination, "x", compression=zipfile.ZIP_DEFLATED) as archive:
                archive.write(record["BinaryPath"], arcname=spec["ArtifactFile"])
                archive.write(record["ManifestPath"], arcname="artifact-manifest.json")
        require(destination.stat().st_size <= spec["MaxBytes"], "CLI package exceeds size budget")
    equal(digest(record["BinaryPath"]), record["SourceHash"], "source binary changed during packaging")
    equal(digest(record["ManifestPath"]), record["ManifestHash"], "source manifest changed during packaging")
    return artifact_record(destination, "cli", record["BinaryPath"],
                           **{name: spec[name] for name in ("Platform", "Target", "Profile", "Machine", "Architecture")})


def validate_sbom_tool_versions(path, index, summary):
    tools = read_json(path)
    for name, pin in TOOL_PINS.items():
        require(re.search(rf"(?<![0-9]){re.escape(pin)}(?![0-9])", field(tools, name, str)), name + " pin mismatch")
    hashes = {}
    for name in TOOL_HASHES:
        binary = field(field(tools, "binaries", dict), name, dict)
        field(binary, "command", str)
        hashes[name] = hex_value(field(binary, "sha256", str))
        equal(hashes[name], digest(field(binary, "path", str)), name + " actual hash")
    for name in TOOL_HASHES:
        equal(hashes[name], hex_value(field(field(field(index, "tools", dict), "binarySha256", dict), name, str)), name + " index hash")
    return tools


def manifest_hashes(root):
    root = Path(root)
    return {name: dict(sha256=digest(root / name), sizeBytes=(root / name).stat().st_size)
            for name in _GENERATOR.discover_inputs(root) if name != 'Cargo.toml' and name.endswith('/Cargo.toml')}


def compliance_metadata(root, staging, commit, locks):
    assert_repository_state(root, commit)
    manifests = manifest_hashes(root)
    output = Path(staging) / "compliance"
    generator = plain_path(Path(root) / "scripts/generate-release-compliance.py")
    subprocess.run([sys.executable, "-B", str(generator), "--root", str(root), "--staging-dir", str(output)], check=True)
    files = [dict(Name=name, Path=plain_path(output / name), Sha256=digest(output / name),
                  SizeBytes=(output / name).stat().st_size) for name in _GENERATOR.OUTPUT_NAMES]
    index = read_json(output / "sbom-index.json")
    equal(field(index, "schemaVersion", int), 1, "SBOM schema")
    equal(field(index, "project", str), "fsq-claw", "SBOM project")
    equal(field(index, "head", str), commit, "SBOM HEAD")
    equal(field(index, "repositoryStable", bool), True, "SBOM repository stability")
    equal(hex_value(field(index, "cargoLockSha256", str)), locks[LOCKS[0]], "SBOM lock hash")
    for name in ("initialRepository", "finalRepository"):
        record = field(index, name, dict)
        equal(field(record, "clean", bool), True, "SBOM clean state")
        equal(field(record, "statusCount", int), 0, "SBOM dirty count")
        equal(field(record, "status", list), [], "SBOM status")
        equal(hex_value(field(record, "head", str), 40), commit, "SBOM snapshot HEAD")
    inputs = field(index, "inputs", dict)
    equal(field(inputs, "stable", bool), True, "SBOM inputs stable")
    initial, final = field(inputs, "initial", dict), field(inputs, "final", dict)
    paths = {"Cargo.toml", LOCKS[0], "about.toml", "LICENSE", *manifests}
    if (Path(root) / ".cargo/config.toml").is_file():
        paths.add(".cargo/config.toml")
    equal(set(initial), paths, "complete SBOM input set")
    equal(set(final), paths, "complete final SBOM input set")
    for name in paths:
        expected = dict(sha256=digest(Path(root) / name), sizeBytes=(Path(root) / name).stat().st_size)
        for snapshot in (initial, final):
            record = field(snapshot, name, dict)
            equal(hex_value(field(record, "sha256", str)), expected["sha256"], "SBOM input hash " + name)
            equal(field(record, "sizeBytes", int), expected["sizeBytes"], "SBOM input size " + name)
    require(field(index, "sourceDateEpoch", int) >= 0, "invalid source epoch")
    tools = field(index, "tools", dict)
    for name, pin in TOOL_PINS.items():
        require(re.search(rf"(?<![0-9]){re.escape(pin)}(?![0-9])", field(tools, name, str)), "SBOM tool pin " + name)
    for name in TOOL_HASHES:
        equal(hex_value(field(field(index, "toolBinaries", dict), name, str)),
              hex_value(field(field(tools, "binarySha256", dict), name, str)), "SBOM tool hash " + name)
    artifacts = field(index, "artifacts", list)
    equal(len(artifacts), 3, "SBOM non-index artifact count")
    for record in files:
        if record["Name"] == "sbom-index.json":
            continue
        entries = [row for row in artifacts if isinstance(row, dict) and any(row.get(k) == record["Name"] for k in ("file", "name", "path"))]
        require(len(entries) == 1, "missing/duplicate SBOM artifact " + record["Name"])
        hashes = [entries[0][key] for key in ("sha256", "sha", "hash", "artifactSha256") if key in entries[0]]
        require(hashes, "missing SBOM artifact hash")
        equal(hex_value(hashes[0]), record["Sha256"], "SBOM artifact hash")
    assert_repository_state(root, commit)
    equal(manifest_hashes(root), manifests, "workspace manifests changed during compliance generation")
    license_input = initial["LICENSE"]
    files.append(dict(Name="LICENSE", Path=Path(root) / "LICENSE",
                      Sha256=license_input["sha256"], SizeBytes=license_input["sizeBytes"]))
    size = sum(row["SizeBytes"] for row in files)
    require(size <= 16 * 1024**2, "metadata exceeds 16 MiB")
    return dict(Index=index, Files=files, SizeBytes=size, CrateManifestHashes=manifests)


def write_candidate_manifest(output, commit, run_id, evidence, artifacts, metadata):
    index = metadata["Index"]
    payload = sum(row["SizeBytes"] for row in artifacts) + metadata["SizeBytes"]
    specs = expected_artifacts()
    # Keep the schema-1 CLI ceilings for readers that predate per-target budgets.
    manifest = dict(schemaVersion=1, candidateType="release-candidate", published=False,
        publicationEligible=False, qualityRunId=run_id, qualityEvidenceSchemaVersion=evidence["Summary"]["schemaVersion"],
        commit=commit, checkedOutCommit=commit, rustToolchain=RUST_VERSION, provenance=evidence["Provenance"],
        qualityRunProvenance=evidence["ApiProvenance"], toolchain=evidence["Toolchain"], audit=evidence["Audit"],
        lockfiles=evidence["Lockfiles"], compliance={name: index[name] for name in (
            "head", "cargoLockSha256", "sourceDateEpoch", "initialRepository",
            "finalRepository", "repositoryStable", "inputs", "tools")}, artifacts=[], metadata={},
        limits=dict(cliPcAgentBytes=max(row["MaxBytes"] for row in specs if row["Variant"] == "pc-agent"),
                    cliMinimalBytes=max(row["MaxBytes"] for row in specs if row["Variant"] == "minimal"),
                    binaryBytes={row["EvidenceName"]: row["MaxBytes"] for row in specs},
                    metadataBytes=16777216, totalBytes=134217728), totalSizeBytes=payload)
    manifest["compliance"]["crateManifests"] = metadata["CrateManifestHashes"]
    for row in artifacts:
        item = {name[0].lower() + name[1:]: row[name] for name in (
            "Name", "Kind", "Platform", "Target", "Profile", "Machine", "Architecture",
            "SourceArtifact", "SourceArtifactSha256", "SourceSizeBytes", "Signed")}
        item.update(packageFile=row["Name"], packageSha256=row["Sha256"], packageSizeBytes=row["SizeBytes"])
        manifest["artifacts"].append(item)
    for name, prefix in METADATA_FILES.items():
        manifest["metadata"][prefix + "File"] = name
        manifest["metadata"][prefix + "Sha256"] = next(row["Sha256"] for row in metadata["Files"] if row["Name"] == name)
    manifest["metadata"]["sizeBytes"] = metadata["SizeBytes"]
    for _ in range(16):
        encoded = (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
        total = payload + len(encoded)
        if manifest["totalSizeBytes"] == total:
            break
        manifest["totalSizeBytes"] = total
    else:
        raise ValueError("candidate manifest size did not converge")
    require(total <= 128 * 1024**2, "candidate including manifest exceeds 128 MiB")
    destination = Path(output) / "release-candidate-manifest.json"
    with destination.open("xb") as stream:
        stream.write(encoded)
    equal(destination.stat().st_size + payload, total, "candidate final size")
    return destination


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("quality-evidence-root", "binary-evidence-root", "expected-commit"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--output-root")
    parser.add_argument("--quality-run-id", default="local-validation")
    parser.add_argument("--quality-run-provenance-path")
    parser.add_argument("--sbom-tool-versions-path")
    parser.add_argument("--repository-root", default=str(ROOT))
    parser.add_argument("--validate-only", action="store_true")
    args = parser.parse_args(argv)
    commit = hex_value(args.expected_commit, 40)
    identifier(args.quality_run_id)
    root = plain_path(args.repository_root, directory=True)
    assert_repository_state(root, commit)
    evidence = validate_quality_evidence(args.quality_evidence_root, args.binary_evidence_root, commit, root, args.quality_run_id)
    if args.quality_run_provenance_path:
        evidence["ApiProvenance"] = validate_quality_run_provenance(args.quality_run_provenance_path, evidence["Provenance"], commit, args.quality_run_id)
    else:
        require(args.validate_only, "quality-run-provenance-path is required for assembly")
    if args.validate_only:
        print("Evidence validated.")
        return 0
    require(args.output_root, "output-root is required for assembly")
    output = Path(os.path.abspath(args.output_root))
    # Check the nearest existing parent before creating any candidate output.
    ancestor = output
    while not ancestor.exists():
        ancestor = ancestor.parent
    plain_path(ancestor, directory=True)
    require(not output.exists() or (output.is_dir() and not any(output.iterdir())), "output-root must be empty")
    output.mkdir(parents=True, exist_ok=True)
    staging = output / ".staging"
    staging.mkdir()
    # On failure preserve the exact partial outputs for diagnosis; never clear
    # an arbitrary output directory or follow a user-selected cleanup path.
    sbom = args.sbom_tool_versions_path or os.environ.get("RC_SBOM_TOOL_VERSIONS")
    sbom = sbom or str(Path(args.quality_run_provenance_path).with_name("rc-sbom-tool-versions.json"))
    packages = [add_archive(record, output) for record in evidence["Records"]]
    metadata = compliance_metadata(root, staging, commit, evidence["Lockfiles"])
    validate_sbom_tool_versions(sbom, metadata["Index"], evidence["Summary"])
    for source, name, kind in ((args.quality_run_provenance_path, "quality-run-provenance.json", "provenance"),
                               (sbom, "sbom-tool-versions.json", "tooling")):
        source = plain_path(source)
        destination = copy_exclusive(source, output / name)
        packages.append(artifact_record(destination, kind, source, Platform="evidence", Target="evidence",
                                       Profile="none", Machine="n/a", Architecture="n/a"))
    for row in metadata["Files"]:
        destination = copy_exclusive(row["Path"], output / row["Name"])
        equal(digest(destination), row["Sha256"], "candidate metadata SHA-256 " + row["Name"])
    assert_repository_state(root, commit)
    print("Release-candidate manifest:", write_candidate_manifest(output, commit, args.quality_run_id, evidence, packages, metadata))
    # Remove only this run's newly created staging directory, after all outputs
    # have been copied and validated. Failed candidates retain their diagnosis.
    for path in staging.rglob('*'):
        plain_path(path, directory=path.is_dir())
    plain_path(staging, directory=True)
    shutil.rmtree(staging)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError, tarfile.TarError) as error:
        print(str(error), file=sys.stderr)
        raise SystemExit(1)
