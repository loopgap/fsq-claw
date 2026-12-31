"""Release evidence and archive regressions, without a shell or external tools."""
import argparse
import copy
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("quality_ci", ROOT / "scripts/quality-ci.py")
ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci)
promotion = ci.load("promote-release-candidate")
COMMIT = "a" * 40


def write_json(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def runtime_archive(path, fault=""):
    with tarfile.open(path, "w:gz", format=tarfile.GNU_FORMAT) as archive:
        names = ["bin/claw", "bin/claw-gateway", "lib/claw/libsqlite3.so.0"]
        if fault == "duplicate":
            names.append("bin/claw")
        for name in names:
            if fault == "missing library" and name == "lib/claw/libsqlite3.so.0":
                continue
            entry = tarfile.TarInfo("../bin/claw" if fault == "invalid path" and name == "bin/claw" else name)
            data = name.encode()
            entry.size, entry.mode = len(data), 0o755
            if fault == "not executable" and name.startswith("bin/"):
                entry.mode = 0o644
            archive.addfile(entry, io.BytesIO(data))
        link = tarfile.TarInfo("lib/claw/libsqlite3.so")
        link.type = tarfile.SYMTYPE
        link.linkname = "../../outside" if fault == "wrong symlink" else "libsqlite3.so.0"
        archive.addfile(link)


class PromotionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        (ROOT / '.tmp').mkdir(exist_ok=True)

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=ROOT / ".tmp")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.quality, self.binary = self.root / "quality", self.root / "binary"
        self.quality.mkdir()
        self.binary.mkdir()
        self.repo = self.root / "repo"
        (self.repo / "crates/claw-gui").mkdir(parents=True)
        for name in promotion.LOCKS:
            (self.repo / name).write_text(name, encoding="utf-8")
        self.locks = promotion.lock_hashes(self.repo)
        provenance = dict(runId=12345, runAttempt=1, repository="example/repo", headSha=COMMIT,
                          workflowPath=".github/workflows/quality.yml", ref="refs/heads/main",
                          workflowRef="example/repo/.github/workflows/quality.yml@refs/heads/main")
        for spec in promotion.expected_artifacts():
            directory = self.binary / spec["EvidenceName"]
            directory.mkdir()
            binary = directory / spec["ArtifactFile"]
            binary.write_bytes(b"bin/claw")
            manifest = {name[0].lower() + name[1:]: spec[name] for name in (
                "Variant", "Platform", "Target", "Profile", "ProfileDir", "Features", "ArtifactFile", "Machine", "Architecture", "MaxBytes")}
            manifest.update(schemaVersion=1, commit=COMMIT, rustToolchain="1.100.1", lockfiles=self.locks,
                            rustcVersion="rustc 1.100.1", cargoVersion="cargo 1.100.1", provenance=provenance, **provenance,
                            artifactSha256=promotion.digest(binary), sizeBytes=binary.stat().st_size)
            if spec["Variant"] == "linux-embedded-aarch64":
                package = directory / "claw-linux-embedded-aarch64-runtime.tar.gz"
                runtime_archive(package)
                runtime = dict(runtimePackageFile=package.name, runtimePackageSha256=promotion.digest(package),
                               runtimePackageSizeBytes=package.stat().st_size)
                manifest.update(runtime)
            write_json(directory / "artifact-manifest.json", manifest)
        self.create_ci_evidence(provenance)

    def create_ci_evidence(self, provenance):
        audits = self.root / "audit-input"
        audits.mkdir()
        write_json(audits / "cargo-audit.json", dict(vulnerabilities=dict(found=False, count=0, list=[])))
        needs = {name: dict(result="success", outputs={}) for name in (
            "test", "gui", "gateway-and-embodied", "recovery-contracts", "formal-models", "security", "binary-size",
            "windows-binary-size", "hardware-contracts", "fmt", "clippy", "rustdoc", "repository-hygiene", "governance")}
        needs["security"]["outputs"] = dict(
            cargo_audit_state="passed", cargo_audit_version="cargo-audit 0.22.1", cargo_audit_exit_code="0",
            cargo_audit_json_sha256=ci.digest(audits / "cargo-audit.json"), rustsec_db_revision=COMMIT,
            rustsec_db_tree_sha256="b" * 40, rustc_version="rustc 1.100.1", cargo_version="cargo 1.100.1")
        environment = dict(NEEDS_JSON=json.dumps(needs), GITHUB_SHA=COMMIT, GITHUB_RUN_ID=str(provenance["runId"]),
                           GITHUB_RUN_ATTEMPT=str(provenance["runAttempt"]), GITHUB_REPOSITORY=provenance["repository"],
                           GITHUB_REF=provenance["ref"], GITHUB_WORKFLOW_REF=provenance["workflowRef"],
                           RUST_TOOLCHAIN=ci.RUST_VERSION, CARGO_AUDIT_VERSION="0.22.1")
        args = argparse.Namespace(needs_json="-", binary_evidence_dir=self.binary,
                                  audit_evidence_dir=audits, output_dir=self.quality)
        with patch.dict(os.environ, environment, clear=True), patch.object(ci, "ROOT", self.repo), \
                patch.object(ci, "_git_output", side_effect=[(0, ""), (0, COMMIT)]):
            self.assertEqual(ci.ci_summary(args), 0)
        self.summary = promotion.read_json(self.quality / "summary.json")
        self.assertTrue(self.summary["releaseEligible"])

    def save_summary(self):
        write_json(self.quality / "summary.json", self.summary)

    def validate(self):
        return promotion.validate_quality_evidence(self.quality, self.binary, COMMIT, self.repo, "12345")

    def test_valid_evidence_and_all_archive_contents(self):
        evidence = self.validate()
        output = self.root / "output"
        output.mkdir()
        for record in evidence["Records"]:
            row = promotion.add_archive(record, output)
            spec = record["Spec"]
            if spec["Variant"] == "linux-embedded-aarch64":
                self.assertEqual(promotion.digest(row["Path"]), record["RuntimePackageHash"])
            elif spec["Platform"] == "linux":
                with tarfile.open(row["Path"]) as archive:
                    self.assertEqual(set(archive.getnames()), {spec["ArtifactFile"], "artifact-manifest.json"})
                    self.assertEqual(archive.getmember(spec["ArtifactFile"]).mode, 0o755)
                    self.assertEqual(archive.getmember("artifact-manifest.json").mode, 0o644)
                    for source in (record["BinaryPath"], record["ManifestPath"]):
                        with archive.extractfile(source.name) as stream:
                            self.assertEqual(stream.read(), source.read_bytes())
            else:
                with zipfile.ZipFile(row["Path"]) as archive:
                    self.assertEqual(set(archive.namelist()), {spec["ArtifactFile"], "artifact-manifest.json"})

    def test_candidate_includes_license_bound_to_compliance_inputs(self):
        for name in ("Cargo.toml", "crates/claw-gui/Cargo.toml", "about.toml"):
            (self.repo / name).write_bytes(b"# fixture\n")
        license_path = self.repo / "LICENSE"
        license_path.write_bytes(b"project license\n")
        generator = self.repo / "scripts/generate-release-compliance.py"
        generator.parent.mkdir()
        generator.touch()
        api = self.root / "api.json"
        write_json(api, dict(self.summary["provenance"], head_sha=COMMIT))
        tools = self.root / "tools.json"
        hashes = {name: promotion.digest(generator) for name in promotion.TOOL_HASHES}
        binaries = {name: dict(command=name, path=str(generator), sha256=value) for name, value in hashes.items()}
        write_json(tools, dict(promotion.TOOL_PINS, binaries=binaries))

        def generate(command, *, check):
            self.assertTrue(check)
            output = Path(command[-1])
            output.mkdir()
            artifacts = []
            for name in ("rust.cdx.json", "THIRD_PARTY_LICENSES.html", "license-manifest.json"):
                (output / name).write_bytes(b"{}")
                artifacts.append(dict(name=name, sha256=promotion.digest(output / name)))
            inputs = promotion._GENERATOR.input_summary(self.repo, promotion._GENERATOR.discover_inputs(self.repo))
            snapshot = dict(head=COMMIT, clean=True, statusCount=0, status=[])
            write_json(output / "sbom-index.json", dict(
                schemaVersion=1, project="fsq-claw", head=COMMIT, repositoryStable=True, sourceDateEpoch=1,
                cargoLockSha256=self.locks["Cargo.lock"], initialRepository=snapshot, finalRepository=snapshot,
                inputs=dict(initial=inputs, final=inputs, stable=True), artifacts=artifacts,
                tools=dict(promotion.TOOL_PINS, binarySha256=hashes), toolBinaries=hashes))

        output = self.root / "candidate"
        args = ["--repository-root", str(self.repo), "--expected-commit", COMMIT, "--quality-run-id", "12345",
                "--quality-evidence-root", str(self.quality), "--binary-evidence-root", str(self.binary),
                "--quality-run-provenance-path", str(api), "--sbom-tool-versions-path", str(tools),
                "--output-root", str(output)]
        with patch.object(promotion, "assert_repository_state"), patch.object(promotion.subprocess, "run", generate):
            self.assertEqual(promotion.main(args), 0)
            manifest = promotion.read_json(output / "release-candidate-manifest.json")
            self.assertEqual(manifest["limits"]["binaryBytes"], {
                "binary-size-pc-agent": 29360128, "binary-size-minimal": 19922944,
                "binary-size-linux-embedded-aarch64": 7340032,
                "binary-size-windows-pc-agent": 25165824, "binary-size-windows-minimal": 7864320,
            })
            self.assertEqual(manifest["limits"]["cliPcAgentBytes"], 29360128)
            self.assertEqual(manifest["limits"]["cliMinimalBytes"], 19922944)
            self.assertEqual(manifest["metadata"]["projectLicenseFile"], "LICENSE")
            self.assertEqual(manifest["metadata"]["projectLicenseSha256"], promotion.digest(license_path))
            self.assertEqual((output / "LICENSE").read_bytes(), license_path.read_bytes())
            metadata_size = sum((output / name).stat().st_size for name in promotion.METADATA_FILES)
            self.assertEqual(manifest["metadata"]["sizeBytes"], metadata_size)
            self.assertEqual(manifest["totalSizeBytes"], sum(path.stat().st_size for path in output.iterdir()))

            # Change the source between SBOM verification and copying into the bundle.
            changed = self.root / "changed"
            args[-1] = str(changed)
            with patch.object(promotion, "validate_sbom_tool_versions", side_effect=lambda *_: license_path.write_bytes(b"changed")):
                with self.assertRaisesRegex(ValueError, "candidate metadata SHA-256 LICENSE"):
                    promotion.main(args)
            self.assertFalse((changed / "release-candidate-manifest.json").exists())

    def test_summary_mutations_fail_closed(self):
        valid = copy.deepcopy(self.summary)
        mutations = [(name, value) for name, value in (
            ("schemaVersion", 2), ("score", 99), ("score", True), ("dirty", True), ("commit", "b" * 40),
            ("checkedOutCommit", "b"*40), ("releaseEligible", False), ("artifactIntegrity", False),
            ("runId", 12346), ("runAttempt", 2), ("runAttempt", True), ("ref", "refs/heads/other"),
            ("headSha", "b"*40), ("rustToolchain", "1.99.1"),
            ("repositoryIntegrity", False), ("auditProvenanceComplete", False), ("status", "UNVERIFIED"),
            ("provenanceIntegrity", False), ("applicableGates", 12), ("evidencedGates", 12), ("evidenceCoverage", 99.99),
            ("categories", []), ("categories", valid["categories"][:-1]),
            ("artifactValidationErrors", ["failed"]), ("binaryArtifacts", []))]
        for name, value in mutations:
            with self.subTest(name=name, value=value):
                self.summary = copy.deepcopy(valid)
                self.summary[name] = value
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_candidate_requires_all_ci_categories_with_passing_status_and_correct_weight(self):
        categories = self.summary["categories"]
        for key, value in (("status", "Fail"), ("status", "Unverified"), ("name", "Recovery"), ("weight", 10)):
            with self.subTest(key=key, value=value):
                self.summary["categories"] = copy.deepcopy(categories)
                security = next(row for row in self.summary["categories"] if row["name"] == "Security")
                security[key] = value
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_candidate_rejects_missing_failed_or_inconsistent_hard_gate_jobs(self):
        valid = copy.deepcopy(self.summary)
        for result in ("failure", "skipped", "cancelled", None):
            with self.subTest(result=result):
                self.summary = copy.deepcopy(valid)
                jobs = self.summary["jobs"]
                if result is None:
                    del jobs["fmt"]
                    self.summary.update(applicableGates=len(jobs), evidencedGates=len(jobs))
                else:
                    jobs["fmt"]["result"] = result
                write_json(self.quality / "jobs.json", jobs)
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()
        self.summary = valid
        self.save_summary()
        valid["jobs"]["fmt"]["result"] = "failure"
        write_json(self.quality / "jobs.json", valid["jobs"])
        with self.assertRaisesRegex(ValueError, "jobs.json"):
            self.validate()

    def test_provenance_and_audit_mutations(self):
        valid = copy.deepcopy(self.summary)
        for section, name, value in (("provenance", "runId", 12346), ("provenance", "runAttempt", 0),
                ("provenance", "headSha", "b"*40), ("provenance", "workflowPath", "other.yml"),
                ("provenance", "ref", "main"), ("provenance", "conclusion", "failure"),
                ("workflow", "ref", "other"), ("toolVersions", "rustToolchain", "1.99.1"),
                ("toolchain", "cargo", "cargo 1.99.1"),
                ("toolchain", "rust", "1.100.10"), ("audit", "cargoAudit", {})):
            with self.subTest(section=section, name=name):
                self.summary = copy.deepcopy(valid)
                self.summary[section][name] = value
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_explicit_audit_failure_and_late_manifest_tamper(self):
        valid = copy.deepcopy(self.summary)
        for name in ('status', 'conclusion'):
            with self.subTest(name=name):
                self.summary['audit'][name] = 'failed'
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()
                self.summary = copy.deepcopy(valid)
        self.save_summary()
        record = self.validate()['Records'][0]
        record['ManifestPath'].write_text('{}', encoding='utf-8')
        output = self.root / 'output'
        output.mkdir()
        with self.assertRaises(ValueError):
            promotion.add_archive(record, output)
        self.assertEqual(list(output.iterdir()), [])

    def test_requires_unique_raw_reports_matching_ci_digests(self):
        for name in ("cargo-audit.json",):
            report = self.quality / "audits" / name
            original = report.read_bytes()
            with self.subTest(name=name, mutation="missing"):
                report.unlink()
                with self.assertRaises(ValueError):
                    self.validate()
            with self.subTest(name=name, mutation="digest drift"):
                report.write_bytes(original + b"\n")
                with self.assertRaises(ValueError):
                    self.validate()
            with self.subTest(name=name, mutation="duplicate"):
                report.write_bytes(original)
                (self.quality / name).write_bytes(original)
                with self.assertRaises(ValueError):
                    self.validate()
                (self.quality / name).unlink()

    def test_rehashed_cargo_reports_still_require_strict_clean_results(self):
        report = self.quality / "audits/cargo-audit.json"
        for payload in (b'{}', b'{"vulnerabilities":{"found":true,"count":1,"list":[{}]}}',
                        b'{"vulnerabilities":{"found":false,"count":1,"count":0,"list":[]}}'):
            with self.subTest(payload=payload):
                report.write_bytes(payload)
                digest = ci.digest(report)
                self.summary.update(cargoAuditJsonSha256=digest, cargoAuditJsonDigest=digest)
                audit = self.summary["audit"]
                audit["cargoAuditJsonSha256"] = audit["cargoAudit"]["jsonSha256"] = audit["cargo"]["jsonSha256"] = digest
                self.summary["jobs"]["security"]["outputs"]["cargo_audit_json_sha256"] = digest
                write_json(self.quality / "jobs.json", self.summary["jobs"])
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_conflicting_audit_evidence_is_rejected(self):
        valid = copy.deepcopy(self.summary)
        for path, value in (
                ("auditEvidenceErrors", ["SHA-256 mismatch"]), ("cargoAuditEvidence", "failed"),
                ("audit.cargoAudit.exitCode", "17"), ("cargoAuditExitCode", False), ("audit.cargo.exitCode", "1"),
                ("audit.cargoAudit.jsonSha256", "0" * 64), ("cargoAuditJsonDigest", "0" * 64),
                ("audit.cargoAudit.version", "other 0.22.1"), ("jobs.security.outputs.cargo_audit_state", "failed"),
                ("jobs.security.result", "failure"),
                ("jobs.security.outputs.rustc_version", "rustc 1.99.1"), ("jobs.security.outputs.cargo_version", "cargo 1.99.1"),
                ("jobs.security.outputs.rustsec_db_revision", "b" * 39)):
            with self.subTest(path=path):
                self.summary = copy.deepcopy(valid)
                *parents, key = path.split(".")
                record = self.summary
                for parent in parents:
                    record = record[parent]
                record[key] = value
                write_json(self.quality / "jobs.json", self.summary["jobs"])
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_actions_receipt_must_agree_with_summary(self):
        jobs = self.summary["jobs"]
        jobs["security"]["outputs"]["cargo_audit_exit_code"] = "17"
        write_json(self.quality / "jobs.json", jobs)
        with self.assertRaisesRegex(ValueError, "jobs.json"):
            self.validate()

    def test_cargo_audit_reported_version_is_pinned_even_if_all_copies_agree(self):
        for version in ("cargo-audit-audit 0.22.1", "other 0.22.1", "cargo-audit 0.22.10"):
            with self.subTest(version=version):
                audit = self.summary["audit"]
                self.summary["cargoAuditReportedVersion"] = audit["cargoAuditReportedVersion"] = version
                audit["cargo"]["version"] = audit["cargoAudit"]["version"] = version
                for name in ("runtimeVersions", "toolVersions"):
                    self.summary[name]["cargoAudit"] = version
                self.summary["jobs"]["security"]["outputs"]["cargo_audit_version"] = version
                write_json(self.quality / "jobs.json", self.summary["jobs"])
                self.save_summary()
                if version == "cargo-audit-audit 0.22.1":
                    self.validate()
                else:
                    with self.assertRaisesRegex(ValueError, "cargo-audit pin mismatch"):
                        self.validate()

    def test_runtime_package_mutations_and_hash_binding(self):
        package = self.root / "runtime.tar.gz"
        for fault in ("missing library", "wrong symlink", "invalid path", "duplicate", "not executable"):
            with self.subTest(fault=fault):
                runtime_archive(package, fault)
                with self.assertRaises(ValueError):
                    promotion.validate_runtime_package(package, promotion.digest(package), package.stat().st_size,
                                                       hashlib.sha256(b"bin/claw").hexdigest())
        runtime_archive(package)
        for package_hash, host_hash in (("0"*64, hashlib.sha256(b"bin/claw").hexdigest()),
                                         (promotion.digest(package), "0"*64)):
            with self.assertRaises(ValueError):
                promotion.validate_runtime_package(package, package_hash, package.stat().st_size, host_hash)

    def test_runtime_manifest_summary_and_copy_tampering(self):
        evidence = self.validate()
        record = next(row for row in evidence["Records"] if row["RuntimePackagePath"])
        path = record["ManifestPath"]
        manifest = copy.deepcopy(record["Manifest"])
        for name, value in (("runtimePackageFile", "../runtime.tar.gz"), ("runtimePackageSha256", "0"*64)):
            with self.subTest(name=name):
                changed = copy.deepcopy(manifest)
                changed[name] = value
                write_json(path, changed)
                with self.assertRaises(ValueError):
                    self.validate()
        write_json(path, manifest)
        runtime_archive(record["RuntimePackagePath"], "wrong symlink")
        output = self.root / "output"
        output.mkdir()
        with self.assertRaises(ValueError):
            promotion.add_archive(record, output)
        self.assertEqual(list(output.iterdir()), [])

    def test_binary_and_manifest_mutations(self):
        spec = promotion.expected_artifacts()[0]
        path = self.binary / spec["EvidenceName"] / "artifact-manifest.json"
        valid = promotion.read_json(path)
        for name, value in (("artifactFile", "../escape"), ("artifactSha256", "0"*64),
                             ("maxBytes", 999), ("sizeBytes", 999), ("features", ""), ("commit", "b"*40)):
            with self.subTest(name=name):
                changed = dict(valid, **{name: value})
                write_json(path, changed)
                with self.assertRaises(ValueError):
                    self.validate()

    def test_manifest_bytes_and_summary_copies_must_match(self):
        for row in self.summary["binaryArtifacts"]:
            path = self.binary / row["evidenceArtifact"] / "artifact-manifest.json"
            original = path.read_bytes()
            with self.subTest(artifact=row["evidenceArtifact"]):
                path.write_bytes(original + b"\n")
                with self.assertRaisesRegex(ValueError, "manifest SHA-256"):
                    self.validate()
                path.write_bytes(original)
        row = self.summary["binaryArtifacts"][0]
        for source, name, value in ((row, "runAttempt", 2), (row["provenance"], "runId", 12346),
                                    (row["manifestProvenance"], "runAttempt", True), (row, "cargoVersion", "cargo 1.99.1")):
            with self.subTest(name=name, value=value), patch.dict(source, {name: value}):
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_rehashed_manifest_is_bound_to_run_and_tool_versions(self):
        valid = copy.deepcopy(self.summary)
        path = self.binary / valid["binaryArtifacts"][-1]["evidenceArtifact"] / "artifact-manifest.json"
        original = promotion.read_json(path)
        for name, value in (("runId", 12346), ("runAttempt", True), ("runAttempt", 2), ("ref", "refs/heads/other"),
                            ("repository", "other/repo"), ("headSha", "b" * 40), ("workflowPath", "other.yml"),
                            ("workflowRef", "other"), ("cargoVersion", "cargo 1.99.1"), ("rustcVersion", "rustc 1.100.1 (other)")):
            with self.subTest(name=name, value=value):
                self.summary = copy.deepcopy(valid)
                row = self.summary["binaryArtifacts"][-1]
                manifest = copy.deepcopy(original)
                manifest[name] = row[name] = value
                if name in manifest["provenance"]:
                    manifest["provenance"][name] = row["provenance"][name] = row["manifestProvenance"][name] = value
                write_json(path, manifest)
                row["manifestSha256"] = ci.digest(path)
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_api_provenance_binding(self):
        source = self.summary["provenance"]
        api = {name: source[name] for name in ("runId", "runAttempt", "repository", "workflowPath", "workflowRef", "ref", "conclusion")}
        api["head_sha"] = COMMIT
        path = self.root / "api.json"
        write_json(path, api)
        promotion.validate_quality_run_provenance(path, source, COMMIT, "12345")
        for name, value in (("runAttempt", 2), ("conclusion", "failure"), ("head_sha", "b"*40)):
            write_json(path, dict(api, **{name: value}))
            with self.assertRaises(ValueError):
                promotion.validate_quality_run_provenance(path, source, COMMIT, "12345")


if __name__ == "__main__":
    unittest.main()
