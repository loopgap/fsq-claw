"""Check the diagnostic build with controlled FakeIo delays, not performance limits."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'probes'))
from analyze_timing import analyze


def run(binary, output, variable, metric):
    with tempfile.TemporaryDirectory(prefix='robotd-timing-') as directory:
        socket = Path(directory) / 'robot.sock'
        environment = os.environ.copy()
        environment[variable] = '40000'
        log = output / f'{metric}-injection.log'
        with log.open('w', encoding='utf-8') as stream:
            proc = subprocess.Popen([binary, '--fake', '--no-policy', '--socket', str(socket)],
                                    stdout=subprocess.DEVNULL, stderr=stream, env=environment)
            try:
                for _ in range(100):
                    if socket.exists():
                        break
                    assert proc.poll() is None, proc.returncode
                    time.sleep(0.02)
                else:
                    raise AssertionError('robot socket did not start')
                time.sleep(0.3)
            finally:
                proc.terminate()
                proc.wait(timeout=10)
        assert proc.returncode == 0, proc.returncode
        with log.open(encoding='utf-8') as stream:
            result = analyze(stream)
        assert result['complete_ticks'] > 0 and result['dropped_ticks'] == 0, result
        assert result['coverage_status'] == 'counts_available', result
        assert result['coverage']['late_completed_periods'] >= 1, result
        assert result['memory_bytes'] <= 1024 * 1024, result
        measurements = result['metrics'][metric]
        assert measurements['samples'] > 0, result
        assert measurements['percentiles']['max_ms'] >= 35, result
        print(f'{metric} injection passed; {result["complete_ticks"]} complete ticks')


def main():
    binary, output = sys.argv[1:]
    output = Path(output)
    environment = os.environ.copy()
    environment['MICRODUCK_TIMING'] = '1'
    rejected = subprocess.run([binary, '--socket', str(output / 'unused.sock')], env=environment,
                              capture_output=True, text=True, timeout=5, check=False)
    assert rejected.returncode != 0 and 'require --fake' in rejected.stderr, rejected
    run(binary, output, 'MICRODUCK_TIMING_BODY_US', 'body')
    run(binary, output, 'MICRODUCK_TIMING_TAIL_US', 'tail')


if __name__ == '__main__':
    main()
