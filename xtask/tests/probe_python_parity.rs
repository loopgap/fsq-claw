use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// Python is an independent test oracle; the production probe stays in Rust.
const PYTHON_REFERENCE: &str = r#"
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

BINARY, TEMP_ROOT = sys.argv[1:]
BASE_LIMITS = (9, 4, 6, 7, 10)
CASES = [
    ('below_all_limits', (1, 1, 1, 1), BASE_LIMITS),
    ('database_equal', (9, 9, None, None), BASE_LIMITS),
    ('memory_database_over', (10, 1, None, None), BASE_LIMITS),
    ('graph_database_over', (1, 10, None, None), BASE_LIMITS),
    ('wal_absent', (1, 1, None, None), BASE_LIMITS),
    ('wal_zero', (1, 1, 0, 0), BASE_LIMITS),
    ('per_database_soft_equal', (1, 1, 4, 0), BASE_LIMITS),
    ('per_database_soft_over', (1, 1, 5, 0), BASE_LIMITS),
    ('graph_soft_over', (1, 1, 0, 5), BASE_LIMITS),
    ('combined_soft_equal', (1, 1, 4, 3), BASE_LIMITS),
    ('combined_soft_over', (1, 1, 4, 4), BASE_LIMITS),
    ('per_database_hard_equal', (1, 1, 6, 0), (9, 20, 6, 20, 20)),
    ('per_database_hard_over', (1, 1, 7, 0), (9, 20, 6, 20, 20)),
    ('combined_hard_equal', (1, 1, 5, 5), (9, 20, 20, 20, 10)),
    ('combined_hard_over', (1, 1, 6, 5), (9, 20, 20, 20, 10)),
    ('missing_memory_database', (None, 1, 1, 1), BASE_LIMITS),
    ('missing_graph_database', (1, None, 1, 1), BASE_LIMITS),
    ('both_databases_missing', (None, None, None, None), BASE_LIMITS),
]


def reference(sizes, limits):
    memory, graph, memory_wal, graph_wal = sizes
    if memory is None or graph is None:
        return 2
    db_limit, soft, hard, combined_soft, combined_hard = limits
    wals = (memory_wal or 0, graph_wal or 0)
    return int(any(size > db_limit for size in (memory, graph))
               or any(size > limit for size in wals for limit in (soft, hard))
               or any(sum(wals) > limit for limit in (combined_soft, combined_hard)))


class ProbeParity(unittest.TestCase):
    def test_rust_probe_matches_reference(self):
        environment = {key: value for key, value in os.environ.items()
                       if not key.startswith('CLAW_PROBE_')
                       and key not in ('CLAW_DATA_ROOT', 'CLAW_MEMORY_DB', 'CLAW_GRAPH_DB')}
        flags = ('--max-db-bytes', '--wal-per-db-soft', '--wal-per-db-hard',
                 '--wal-combined-soft', '--wal-combined-hard')
        names = ('memory.db', 'graph-checkpoints.db',
                 'memory.db-wal', 'graph-checkpoints.db-wal')
        with tempfile.TemporaryDirectory(prefix='probe-python-parity-', dir=TEMP_ROOT) as temporary:
            for index, (name, sizes, limits) in enumerate(CASES):
                with self.subTest(case=name, sizes=sizes, limits=limits):
                    root = Path(temporary) / str(index)
                    root.mkdir()
                    for filename, size in zip(names, sizes):
                        if size is not None:
                            (root / filename).write_bytes(b'\0' * size)
                    before = {path.name: path.read_bytes() for path in root.iterdir()}
                    argv = [BINARY, 'probe', '--json', '--only', 'wal_db_sizes',
                            '--data-root', str(root)]
                    for flag, value in zip(flags, limits):
                        argv.extend((flag, str(value)))
                    result = subprocess.run(argv, env=environment, capture_output=True,
                                            text=True, encoding='utf-8', timeout=5)
                    expected = reference(sizes, limits)
                    detail = (f'case={name}, sizes={sizes}, limits={limits}, expected={expected}, '
                              f'actual={result.returncode}, stdout={result.stdout!r}, '
                              f'stderr={result.stderr!r}')
                    self.assertEqual(result.returncode, expected, detail)
                    rows = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
                    self.assertEqual(len(rows), 1, detail)
                    self.assertEqual(set(rows[0]), {'probe', 'status', 'value', 'expected'}, detail)
                    self.assertEqual(rows[0]['probe'], 'wal_db_sizes', detail)
                    self.assertEqual(rows[0]['status'], ('pass', 'threshold', 'unavailable')[expected], detail)
                    self.assertTrue(all(isinstance(value, str) for value in rows[0].values()), detail)
                    self.assertEqual({path.name: path.read_bytes() for path in root.iterdir()}, before,
                                     'probe changed its input files: ' + detail)


suite = unittest.main(argv=['probe-reference'], exit=False)
if suite.result.wasSuccessful():
    print(json.dumps({'validatedCases': len(CASES)}, separators=(',', ':')))
sys.exit(not suite.result.wasSuccessful())
"#;

#[test]
fn wal_probe_matches_independent_python_reference() {
    let python = std::env::var_os("CLAW_TEST_PYTHON")
        .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
    let temporary_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.tmp");
    std::fs::create_dir_all(&temporary_root).expect("create managed test output directory");
    let mut child = Command::new(&python)
        .args(["-B", "-c", PYTHON_REFERENCE, env!("CARGO_BIN_EXE_xtask")])
        .arg(&temporary_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot start Python reference {python:?}: {error}"));
    let mut stdout = child.stdout.take().expect("capture Python output");
    let output = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("read Python output");
        bytes
    });
    let mut stderr = child.stderr.take().expect("capture Python diagnostics");
    let diagnostics = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr
            .read_to_end(&mut bytes)
            .expect("read Python diagnostics");
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    while child.try_wait().expect("poll Python reference").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Python probe comparison exceeded 120 seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = child.wait().expect("collect Python reference status");
    let stdout = output.join().expect("join Python output");
    let stderr = diagnostics.join().expect("join Python diagnostics");
    assert!(
        status.success(),
        "Rust/Python probe comparison failed:\n{}\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&stdout).trim(),
        r#"{"validatedCases":18}"#,
        "Python reference must actually complete all differential cases"
    );
}
