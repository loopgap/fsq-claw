"""Release evidence and archive regressions, without a shell or external tools."""
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import tarfile
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("promote_candidate", ROOT / "scripts/promote-release-candidate.py")
promotion = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(promotion)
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
        self.summary = dict(schemaVersion=3, auditProvenanceComplete=True, status="VERIFIED", releaseEligible=True,
            dirty=False, repositoryIntegrity=True, artifactIntegrity=True, score=100, commit=COMMIT,
            checkedOutCommit=COMMIT, lockfiles=self.locks, artifactValidationErrors=[],
            toolchain=dict(rust="1.99.1"), provenance=dict(runId=12345, runAttempt=1, repository="example/repo",
                workflowPath=".github/workflows/quality.yml", workflowRef="example/repo/.github/workflows/quality.yml@refs/heads/main",
                ref="refs/heads/main", headSha=COMMIT, conclusion="success"), audit=dict(
                cargoAudit=dict(status="passed", conclusion="success", version="0.22.1", jsonSha256="a"*64,
                                rustsecDbRevision=COMMIT, rustsecDbTreeHash=COMMIT),
                npmAudit=dict(status="passed", conclusion="success", registry="https://example.invalid", jsonSha256="a"*64)),
            binaryArtifacts=[])
        for spec in promotion.expected_artifacts():
            directory = self.binary / spec["EvidenceName"]
            directory.mkdir()
            binary = directory / spec["ArtifactFile"]
            binary.write_bytes(b"bin/claw")
            manifest = {name[0].lower() + name[1:]: spec[name] for name in (
                "Variant", "Platform", "Target", "Profile", "ProfileDir", "Features", "ArtifactFile", "Machine", "Architecture", "MaxBytes")}
            manifest.update(schemaVersion=1, commit=COMMIT, rustToolchain="1.99.1", lockfiles=self.locks,
                            artifactSha256=promotion.digest(binary), sizeBytes=binary.stat().st_size)
            entry = {name: manifest[name] for name in ("artifactFile", "target", "profile", "profileDir", "commit", "machine", "architecture", "artifactSha256")}
            entry.update(evidenceArtifact=spec["EvidenceName"], downloadedSha256=manifest["artifactSha256"],
                         downloadedSizeBytes=manifest["sizeBytes"], validated=True)
            if spec["Variant"] == "linux-embedded-aarch64":
                package = directory / "claw-linux-embedded-aarch64-runtime.tar.gz"
                runtime_archive(package)
                runtime = dict(runtimePackageFile=package.name, runtimePackageSha256=promotion.digest(package),
                               runtimePackageSizeBytes=package.stat().st_size)
                manifest.update(runtime)
                entry.update(runtime, downloadedRuntimePackageSha256=runtime["runtimePackageSha256"],
                             downloadedRuntimePackageSizeBytes=runtime["runtimePackageSizeBytes"])
            write_json(directory / "artifact-manifest.json", manifest)
            self.summary["binaryArtifacts"].append(entry)
        self.save_summary()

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
            else:
                with zipfile.ZipFile(row["Path"]) as archive:
                    self.assertEqual(set(archive.namelist()), {spec["ArtifactFile"], "artifact-manifest.json"})

    def test_summary_mutations_fail_closed(self):
        valid = copy.deepcopy(self.summary)
        mutations = [(name, value) for name, value in (
            ("schemaVersion", 2), ("score", 99), ("score", True), ("dirty", True), ("commit", "b" * 40),
            ("checkedOutCommit", "b"*40), ("releaseEligible", False), ("artifactIntegrity", False),
            ("repositoryIntegrity", False), ("auditProvenanceComplete", False), ("status", "UNVERIFIED"),
            ("artifactValidationErrors", ["failed"]), ("binaryArtifacts", []))]
        for name, value in mutations:
            with self.subTest(name=name, value=value):
                self.summary = copy.deepcopy(valid)
                self.summary[name] = value
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_provenance_and_audit_mutations(self):
        valid = copy.deepcopy(self.summary)
        for section, name, value in (("provenance", "runId", 12346), ("provenance", "runAttempt", 0),
                ("provenance", "headSha", "b"*40), ("provenance", "workflowPath", "other.yml"),
                ("provenance", "ref", "main"), ("provenance", "conclusion", "failure"),
                ("toolchain", "rust", "1.99.10"), ("audit", "cargoAudit", {}), ("audit", "npmAudit", {})):
            with self.subTest(section=section, name=name):
                self.summary = copy.deepcopy(valid)
                self.summary[section][name] = value
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()

    def test_explicit_audit_failure_and_late_manifest_tamper(self):
        for name in ('status', 'conclusion'):
            with self.subTest(name=name):
                self.summary['audit'][name] = 'failed'
                self.save_summary()
                with self.assertRaises(ValueError):
                    self.validate()
                del self.summary['audit'][name]
        self.save_summary()
        record = self.validate()['Records'][0]
        record['ManifestPath'].write_text('{}', encoding='utf-8')
        output = self.root / 'output'
        output.mkdir()
        with self.assertRaises(ValueError):
            promotion.add_archive(record, output)
        self.assertEqual(list(output.iterdir()), [])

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

    def test_api_provenance_and_pe_validation(self):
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
        data = bytearray(512)
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 0x3c, 64)
        data[64:68] = b"PE\0\0"
        struct.pack_into("<H", data, 68, 0x8664)
        struct.pack_into("<H", data, 84, 240)
        struct.pack_into("<H", data, 88, 0x20b)
        struct.pack_into("<Q", data, 160, 2*1024**2)
        struct.pack_into("<I", data, 196, 16)
        image = self.root / "candidate.exe"
        image.write_bytes(data)
        self.assertEqual(promotion.pe_info(image)["SizeOfStackReserve"], 2*1024**2)
        self.assertFalse(promotion.pe_info(image)["Signed"])
        struct.pack_into("<I", data, 236, 16)
        image.write_bytes(data)
        self.assertTrue(promotion.pe_info(image)["Signed"])
        image.write_bytes(b"MZ")
        with self.assertRaises(ValueError):
            promotion.pe_info(image)


if __name__ == "__main__":
    unittest.main()
