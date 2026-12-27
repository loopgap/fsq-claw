import hashlib
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "scripts" / "check-formal-models.py"


def load_checker():
    spec = importlib.util.spec_from_file_location("check_formal_models", SCRIPT)
    if spec is None or spec.loader is None:
        raise AssertionError("could not load formal model checker")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CheckFormalModelsTests(unittest.TestCase):
    def test_run_model_binds_report_to_tla_and_cfg_bytes(self):
        checker = load_checker()
        scratch_directory = ROOT / ".tmp"
        scratch_directory.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch_directory) as temporary:
            temporary_path = Path(temporary)
            formal_dir = temporary_path / "formal"
            output_dir = temporary_path / "report"
            formal_dir.mkdir()
            output_dir.mkdir()
            tla = b"---- MODULE Example ----\n"
            cfg = b"SPECIFICATION Spec\n"
            (formal_dir / "Example.tla").write_bytes(tla)
            (formal_dir / "Example.cfg").write_bytes(cfg)
            completed = subprocess.CompletedProcess(
                args=["java"],
                returncode=0,
                stdout=checker.PASS_MARKER + "\n1 distinct states found\n",
            )
            with (
                patch.object(checker, "FORMAL_DIR", formal_dir),
                patch.object(checker.subprocess, "run", return_value=completed),
            ):
                for tier in ("required", "advisory"):
                    with self.subTest(tier=tier):
                        report = checker.run_model(
                            "java", Path("tla2tools.jar"), output_dir, "Example", tier
                        )
                        self.assertEqual(report["tier"], tier)
                        self.assertEqual(report["tlaSha256"], hashlib.sha256(tla).hexdigest())
                        self.assertEqual(report["cfgSha256"], hashlib.sha256(cfg).hexdigest())
                        self.assertTrue(report["passed"])


if __name__ == "__main__":
    unittest.main()
