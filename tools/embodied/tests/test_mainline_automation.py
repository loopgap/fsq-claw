"""Include mainline automation regressions in the existing Python quality gate."""
from pathlib import Path
import unittest


def load_tests(loader, standard_tests, pattern):
    root = Path(__file__).resolve().parents[3]
    directory = str(root / "tests")
    return loader.discover(directory, pattern="test_mainline_*.py", top_level_dir=directory)


if __name__ == "__main__":
    unittest.main()
